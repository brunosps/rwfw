//! The `jobs:*` commands, as `<app> __rwfw jobs:status` and the others (`rwfw jobs ..` hands
//! them over). They connect as the login, so they see every tenant. The ones that make jobs
//! ready publish `rwfw.jobs`.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{DatabaseConnection, TransactionTrait};

use super::driver::{self, Filter, dispatch};
use super::registry::Registry;
use super::{Jobs, human, thousands};
use crate::clock::Clock;
use crate::config::AppConfig;

/// The commands, for the help of `command.rs`.
pub(crate) const COMMANDS: [&str; 10] = [
    "jobs:status",
    "jobs:list",
    "jobs:show",
    "jobs:retry",
    "jobs:cancel",
    "jobs:pause",
    "jobs:resume",
    "jobs:purge",
    "jobs:batches",
    "jobs:batch",
];

/// The longest args `jobs:list` prints.
const ARGS_WIDTH: usize = 60;
/// The longest error `jobs:list` prints.
const ERROR_WIDTH: usize = 80;

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let admin = Admin::open(config).await?;
    let result = admin.run(command, args, out).await;
    admin.close().await;
    result
}

struct Admin {
    db: DatabaseConnection,
    jobs: Jobs,
}

impl Admin {
    async fn open(config: &AppConfig) -> anyhow::Result<Self> {
        let db = crate::db::connect(config).await?;
        if !dispatch!(&db, table_exists(&db))? {
            anyhow::bail!("the rwfw_jobs table is missing: run the app's `migrate` command");
        }
        let jobs_config = config.jobs()?;
        let registry = Arc::new(Registry::load(config)?);
        let bus = crate::bus::Bus::start(config, &db).await?;
        let jobs = Jobs::new(db.clone(), bus, Clock::current(), jobs_config, registry);
        Ok(Admin { db, jobs })
    }

    async fn close(self) {
        self.jobs.bus().close();
        let _ = self.db.close().await;
    }

    async fn run(
        &self,
        command: &str,
        args: &[String],
        out: &mut impl Write,
    ) -> anyhow::Result<()> {
        match command {
            "jobs:status" => {
                Flags::parse(command, args, &[])?.no_positional(command)?;
                self.status(out).await
            }
            "jobs:list" => {
                let flags = Flags::parse(
                    command,
                    args,
                    &[
                        ("--state", true),
                        ("--queue", true),
                        ("--name", true),
                        ("--limit", true),
                    ],
                )?;
                flags.no_positional(command)?;
                self.list(&flags, out).await
            }
            "jobs:show" => {
                let flags = Flags::parse(command, args, &[])?;
                let [id] = flags.ids(command)?[..] else {
                    anyhow::bail!("`jobs:show` takes one job id");
                };
                self.show(id, out).await
            }
            "jobs:retry" => {
                let flags = Flags::parse(
                    command,
                    args,
                    &[
                        ("--dead", false),
                        ("--name", true),
                        ("--since", true),
                        ("--limit", true),
                        ("--no-expire", false),
                        ("--yes", false),
                    ],
                )?;
                self.retry(&flags, out).await
            }
            "jobs:cancel" => {
                let flags = Flags::parse(
                    command,
                    args,
                    &[("--name", true), ("--state", true), ("--batch", true)],
                )?;
                self.cancel(&flags, out).await
            }
            "jobs:pause" | "jobs:resume" => {
                let flags = Flags::parse(command, args, &[("--all", false), ("--reason", true)])?;
                self.pause_or_resume(command == "jobs:pause", &flags, out)
                    .await
            }
            "jobs:purge" => {
                let flags = Flags::parse(
                    command,
                    args,
                    &[
                        ("--state", true),
                        ("--name", true),
                        ("--before", true),
                        ("--yes", false),
                    ],
                )?;
                flags.no_positional(command)?;
                self.purge(&flags, out).await
            }
            "jobs:batches" => {
                let flags = Flags::parse(command, args, &[("--open", false), ("--name", true)])?;
                flags.no_positional(command)?;
                self.batches(&flags, out).await
            }
            "jobs:batch" => {
                let flags = Flags::parse(command, args, &[])?;
                let [id] = &flags.positional[..] else {
                    anyhow::bail!("`jobs:batch` takes one batch id");
                };
                self.batch(id, out).await
            }
            other => anyhow::bail!("Unknown RWFW app command: {other}"),
        }
    }

    /// Every queue: the ones a job of this binary names, and the ones the table knows.
    async fn queues(&self) -> anyhow::Result<BTreeSet<String>> {
        let db = &self.db;
        let mut queues = self.jobs.registry().queues.clone();
        for row in dispatch!(db, queue_rows(db))? {
            queues.insert(row.name);
        }
        Ok(queues)
    }

    async fn status(&self, out: &mut impl Write) -> anyhow::Result<()> {
        let db = &self.db;
        let stats = self.jobs.stats().await?;
        let rows: HashMap<String, driver::QueueRow> = dispatch!(db, queue_rows(db))?
            .into_iter()
            .map(|row| (row.name.clone(), row))
            .collect();
        if stats.is_empty() {
            writeln!(out, "No queues.")?;
            return Ok(());
        }
        let now = self.jobs.clock().now();
        let heartbeat = self.jobs.config().heartbeat_secs as i64;
        let mut table = vec![[
            "QUEUE".to_string(),
            "SCHEDULED".into(),
            "AVAILABLE".into(),
            "RUNNING".into(),
            "DEAD".into(),
            "HEAD WAIT".into(),
            "PAUSED".into(),
            "LAST WORKER".into(),
        ]];
        for queue in &stats {
            let row = rows.get(&queue.queue);
            let paused = match row.and_then(|row| row.paused_at) {
                None => "-".to_string(),
                Some(at) => {
                    let drained = queue.running == 0 && (now - at).num_seconds() > heartbeat;
                    let reason = row
                        .and_then(|row| row.paused_reason.clone())
                        .filter(|reason| !reason.is_empty())
                        .map(|reason| format!(" ({reason})"))
                        .unwrap_or_default();
                    format!(
                        "{}{}{reason}",
                        time(at),
                        if drained { ", drained" } else { "" }
                    )
                }
            };
            let worker = match row.and_then(|row| row.worked_at) {
                None => "never".to_string(),
                Some(at) => format!(
                    "{} {}",
                    row.and_then(|row| row.worked_by.clone())
                        .unwrap_or_default(),
                    time(at)
                ),
            };
            table.push([
                queue.queue.clone(),
                thousands(queue.scheduled),
                thousands(queue.available),
                thousands(queue.running),
                thousands(queue.dead),
                queue.head_wait.map(human).unwrap_or_else(|| "-".into()),
                paused,
                worker,
            ]);
        }
        print_table(&table, out)
    }

    async fn list(&self, flags: &Flags, out: &mut impl Write) -> anyhow::Result<()> {
        let db = &self.db;
        let state = flags.value("--state");
        if let Some(state) = state {
            check_state(state, &STATES)?;
        }
        let limit = flags.number("--limit")?.unwrap_or(50);
        let rows = dispatch!(
            db,
            list(
                db,
                state,
                flags.value("--queue"),
                flags.value("--name"),
                limit
            )
        )?;
        if rows.is_empty() {
            writeln!(out, "No jobs.")?;
            return Ok(());
        }
        let mut table = vec![[
            "ID".to_string(),
            "NAME".into(),
            "QUEUE".into(),
            "STATE".into(),
            "ATTEMPT".into(),
            "RUN AT".into(),
            "LAST ERROR".into(),
            "ARGS".into(),
        ]];
        for (info, args, sensitive) in rows {
            let args = match (sensitive, args) {
                (true, _) => "<sensitive>".to_string(),
                (false, None) => "-".to_string(),
                (false, Some(args)) => cut(&args.to_string(), ARGS_WIDTH),
            };
            table.push([
                info.id().get().to_string(),
                info.name().to_string(),
                info.queue().to_string(),
                info.state().as_str().to_string(),
                info.attempt().to_string(),
                time(info.run_at()),
                cut(info.last_error().unwrap_or("-"), ERROR_WIDTH),
                args,
            ]);
        }
        print_table(&table, out)
    }

    async fn show(&self, id: i64, out: &mut impl Write) -> anyhow::Result<()> {
        let db = &self.db;
        let Some(columns) = dispatch!(db, show(db, id))? else {
            anyhow::bail!("job #{id} does not exist");
        };
        let sensitive = columns
            .iter()
            .any(|(column, value)| *column == "sensitive" && is_true(value.as_deref()));
        // The chain and the batch have a query of their own: no args, only names.
        let mut columns = columns;
        if let Some(grouped) = dispatch!(db, grouped(db, id))? {
            columns.push(("chain", Some(grouped.chain_line())));
            columns.push(("batch", Some(grouped.batch_line())));
        }
        let width = columns
            .iter()
            .map(|(column, _)| column.len())
            .max()
            .unwrap_or(0);
        for (column, value) in columns {
            let value = match (column, value) {
                ("args", Some(_)) if sensitive => "<sensitive>".to_string(),
                (_, Some(value)) => value,
                (_, None) => "-".to_string(),
            };
            writeln!(out, "{column:width$}  {value}")?;
        }
        Ok(())
    }

    async fn retry(&self, flags: &Flags, out: &mut impl Write) -> anyhow::Result<()> {
        let db = &self.db;
        let no_expire = flags.has("--no-expire");
        let ids = if flags.has("--dead") {
            flags.no_positional("jobs:retry --dead")?;
            let Some(limit) = flags.number("--limit")? else {
                anyhow::bail!(
                    "jobs:retry --dead needs --limit N: it shows the count first, so a retry does \
                     not refill the queue with every dead job"
                );
            };
            let since = flags.age("--since")?;
            let now = self.jobs.now();
            let (total, ids) =
                dispatch!(db, dead_ids(db, flags.value("--name"), since, limit, now))?;
            writeln!(
                out,
                "{} dead jobs match; this retries {} of them.",
                thousands(total),
                thousands(ids.len() as u64)
            )?;
            if ids.is_empty() {
                return Ok(());
            }
            if !flags.has("--yes") {
                anyhow::bail!("Nothing was retried. Run it again with --yes to do it.");
            }
            ids
        } else {
            for flag in ["--name", "--since", "--limit", "--yes"] {
                if flags.has(flag) {
                    anyhow::bail!("`{flag}` goes with jobs:retry --dead");
                }
            }
            let ids = flags.ids("jobs:retry")?;
            if ids.is_empty() {
                anyhow::bail!("jobs:retry takes job ids, or --dead with --limit N");
            }
            ids
        };
        let mut queues = BTreeSet::new();
        let mut refused = 0;
        for id in &ids {
            match self.retry_one(*id, no_expire).await? {
                Ok(queue) => {
                    writeln!(out, "Retried job #{id}")?;
                    // Read after the retry, which counts a member that ended without a count: it
                    // runs on its own as well as one the batch counted before.
                    let counted = dispatch!(db, grouped(db, *id))?
                        .and_then(|grouped| grouped.counted.then_some(grouped.batch_id).flatten());
                    if let Some(batch) = counted {
                        writeln!(
                            out,
                            "warning: job #{id} is counted by batch {batch}; it runs on its own"
                        )?;
                    }
                    queues.insert(queue);
                }
                Err(why) => {
                    writeln!(out, "{why}")?;
                    refused += 1;
                }
            }
        }
        self.jobs
            .wake(db, queues.iter().map(String::as_str))
            .await?;
        if refused > 0 {
            anyhow::bail!("{refused} of {} jobs were not retried", ids.len());
        }
        Ok(())
    }

    /// The queue of the job retried, or why it was not.
    async fn retry_one(&self, id: i64, no_expire: bool) -> anyhow::Result<Result<String, String>> {
        let db = &self.db;
        let Some(target) = dispatch!(db, retry_target(db, id))? else {
            return Ok(Err(format!("job #{id} does not exist")));
        };
        if !matches!(target.state.as_str(), "dead" | "cancelled") {
            return Ok(Err(format!(
                "job #{id} is {}; only dead and cancelled jobs are retried",
                target.state
            )));
        }
        if target.hook_pending {
            return Ok(Err(format!(
                "job #{id} has its on_dead pending; retry it after the hook runs"
            )));
        }
        if !target.has_args {
            return Ok(Err(if target.sensitive {
                format!("job #{id} is sensitive and its args are gone")
            } else {
                format!("job #{id} has no args to run with")
            }));
        }
        let now = self.jobs.now();
        // A mail's row goes back to `queued` with its job, in one transaction: a worker that
        // ran the job before would find the row final and send nothing.
        let mail = target.name.starts_with(crate::jobs::registry::MAIL_PREFIX);
        let tx = db.begin().await?;
        crate::jobs::group::count_before_retry(&self.jobs, &tx, id).await?;
        let retried = dispatch!(&tx, retry(&tx, id, no_expire, now));
        if mail && matches!(retried, Ok(true)) {
            let at = self.jobs.clock().now();
            if let Some(row) = crate::mail::ledger::by_job(&tx, id).await? {
                crate::mail::ledger::requeue(&tx, row.id, at).await?;
            }
        }
        if matches!(retried, Ok(true)) {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        match retried {
            Ok(true) => Ok(Ok(target.queue)),
            Ok(false) => Ok(Err(format!(
                "job #{id} changed meanwhile; look at it again"
            ))),
            Err(error) if driver::is_unique_violation(&error) => {
                let holder = dispatch!(db, key_holder(db, id))?;
                Ok(Err(match holder {
                    Some(holder) => format!(
                        "job #{id} cannot be retried: job #{holder} with the same key is \
                         waiting or running"
                    ),
                    None => format!(
                        "job #{id} cannot be retried: another job with the same key is waiting \
                         or running"
                    ),
                }))
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn cancel(&self, flags: &Flags, out: &mut impl Write) -> anyhow::Result<()> {
        let db = &self.db;
        let now = self.jobs.now();
        let reason = "cancelled by jobs:cancel";
        if let Some(batch) = flags.value("--batch") {
            flags.no_positional("jobs:cancel --batch")?;
            for flag in ["--name", "--state"] {
                if flags.has(flag) {
                    anyhow::bail!("`{flag}` does not go with jobs:cancel --batch");
                }
            }
            // The core says only whether the batch was there: the counts are the members that
            // waited or ran just before, so a member that ended in between is counted anyway.
            let live = dispatch!(db, batch_live(db, batch))?;
            // A raw connection sees only the batches of no tenant; the CLI sees every tenant's,
            // as the other commands do, so it goes through an unscoped transaction.
            let tx = crate::scope::Scope::unscoped("rwfw jobs cancel --batch")
                .begin(db)
                .await?;
            let found = self.jobs.cancel_batch_in(&tx, batch).await?;
            if !found {
                tx.rollback().await?;
                anyhow::bail!("batch {batch} does not exist");
            }
            tx.commit().await?;
            writeln!(
                out,
                "Cancelled {} waiting jobs of batch {batch}.",
                thousands(live.waiting as u64)
            )?;
            if live.running > 0 {
                writeln!(
                    out,
                    "Asked {} running jobs of batch {batch} to cancel.",
                    thousands(live.running as u64)
                )?;
            }
            return Ok(());
        }
        if let Some(name) = flags.value("--name") {
            flags.no_positional("jobs:cancel --name")?;
            let state = flags.value("--state");
            if let Some(state) = state {
                check_state(state, &["scheduled", "available"])?;
            }
            let cancelled = dispatch!(db, cancel_named(db, name, state, reason, now))?;
            writeln!(
                out,
                "Cancelled {} waiting jobs `{name}`.",
                thousands(cancelled.len() as u64)
            )?;
            if state.is_none() {
                let asked = dispatch!(db, request_cancel_named(db, name, now))?;
                if asked > 0 {
                    writeln!(
                        out,
                        "Asked {} running jobs `{name}` to cancel.",
                        thousands(asked)
                    )?;
                }
            }
            return Ok(());
        }
        if flags.has("--state") {
            anyhow::bail!("`--state` goes with jobs:cancel --name");
        }
        let ids = flags.ids("jobs:cancel")?;
        if ids.is_empty() {
            anyhow::bail!("jobs:cancel takes job ids, --name or --batch");
        }
        let all = Filter {
            all: true,
            tenant: String::new(),
        };
        let mut missed = 0;
        for id in &ids {
            if dispatch!(db, cancel_waiting(db, *id, &all, reason, now))? {
                writeln!(out, "Cancelled job #{id}")?;
            } else if dispatch!(db, request_cancel(db, *id, &all, now))? {
                writeln!(out, "Asked running job #{id} to cancel")?;
            } else {
                writeln!(out, "job #{id} is not waiting or running")?;
                missed += 1;
            }
        }
        if missed > 0 {
            anyhow::bail!("{missed} of {} jobs were not cancelled", ids.len());
        }
        Ok(())
    }

    async fn batches(&self, flags: &Flags, out: &mut impl Write) -> anyhow::Result<()> {
        let db = &self.db;
        let limit = 50; // As `jobs:list`.
        let rows = dispatch!(
            db,
            batches(db, flags.has("--open"), flags.value("--name"), limit)
        )?;
        if rows.is_empty() {
            writeln!(out, "No batches.")?;
            return Ok(());
        }
        let mut table = vec![[
            "ID".to_string(),
            "NAME".into(),
            "TOTAL".into(),
            "PENDING".into(),
            "FAILED".into(),
            "CANCELLED".into(),
            "CREATED".into(),
            "FINISHED".into(),
        ]];
        for batch in rows {
            table.push([
                batch.id,
                batch.name,
                thousands(batch.total.max(0) as u64),
                thousands(batch.pending.max(0) as u64),
                thousands(batch.failed.max(0) as u64),
                thousands(batch.cancelled.max(0) as u64),
                time(batch.created_at),
                batch.finished_at.map(time).unwrap_or_else(|| "-".into()),
            ]);
        }
        print_table(&table, out)
    }

    async fn batch(&self, id: &str, out: &mut impl Write) -> anyhow::Result<()> {
        let db = &self.db;
        let Some(batch) = dispatch!(db, batch_line(db, id))? else {
            anyhow::bail!("batch {id} does not exist");
        };
        let at = |at: Option<DateTime<Utc>>| at.map(time).unwrap_or_else(|| "-".into());
        let callbacks = batch.callback_names();
        let callbacks = if callbacks.is_empty() {
            "-".to_string()
        } else {
            callbacks
                .iter()
                .map(|(which, name)| format!("{which}: {name}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let lines = [
            ("id", batch.id.clone()),
            ("name", batch.name.clone()),
            ("total", batch.total.to_string()),
            ("pending", batch.pending.to_string()),
            ("completed", batch.completed.to_string()),
            ("failed", batch.failed.to_string()),
            ("cancelled", batch.cancelled.to_string()),
            ("created_at", time(batch.created_at)),
            ("caught_at", at(batch.caught_at)),
            ("cancelled_at", at(batch.cancelled_at)),
            ("finished_at", at(batch.finished_at)),
            ("callbacks", callbacks),
        ];
        let width = lines.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
        for (name, value) in lines {
            writeln!(out, "{name:width$}  {value}")?;
        }
        let members = dispatch!(db, batch_members(db, id, super::admin_groups::MEMBERS))?;
        if members.is_empty() {
            return Ok(());
        }
        writeln!(out)?;
        writeln!(
            out,
            "The first {} members that did not complete:",
            members.len()
        )?;
        let mut table = vec![[
            "ID".to_string(),
            "NAME".into(),
            "STATE".into(),
            "DEAD REASON".into(),
        ]];
        for member in members {
            table.push([
                member.id.to_string(),
                member.name,
                member.state,
                member.dead_reason.unwrap_or_else(|| "-".into()),
            ]);
        }
        print_table(&table, out)
    }

    async fn pause_or_resume(
        &self,
        pause: bool,
        flags: &Flags,
        out: &mut impl Write,
    ) -> anyhow::Result<()> {
        let command = if pause { "jobs:pause" } else { "jobs:resume" };
        if !pause && flags.has("--reason") {
            anyhow::bail!("`--reason` goes with jobs:pause");
        }
        let queues: Vec<String> = if flags.has("--all") {
            flags.no_positional(command)?;
            self.queues().await?.into_iter().collect()
        } else {
            if flags.positional.is_empty() {
                anyhow::bail!("{command} takes a queue, or --all");
            }
            flags.positional.clone()
        };
        let reason = flags.value("--reason").unwrap_or("paused by jobs:pause");
        for queue in &queues {
            if pause {
                self.jobs.pause(queue, reason).await?;
                writeln!(out, "Paused queue `{queue}`")?;
            } else {
                self.jobs.resume(queue).await?;
                writeln!(out, "Resumed queue `{queue}`")?;
            }
        }
        if pause {
            writeln!(
                out,
                "A paused queue has drained when jobs:status shows it `drained`: no job running, \
                 {}s after the pause.",
                self.jobs.config().heartbeat_secs
            )?;
        }
        Ok(())
    }

    async fn purge(&self, flags: &Flags, out: &mut impl Write) -> anyhow::Result<()> {
        let db = &self.db;
        let Some(state) = flags.value("--state") else {
            anyhow::bail!("jobs:purge needs --state dead, completed or cancelled");
        };
        check_state(state, &["dead", "completed", "cancelled"])?;
        let Some(before) = flags.age("--before")? else {
            anyhow::bail!("jobs:purge needs --before, such as --before 7d");
        };
        let name = flags.value("--name");
        let now = self.jobs.now();
        let total = dispatch!(db, purge_count(db, state, name, before, now))?;
        writeln!(
            out,
            "{} {state} jobs finished more than {} ago match.",
            thousands(total),
            human(Duration::from_secs_f64(before))
        )?;
        if total == 0 {
            return Ok(());
        }
        if !flags.has("--yes") {
            anyhow::bail!("Nothing was deleted. Run it again with --yes to do it.");
        }
        let mut deleted = 0;
        loop {
            let batch = dispatch!(db, purge(db, state, name, before, now))?;
            deleted += batch;
            if batch < 1000 {
                break;
            }
        }
        writeln!(out, "Deleted {} jobs.", thousands(deleted))?;
        Ok(())
    }
}

const STATES: [&str; 6] = [
    "scheduled",
    "available",
    "running",
    "completed",
    "dead",
    "cancelled",
];

fn check_state(state: &str, allowed: &[&str]) -> anyhow::Result<()> {
    if allowed.contains(&state) {
        Ok(())
    } else {
        anyhow::bail!("`{state}` is not a state here; use {}", allowed.join(", "))
    }
}

/// The arguments of one command: its flags, and the rest in order.
#[derive(Debug, Default)]
struct Flags {
    values: HashMap<&'static str, Option<String>>,
    positional: Vec<String>,
}

impl Flags {
    /// `known` holds each flag and whether it takes a value.
    fn parse(
        command: &str,
        args: &[String],
        known: &[(&'static str, bool)],
    ) -> anyhow::Result<Self> {
        let mut flags = Flags::default();
        let mut args = args.iter();
        while let Some(argument) = args.next() {
            if !argument.starts_with("--") {
                flags.positional.push(argument.clone());
                continue;
            }
            let Some((flag, takes_value)) =
                known.iter().find(|(flag, _)| *flag == argument.as_str())
            else {
                let names: Vec<&str> = known.iter().map(|(flag, _)| *flag).collect();
                anyhow::bail!(
                    "`{command}` does not take `{argument}`{}",
                    if names.is_empty() {
                        String::new()
                    } else {
                        format!("; it takes {}", names.join(", "))
                    }
                );
            };
            let value = if *takes_value {
                Some(
                    args.next()
                        .filter(|value| !value.starts_with("--"))
                        .ok_or_else(|| anyhow::anyhow!("`{flag}` needs a value"))?
                        .clone(),
                )
            } else {
                None
            };
            flags.values.insert(flag, value);
        }
        Ok(flags)
    }

    fn has(&self, flag: &str) -> bool {
        self.values.contains_key(flag)
    }

    fn value(&self, flag: &str) -> Option<&str> {
        self.values.get(flag).and_then(|value| value.as_deref())
    }

    fn number(&self, flag: &str) -> anyhow::Result<Option<u32>> {
        self.value(flag)
            .map(|value| {
                value
                    .parse::<u32>()
                    .ok()
                    .filter(|number| *number > 0)
                    .ok_or_else(|| anyhow::anyhow!("`{flag}` takes a number, 1 or more"))
            })
            .transpose()
    }

    /// `30m`, `2h`, `7d` or `45s`, in seconds.
    fn age(&self, flag: &str) -> anyhow::Result<Option<f64>> {
        self.value(flag)
            .map(|value| {
                parse_age(value).ok_or_else(|| {
                    anyhow::anyhow!("`{flag}` takes an age such as 30m, 2h or 7d, not `{value}`")
                })
            })
            .transpose()
    }

    fn ids(&self, command: &str) -> anyhow::Result<Vec<i64>> {
        self.positional
            .iter()
            .map(|id| {
                id.trim_start_matches('#')
                    .parse::<i64>()
                    .map_err(|_| anyhow::anyhow!("`{command}` takes job ids, not `{id}`"))
            })
            .collect()
    }

    fn no_positional(&self, command: &str) -> anyhow::Result<()> {
        match self.positional.first() {
            Some(argument) => anyhow::bail!("`{command}` takes no argument `{argument}`"),
            None => Ok(()),
        }
    }
}

pub(crate) fn parse_age(text: &str) -> Option<f64> {
    let split = text.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok()?;
    let unit = match unit {
        "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        "d" => 86_400.0,
        _ => return None,
    };
    (number > 0.0).then_some(number * unit)
}

fn is_true(value: Option<&str>) -> bool {
    matches!(value, Some("true" | "1" | "t"))
}

pub(crate) fn time(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// The first `width` characters, with `…` when cut, on one line.
pub(crate) fn cut(text: &str, width: usize) -> String {
    let line = text.replace(['\n', '\r'], " ");
    if line.chars().count() <= width {
        return line;
    }
    let mut cut: String = line.chars().take(width.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

pub(crate) fn print_table<const N: usize>(
    rows: &[[String; N]],
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let mut widths = [0usize; N];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    for row in rows {
        let line: Vec<String> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        writeln!(out, "{}", line.join("  ").trim_end())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages() {
        assert_eq!(parse_age("45s"), Some(45.0));
        assert_eq!(parse_age("30m"), Some(1800.0));
        assert_eq!(parse_age("2h"), Some(7200.0));
        assert_eq!(parse_age("7d"), Some(604_800.0));
        assert_eq!(parse_age("7"), None);
        assert_eq!(parse_age("0d"), None);
        assert_eq!(parse_age("1w"), None);
    }

    #[test]
    fn flags() {
        let args: Vec<String> = ["12", "--limit", "5", "--yes"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let flags =
            Flags::parse("jobs:retry", &args, &[("--limit", true), ("--yes", false)]).unwrap();
        assert_eq!(flags.ids("jobs:retry").unwrap(), [12]);
        assert_eq!(flags.number("--limit").unwrap(), Some(5));
        assert!(flags.has("--yes"));
        let error = Flags::parse("jobs:retry", &args[..1], &[])
            .and_then(|_| Flags::parse("jobs:retry", &["--nope".into()], &[]))
            .unwrap_err();
        assert!(error.to_string().contains("does not take `--nope`"));
        let error =
            Flags::parse("jobs:list", &["--limit".into()], &[("--limit", true)]).unwrap_err();
        assert!(error.to_string().contains("needs a value"));
    }

    #[test]
    fn cutting() {
        assert_eq!(cut("short", 10), "short");
        assert_eq!(cut("a longer text", 6), "a lon…");
        assert_eq!(cut("two\nlines", 20), "two lines");
    }
}
