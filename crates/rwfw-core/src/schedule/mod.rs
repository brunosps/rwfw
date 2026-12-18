//! The scheduler (R20): jobs declared with a period or a cron, in the code, fired by the worker
//! once per time whatever the number of instances. The guide is `docs/SCHEDULE.md`.
//!
//! ```ignore
//! use rwfw_core::schedule::{Missed, Schedule, Units as _};
//!
//! pub fn schedule(s: &mut Schedule) {
//!     s.job(Reconcile::default()).every(15.minutes());
//!     s.job(PurgeTokens).cron("0 3 * * *").tz("America/Sao_Paulo");
//!     s.job(Report::monthly()).name("accounts.report_monthly").cron("0 6 1 * *").missed(Missed::Skip);
//! }
//! ```
//!
//! The definition lives in the code. The table `rwfw_schedules` keeps, per schedule, the mark
//! (`through`: every time up to it was handled), the last job, the pause, and a copy of what
//! the last worker declared, for the `schedule:*` commands. A round locks the row, enqueues and
//! moves the mark in one transaction, so a time has one owner whatever the instances.

pub(crate) mod admin;
pub(crate) mod driver;
pub(crate) mod scheduler;
pub(crate) mod when;

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::config::{JobsConfig, ScheduleConfig};
use crate::jobs::registry::{Registry, valid_job_name};
use crate::jobs::{Dedupe, Job, MAX_KEY};
use when::When;

pub(crate) const TARGET: &str = "rwfw::schedule";

/// How late a round may be for `Missed::Skip` to still fire, and how far back a binary whose
/// definition is not the row's reaches.
pub(crate) const GRACE: Duration = Duration::from_secs(60);

/// The most missed times a round counts; `Missed::All` keeps at most this many.
pub(crate) const MAX_COUNT: u64 = 1000;

/// What a schedule does with the times nobody handled while no worker ran: a deploy, an outage,
/// the desktop app closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Missed {
    /// One job, for the most recent time missed (the default).
    #[default]
    Once,
    /// The most recent time, only when the round handles it up to 60s after it; none otherwise.
    Skip,
    /// A job for each of the `max` most recent times, oldest first, each with its own
    /// `ctx.scheduled_for()`. Needs `Overlap::Allow` and a job without unique, debounce or
    /// throttle; `max` goes from 1 to 1000.
    All { max: u32 },
}

impl Missed {
    pub(crate) fn as_text(&self) -> String {
        match self {
            Self::Once => "once".to_string(),
            Self::Skip => "skip".to_string(),
            Self::All { max } => format!("all:{max}"),
        }
    }
}

/// What a schedule does when its time comes and the job of its previous time still waits or
/// runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Overlap {
    /// No new job (the default): a stopped queue holds one job per schedule, not one per time.
    /// A previous job that failed and waits for its next attempt runs now instead, so a retry
    /// never stops the schedule.
    #[default]
    Skip,
    /// A new job each time.
    Allow,
}

impl Overlap {
    pub(crate) fn as_text(&self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Allow => "allow",
        }
    }
}

/// `15.minutes()`, `10.seconds()`, `1.hours()`: durations from integers.
pub trait Units {
    fn seconds(self) -> Duration;
    fn minutes(self) -> Duration;
    fn hours(self) -> Duration;
}

impl Units for u64 {
    fn seconds(self) -> Duration {
        Duration::from_secs(self)
    }
    fn minutes(self) -> Duration {
        Duration::from_secs(self * 60)
    }
    fn hours(self) -> Duration {
        Duration::from_secs(self * 3600)
    }
}

/// The schedules of an app: what `Module::schedule` and `RwfwApp::schedule` fill.
#[derive(Default)]
pub struct Schedule {
    entries: Vec<Entry>,
    /// The core's own schedules may use `rwfw.`.
    framework: bool,
}

/// One schedule, as declared: `s.job(..).every(..)` or `.cron(..)`, and the options.
#[derive(Debug, Clone)]
#[must_use = "a schedule needs .every(..) or .cron(..)"]
pub struct Entry {
    job: &'static str,
    type_name: &'static str,
    args: Result<serde_json::Value, String>,
    name: Option<String>,
    every: Option<Duration>,
    cron: Option<String>,
    tz: Option<String>,
    missed: Missed,
    overlap: Overlap,
}

impl Schedule {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub(crate) fn framework() -> Self {
        Self {
            framework: true,
            ..Self::default()
        }
    }

    /// Schedule a job: each time, a job with these args, serialized here. The value is fixed;
    /// what changes from one time to the next, the job reads from the database or from
    /// `ctx.scheduled_for()`.
    pub fn job<J: Job>(&mut self, job: J) -> &mut Entry {
        self.entries.push(Entry {
            job: J::NAME,
            type_name: std::any::type_name::<J>(),
            args: serde_json::to_value(&job).map_err(|error| error.to_string()),
            name: None,
            every: None,
            cron: None,
            tz: None,
            missed: Missed::default(),
            overlap: Overlap::default(),
        });
        self.entries.last_mut().expect("just pushed")
    }
}

impl Entry {
    /// Every multiple of `period` since 1970-01-01T00:00:00Z: whole seconds, from 1s to under a
    /// day. For daily and longer, `cron(..).tz(..)` says the hour.
    pub fn every(&mut self, period: Duration) -> &mut Self {
        self.every = Some(period);
        self
    }

    /// A five-field Unix cron: `0 3 * * *`, `*/15 * * * *`, `@daily`. One that names an hour, a
    /// day or a month needs `.tz(..)` or `schedule.timezone`.
    pub fn cron(&mut self, expression: &str) -> &mut Self {
        self.cron = Some(expression.to_string());
        self
    }

    /// The IANA time zone of the cron: `America/Sao_Paulo`.
    pub fn tz(&mut self, zone: &str) -> &mut Self {
        self.tz = Some(zone.to_string());
        self
    }

    /// The schedule's name, the type's (`J::NAME`) by default. A type scheduled more than once
    /// names all its entries but one. Renaming starts another schedule: see the guide.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = Some(name.to_string());
        self
    }

    pub fn missed(&mut self, missed: Missed) -> &mut Self {
        self.missed = missed;
        self
    }

    pub fn overlap(&mut self, overlap: Overlap) -> &mut Self {
        self.overlap = overlap;
        self
    }

    fn schedule_name(&self) -> &str {
        self.name.as_deref().unwrap_or(self.job)
    }
}

/// A schedule checked at the boot.
#[derive(Debug, Clone)]
pub(crate) struct Declared {
    pub(crate) name: String,
    pub(crate) job: &'static str,
    pub(crate) args: serde_json::Value,
    pub(crate) when: When,
    pub(crate) definition: String,
    pub(crate) missed: Missed,
    pub(crate) overlap: Overlap,
    /// In `schedule.disabled`: registered, never fired here.
    pub(crate) disabled: bool,
    /// Its job is off in this app (its `when`): registered, never fired here.
    pub(crate) off: bool,
}

/// The checked schedules of the app, and its `schedule:` section.
#[derive(Debug, Clone, Default)]
pub(crate) struct Declarations {
    pub(crate) list: Vec<Declared>,
    pub(crate) config: ScheduleConfig,
}

impl Declarations {
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn get(&self, name: &str) -> Option<&Declared> {
        self.list.iter().find(|declared| declared.name == name)
    }

    /// The schedules this process may fire.
    pub(crate) fn active(&self) -> Vec<&Declared> {
        self.list
            .iter()
            .filter(|declared| !declared.disabled && !declared.off)
            .collect()
    }

    pub(crate) fn all(&self) -> Vec<&Declared> {
        self.list.iter().collect()
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.list
            .iter()
            .map(|declared| declared.name.clone())
            .collect()
    }
}

/// How long a row nobody declares stays after a worker last saw it.
const ORPHAN_DAYS: i64 = 7;

/// The maintenance's step: delete the rows this binary does not declare that no worker saw for
/// 7 days. A desktop app closed for a month keeps its rows: only a worker that does not declare
/// them deletes them.
pub(crate) async fn prune_rows(
    jobs: &crate::jobs::Jobs,
    db: &sea_orm::DatabaseConnection,
) -> Result<(), sea_orm::DbErr> {
    let names = jobs.schedules().names();
    let now = driver::dispatch!(db, now(db, jobs.now()))?;
    let cutoff = now - chrono::Duration::days(ORPHAN_DAYS);
    let gone = driver::dispatch!(db, prune(db, &names, cutoff))?;
    for name in gone {
        tracing::event!(
            target: TARGET,
            tracing::Level::INFO,
            schedule.name = %name,
            "schedule `{name}` was deleted: no code here declares it, and no worker saw it for \
             {ORPHAN_DAYS} days"
        );
    }
    Ok(())
}

/// The boot's checks: every refusal names the schedule and says what to change.
pub(crate) fn check(
    schedule: Schedule,
    registry: &Registry,
    jobs: &JobsConfig,
    config: &ScheduleConfig,
    row_security: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<Declarations> {
    let framework = schedule.framework;
    let entries = schedule.entries;
    // A type scheduled more than once names all its entries but one.
    let mut unnamed: BTreeMap<&str, (&str, usize)> = BTreeMap::new();
    for entry in &entries {
        if entry.name.is_none() {
            unnamed.entry(entry.job).or_insert((entry.type_name, 0)).1 += 1;
        }
    }
    if let Some((job, (type_name, count))) = unnamed.iter().find(|(_, (_, count))| *count > 1) {
        anyhow::bail!(
            "job `{job}` ({type_name}) is scheduled {count} times without .name(..): name all but \
             one"
        );
    }
    let mut seen: HashMap<String, ()> = HashMap::new();
    let mut list = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry.schedule_name().to_string();
        if !valid_job_name(&name) {
            anyhow::bail!(
                "schedule name `{name}` is not valid: use lower-case letters, digits, `_`, `.`, \
                 `:` and `-`, 1 to 100 bytes"
            );
        }
        if name.starts_with("rwfw.") && !framework {
            anyhow::bail!("schedule name `{name}` is reserved for rwfw");
        }
        if seen.insert(name.clone(), ()).is_some() {
            anyhow::bail!("schedule `{name}` is declared twice");
        }
        let Some(job_type) = registry.linked(entry.job) else {
            anyhow::bail!(
                "schedule `{name}`: job `{}` is not registered: use #[job] or register!",
                entry.type_name
            );
        };
        let off = registry.is_off(entry.job);
        if off {
            tracing::debug!(
                target: TARGET,
                "schedule `{name}` does not fire here: job `{}` is off in this app (its `when`)",
                entry.job
            );
        }
        let args = match &entry.args {
            Ok(args) => args.clone(),
            Err(error) => {
                anyhow::bail!("schedule `{name}`: its job args do not serialize: {error}")
            }
        };
        let size = args.to_string().len();
        if size > jobs.max_args_bytes {
            anyhow::bail!(
                "schedule `{name}`: its job args are {} KB; the limit is {} KB \
                 (jobs.max_args_bytes)",
                size.div_ceil(1024),
                jobs.max_args_bytes / 1024
            );
        }
        let options = &job_type.options;
        if !matches!(options.dedupe, Dedupe::None) {
            let key = (job_type.registration.key)(args.clone()).map_err(|error| {
                anyhow::anyhow!("schedule `{name}`: its job args do not read back: {error}")
            })?;
            if key.is_some_and(|key| key.len() > MAX_KEY) {
                anyhow::bail!("schedule `{name}`: its job key is longer than {MAX_KEY} bytes");
            }
        }
        let when = when_of(&name, &entry, config)?;
        if when.next_after(now).is_none() {
            anyhow::bail!(
                "schedule `{name}`: cron `{}` never runs",
                entry.cron.as_deref().unwrap_or_default()
            );
        }
        if let Missed::All { max } = entry.missed {
            if entry.overlap != Overlap::Allow {
                anyhow::bail!(
                    "schedule `{name}`: missed All needs overlap Allow, or the runs would skip \
                     each other"
                );
            }
            if !matches!(options.dedupe, Dedupe::None) {
                anyhow::bail!(
                    "schedule `{name}`: missed All needs a job without unique, debounce or \
                     throttle: with a fixed value, every run would hit the same key"
                );
            }
            if !(1..=MAX_COUNT as u32).contains(&max) {
                anyhow::bail!("schedule `{name}`: missed All takes a max from 1 to {MAX_COUNT}");
            }
        }
        if row_security && options.unscoped.is_none() {
            anyhow::bail!(
                "schedule `{name}`: database.runtime_role is set, so the tenant tables have \
                 row-level security, and a scheduled job runs without a tenant: declare the job \
                 #[job(unscoped = \"..\")] and fan out to the tenants"
            );
        }
        let disabled = config.disabled.contains(&name);
        list.push(Declared {
            definition: when.definition(),
            name,
            job: job_type.registration.name,
            args,
            when,
            missed: entry.missed,
            overlap: entry.overlap,
            disabled,
            off,
        });
    }
    for disabled in &config.disabled {
        if !list.iter().any(|declared| declared.name == *disabled) {
            tracing::warn!(
                target: TARGET,
                "schedule.disabled lists `{disabled}`, which no code declares"
            );
        }
    }
    Ok(Declarations {
        list,
        config: config.clone(),
    })
}

/// `every` or `cron`, checked.
fn when_of(name: &str, entry: &Entry, config: &ScheduleConfig) -> anyhow::Result<When> {
    match (&entry.every, &entry.cron) {
        (Some(_), Some(_)) => anyhow::bail!("schedule `{name}` gives both every and cron"),
        (None, None) => anyhow::bail!("schedule `{name}` gives neither every nor cron"),
        (Some(period), None) => {
            if entry.tz.is_some() {
                anyhow::bail!("schedule `{name}`: tz goes with cron; every counts absolute time");
            }
            let seconds = period.as_secs();
            if period.subsec_nanos() != 0 || seconds == 0 || seconds >= 86_400 {
                anyhow::bail!(
                    "schedule `{name}`: every must be whole seconds, from 1s to under a day; for \
                     daily and longer, use cron(..).tz(..)"
                );
            }
            Ok(When::every(*period))
        }
        (None, Some(expression)) => {
            let (canonical, cron) = when::parse_cron(expression).map_err(|error| {
                if error == "SECONDS" {
                    anyhow::anyhow!(
                        "schedule `{name}`: cron has a seconds field; below a minute, use \
                         every(..)"
                    )
                } else {
                    anyhow::anyhow!("schedule `{name}`: cron `{expression}` is not valid: {error}")
                }
            })?;
            let given = entry.tz.as_deref().or(config.timezone.as_deref());
            let (tz, zone) = match given {
                Some(given) => when::zone(given).ok_or_else(|| {
                    if entry.tz.is_some() {
                        anyhow::anyhow!(
                            "schedule `{name}`: time zone `{given}` is not in the tz database"
                        )
                    } else {
                        anyhow::anyhow!(
                            "config schedule.timezone `{given}` is not in the tz database"
                        )
                    }
                })?,
                None if when::names_wall_time(&canonical) => anyhow::bail!(
                    "schedule `{name}`: cron `{canonical}` names an hour, a day or a month, \
                     so it needs a time zone: add .tz(\"America/Sao_Paulo\") or set schedule.timezone"
                ),
                None => (jiff::tz::TimeZone::UTC, "UTC".to_string()),
            };
            Ok(When::cron(cron, tz, canonical, zone))
        }
    }
}

#[cfg(test)]
mod tests;
