//! The `budgets:*` commands, as `<app> __rwfw budgets:show` (`rwfw budgets ..` hands them over).
//! The command does not build the app, so it reads the budget's rows, not its declaration: the
//! spend limit's cap is the `cap` column, written by each reservation.

use std::io::Write;

use sea_orm::DatabaseConnection;

use super::database;
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::services::{Args, Store, command_error, from_micros};

/// The commands, for `command.rs`.
pub(crate) const COMMANDS: [&str; 2] = ["budgets:show", "budgets:resume"];

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let args = Args::parse(command, args, &["partition"])?;
    let name = match args.positional.as_slice() {
        [name] => name.clone(),
        _ => anyhow::bail!("usage: {command} <name> [--partition P]"),
    };
    if !crate::limits::valid_name(&name) {
        anyhow::bail!("`{name}` is not a budget's name");
    }
    let given = args.option("partition").unwrap_or_default();
    // The partition as `Permit::partition` stores it.
    let partition = if given.is_empty() {
        String::new()
    } else {
        crate::limits::stored_key(&name, given, false, None)
    };
    let db = crate::db::connect(config).await?;
    let result = run_on(&db, command, &name, given, &partition, out).await;
    let _ = db.close().await;
    result
}

async fn run_on(
    db: &DatabaseConnection,
    command: &str,
    name: &str,
    given: &str,
    partition: &str,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let store = Store::new(db.clone(), Clock::current(), "budgets", "");
    let title = if given.is_empty() {
        format!("budget `{name}`")
    } else {
        format!("budget `{name}`, partition `{given}`")
    };
    match command {
        "budgets:show" => show(&store, name, partition, &title, out).await,
        "budgets:resume" => {
            let changed = database::resume(db, name, partition)
                .await
                .map_err(command_error)?;
            if changed == 0 {
                writeln!(
                    out,
                    "Nothing to resume: {title} has no pause nor failures on record."
                )?;
            } else {
                writeln!(
                    out,
                    "Resumed {title}: the pause is lifted and the failures are zero."
                )?;
            }
            Ok(())
        }
        other => anyhow::bail!("unknown command `{other}`"),
    }
}

async fn show(
    store: &Store,
    name: &str,
    partition: &str,
    title: &str,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let state = database::read(store, name, partition)
        .await
        .map_err(command_error)?;
    let slots = database::slots_taken(store, name, partition)
        .await
        .map_err(command_error)?;
    let periods = database::periods(store, name, partition, 2)
        .await
        .map_err(command_error)?;
    let at = |micros: i64| {
        from_micros(micros)
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string()
    };
    let now = state.now;
    writeln!(out, "{}{}", title[..1].to_uppercase(), &title[1..])?;
    let pause = match (state.paused_until, state.pause_reason.as_deref()) {
        (Some(until), reason) if until > now => {
            format!("until {} ({})", at(until), reason.unwrap_or("unknown"))
        }
        _ => "none".to_string(),
    };
    writeln!(out, "  pause:     {pause}")?;
    writeln!(out, "  failures:  {}", state.failures)?;
    let probe = match state.probe_until {
        Some(until) if until > now => format!("out until {}", at(until)),
        _ => "none".to_string(),
    };
    writeln!(out, "  probe:     {probe}")?;
    writeln!(out, "  slots:     {slots} held")?;
    if periods.is_empty() {
        writeln!(out, "  spend:     no period on record")?;
    }
    for (i, (period, spent, reserved, cap)) in periods.iter().enumerate() {
        let label = if i == 0 {
            "  spend:    "
        } else {
            "           "
        };
        writeln!(
            out,
            "{label} period from {period}: spent {spent}, reserved {reserved}, cap {cap}"
        )?;
    }
    Ok(())
}
