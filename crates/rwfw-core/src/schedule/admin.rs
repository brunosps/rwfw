//! The `schedule:*` commands, as `<app> __rwfw schedule:list` and the others (`rwfw schedule ..`
//! hands them over). The command does not build the app, so it does not see what
//! `RwfwApp::schedule` declares: it works on the rows, which keep the job, the args, the
//! definition and the policies the last worker registered.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{DatabaseConnection, TransactionTrait};

use super::driver::{Row, dispatch};
use super::when::{When, from_definition};
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::jobs::registry::Registry;
use crate::jobs::{Enqueued, Jobs, human};

/// The commands, for the help of `command.rs`.
pub(crate) const COMMANDS: [&str; 6] = [
    "schedule:list",
    "schedule:show",
    "schedule:run",
    "schedule:pause",
    "schedule:resume",
    "schedule:forget",
];

/// How recently a worker saw a row that `forget` refuses.
const FORGET_AFTER: Duration = Duration::from_secs(2 * 3600);

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let db = crate::db::connect(config).await?;
    let result = run_on(&db, command, args, config, out).await;
    let _ = db.close().await;
    result
}

async fn run_on(
    db: &DatabaseConnection,
    command: &str,
    args: &[String],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    if !dispatch_exists(db).await? {
        anyhow::bail!("the rwfw_schedules table is missing: run the app's `migrate` command");
    }
    let (positional, reason) = parse(command, args)?;
    let name = || -> anyhow::Result<&str> {
        match positional.as_slice() {
            [name] => Ok(name.as_str()),
            _ => anyhow::bail!("`{command}` takes one schedule name"),
        }
    };
    match command {
        "schedule:list" => {
            if !positional.is_empty() {
                anyhow::bail!("`schedule:list` takes no argument");
            }
            let disabled = config.schedule()?.disabled;
            let off = Registry::load(config)?.off_names();
            list(db, &disabled, &off, out).await
        }
        "schedule:show" => show(db, name()?, out).await,
        "schedule:run" => run_by_hand(db, config, name()?, out).await,
        "schedule:pause" => pause(db, name()?, reason.as_deref(), out).await,
        "schedule:resume" => resume(db, name()?, out).await,
        "schedule:forget" => forget(db, name()?, out).await,
        other => anyhow::bail!("unknown command `{other}`"),
    }
}

/// The positional arguments, and `--reason` for `schedule:pause`.
fn parse(command: &str, args: &[String]) -> anyhow::Result<(Vec<String>, Option<String>)> {
    let mut positional = Vec::new();
    let mut reason = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--reason" && command == "schedule:pause" {
            reason = Some(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("--reason needs a text"))?
                    .clone(),
            );
        } else if let Some(text) = arg.strip_prefix("--reason=")
            && command == "schedule:pause"
        {
            reason = Some(text.to_string());
        } else if arg.starts_with("--") {
            anyhow::bail!("`{command}` does not take {arg}");
        } else {
            positional.push(arg.clone());
        }
    }
    Ok((positional, reason))
}

async fn dispatch_exists(db: &DatabaseConnection) -> anyhow::Result<bool> {
    Ok(crate::jobs::driver::dispatch!(db, schedules_exist(db))?)
}

/// The database's time, or the test's clock when one is in scope.
async fn now(db: &DatabaseConnection) -> anyhow::Result<DateTime<Utc>> {
    let clock = crate::clock::Clock::current();
    let at = clock.is_controlled().then(|| clock.now());
    Ok(dispatch!(db, now(db, at))?)
}

async fn row(db: &DatabaseConnection, name: &str) -> anyhow::Result<Row> {
    let names = [name.to_string()];
    let rows = dispatch!(db, rows(db, Some(&names[..])))?;
    rows.into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("no schedule `{name}`; `rwfw schedule list` shows them"))
}

/// `13/12 03:00 America/Sao_Paulo (06:00 UTC)`, or the UTC time for `every`.
fn both(when: Option<&When>, at: DateTime<Utc>) -> String {
    let utc = at.format("%Y-%m-%d %H:%M:%S UTC").to_string();
    match when.and_then(|when| when.zone().map(|zone| (when, zone))) {
        Some((when, zone)) if zone != "UTC" => {
            format!("{} {zone} ({utc})", when.local(at))
        }
        _ => utc,
    }
}

fn ago(now: DateTime<Utc>, at: DateTime<Utc>) -> String {
    let elapsed = (now - at).to_std().unwrap_or_default();
    if elapsed < Duration::from_secs(1) {
        return "just now".to_string();
    }
    format!("{} ago", human(Duration::from_secs(elapsed.as_secs())))
}

async fn list(
    db: &DatabaseConnection,
    disabled: &[String],
    off: &[&str],
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let rows = dispatch!(db, rows(db, None))?;
    let now = now(db).await?;
    if rows.is_empty() {
        writeln!(
            out,
            "No schedules: a worker registers the ones its binary declares when it starts."
        )?;
        return Ok(());
    }
    for row in &rows {
        let when = from_definition(&row.definition);
        let described = when
            .as_ref()
            .map(When::describe)
            .unwrap_or_else(|| row.definition.clone());
        writeln!(out, "{}  ({})  {described}", row.name, row.job)?;
        if disabled.contains(&row.name) {
            writeln!(out, "    disabled by config here (schedule.disabled)")?;
        }
        if off.contains(&row.job.as_str()) {
            writeln!(
                out,
                "    off: its job's `when` is false for this app's config"
            )?;
        }
        if let Some(paused) = row.paused_at {
            writeln!(
                out,
                "    paused {}{}",
                ago(now, paused),
                row.paused_reason
                    .as_deref()
                    .map(|reason| format!(": {reason}"))
                    .unwrap_or_default()
            )?;
        } else {
            writeln!(out, "    next: {}", both(when.as_ref(), row.next_at))?;
        }
        match row.last_at {
            Some(last) => writeln!(
                out,
                "    last: {}, {}{}",
                both(when.as_ref(), last),
                row.last_outcome.as_deref().unwrap_or("-"),
                match (row.last_job_id, &row.last_state) {
                    (Some(id), Some(state)) => format!(", job #{id} {state}"),
                    (Some(id), None) => format!(", job #{id} (pruned)"),
                    _ => String::new(),
                }
            )?,
            None => writeln!(out, "    last: never")?,
        }
        writeln!(
            out,
            "    {} missed · {} skipped · on missed: {} · on overlap: {}",
            row.missed, row.skipped, row.on_missed, row.on_overlap
        )?;
        if let (Some(failed), Some(error)) = (row.failed_at, &row.last_error) {
            writeln!(out, "    last round failed {}: {error}", ago(now, failed))?;
        }
        let seen = (now - row.seen_at).to_std().unwrap_or_default();
        if seen > Duration::from_secs(2 * 3600) {
            writeln!(
                out,
                "    not seen by a worker since {} ({})",
                row.seen_at.format("%Y-%m-%d %H:%M UTC"),
                ago(now, row.seen_at)
            )?;
        } else {
            writeln!(out, "    seen by a worker {}", ago(now, row.seen_at))?;
        }
    }
    Ok(())
}

async fn show(db: &DatabaseConnection, name: &str, out: &mut impl Write) -> anyhow::Result<()> {
    let row = row(db, name).await?;
    let now = now(db).await?;
    let when = from_definition(&row.definition);
    let time = |at: Option<DateTime<Utc>>| {
        at.map(|at| both(when.as_ref(), at))
            .unwrap_or_else(|| "-".to_string())
    };
    let fields: Vec<(&str, String)> = vec![
        ("name", row.name.clone()),
        ("job", row.job.clone()),
        ("args", row.args.to_string()),
        ("definition", row.definition.clone()),
        (
            "when",
            when.as_ref()
                .map(When::describe)
                .unwrap_or_else(|| "-".to_string()),
        ),
        ("defined_at", time(Some(row.defined_at))),
        ("missed policy", row.on_missed.clone()),
        ("overlap policy", row.on_overlap.clone()),
        ("through", time(Some(row.through))),
        ("next_at", time(Some(row.next_at))),
        ("last_at", time(row.last_at)),
        (
            "last_job_id",
            row.last_job_id
                .map(|id| match &row.last_state {
                    Some(state) => format!("{id} ({state})"),
                    None => format!("{id} (pruned)"),
                })
                .unwrap_or_else(|| "-".to_string()),
        ),
        (
            "last_outcome",
            row.last_outcome.clone().unwrap_or_else(|| "-".to_string()),
        ),
        ("last_new_at", time(row.last_new_at)),
        ("handled_at", time(row.handled_at)),
        ("manual_at", time(row.manual_at)),
        ("failed_at", time(row.failed_at)),
        (
            "last_error",
            row.last_error.clone().unwrap_or_else(|| "-".to_string()),
        ),
        ("missed", row.missed.to_string()),
        ("skipped", row.skipped.to_string()),
        ("streak", row.streak.to_string()),
        ("paused_at", time(row.paused_at)),
        (
            "paused_reason",
            row.paused_reason.clone().unwrap_or_else(|| "-".to_string()),
        ),
        (
            "seen_at",
            format!("{} ({})", time(Some(row.seen_at)), ago(now, row.seen_at)),
        ),
        ("created_at", time(Some(row.created_at))),
    ];
    let width = fields.iter().map(|(key, _)| key.len()).max().unwrap_or(0);
    for (key, value) in &fields {
        writeln!(out, "{key:width$}  {value}")?;
    }
    if let Some(when) = &when {
        writeln!(out, "\nNext 10 times:")?;
        let mut cursor = now;
        for _ in 0..10 {
            let Some(next) = when.next_after(cursor) else {
                break;
            };
            writeln!(out, "  {}", both(Some(when), next))?;
            cursor = next;
        }
    }
    let jobs = dispatch!(db, recent_jobs(db, name, 5))?;
    writeln!(out, "\nLast jobs:")?;
    if jobs.is_empty() {
        writeln!(out, "  none")?;
    }
    for job in jobs {
        writeln!(
            out,
            "  #{}  {}  for {}  attempt {}{}",
            job.id(),
            job.state(),
            job.scheduled_for()
                .map(|at| both(when.as_ref(), at))
                .unwrap_or_else(|| "-".to_string()),
            job.attempt(),
            job.last_error()
                .map(|error| format!("  {}", error.lines().next().unwrap_or_default()))
                .unwrap_or_default()
        )?;
    }
    Ok(())
}

async fn run_by_hand(
    db: &DatabaseConnection,
    config: &AppConfig,
    name: &str,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let jobs_config = config.jobs()?;
    let registry = Arc::new(Registry::load(config)?);
    let bus = crate::bus::Bus::start(config, db).await?;
    let jobs = Jobs::new(db.clone(), bus, Clock::current(), jobs_config, registry);
    let result = super::scheduler::run_now(&jobs, db, name).await;
    jobs.bus().close();
    let enqueued = result?;
    match enqueued {
        Enqueued::New(id) => writeln!(out, "Schedule `{name}`: enqueued job #{id}.")?,
        Enqueued::Duplicate(id) => writeln!(
            out,
            "Schedule `{name}`: job #{id} of the same key already waits (unique); nothing new."
        )?,
        Enqueued::Merged(id) => writeln!(
            out,
            "Schedule `{name}`: merged into waiting job #{id} (debounce)."
        )?,
        Enqueued::Throttled { until } => writeln!(
            out,
            "Schedule `{name}`: throttled until {}.",
            until.format("%Y-%m-%d %H:%M:%S UTC")
        )?,
        Enqueued::HeldByDead { dead, until } => writeln!(
            out,
            "Schedule `{name}`: held by dead job #{dead} until {} (after_dead).",
            until.format("%Y-%m-%d %H:%M:%S UTC")
        )?,
    }
    Ok(())
}

async fn pause(
    db: &DatabaseConnection,
    name: &str,
    reason: Option<&str>,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let at = now(db).await?;
    let tx = db.begin().await?;
    dispatch!(&tx, command_timeout(&tx))?;
    let changed = dispatch!(&tx, pause(&tx, name, reason, at))?;
    tx.commit().await?;
    if changed == 0 {
        anyhow::bail!("no schedule `{name}`; `rwfw schedule list` shows them");
    }
    tracing::event!(target: super::TARGET, tracing::Level::INFO, schedule.name = %name, "schedule `{name}` paused");
    writeln!(
        out,
        "Schedule `{name}` paused: its times are not run until `rwfw schedule resume {name}`."
    )?;
    Ok(())
}

async fn resume(db: &DatabaseConnection, name: &str, out: &mut impl Write) -> anyhow::Result<()> {
    let row = row(db, name).await?;
    let at = now(db).await?;
    let next_at = from_definition(&row.definition)
        .and_then(|when| when.next_after(at.max(row.through)))
        .unwrap_or(row.next_at);
    let tx = db.begin().await?;
    dispatch!(&tx, command_timeout(&tx))?;
    dispatch!(&tx, resume(&tx, name, at, next_at))?;
    tx.commit().await?;
    tracing::event!(target: super::TARGET, tracing::Level::INFO, schedule.name = %name, "schedule `{name}` resumed");
    writeln!(
        out,
        "Schedule `{name}` resumed: the paused times are not run; next {}.",
        both(from_definition(&row.definition).as_ref(), next_at)
    )?;
    Ok(())
}

async fn forget(db: &DatabaseConnection, name: &str, out: &mut impl Write) -> anyhow::Result<()> {
    let row = row(db, name).await?;
    let at = now(db).await?;
    let cutoff = at - chrono::Duration::from_std(FORGET_AFTER).expect("2h");
    if row.seen_at >= cutoff {
        anyhow::bail!(
            "schedule `{name}` was seen by a worker {}; it comes back at the next worker round: \
             remove it from the code first",
            ago(at, row.seen_at)
        );
    }
    let tx = db.begin().await?;
    dispatch!(&tx, command_timeout(&tx))?;
    dispatch!(&tx, forget(&tx, name, cutoff))?;
    tx.commit().await?;
    tracing::event!(target: super::TARGET, tracing::Level::INFO, schedule.name = %name, "schedule `{name}` forgotten");
    writeln!(out, "Schedule `{name}` forgotten.")?;
    Ok(())
}
