//! The `features:*` commands, as `<app> __rwfw features:list` (`rwfw features ..` hands them
//! over). The command does not build the app: the declarations are linked into its binary.

use std::io::Write;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection};

use super::{Feature, Features, Row, check_reason, names, store, table, table_error};
use crate::config::AppConfig;
use crate::services::Args;
use crate::sql::{get_bool, get_time, sql};

/// The commands, for `command.rs`.
pub(crate) const COMMANDS: [&str; 4] = [
    "features:list",
    "features:on",
    "features:off",
    "features:reset",
];

/// A row of the table.
struct Stored {
    name: String,
    enabled: bool,
    reason: Option<String>,
    changed_at: Option<DateTime<Utc>>,
}

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let allowed: &[&str] = match command {
        "features:on" | "features:off" => &["reason"],
        _ => &[],
    };
    let args = Args::parse(command, args, allowed)?;
    let declared = Features::declared()?;
    match command {
        "features:list" => args.at_most(command, 0, "")?,
        "features:on" | "features:off" => {
            if args.positional.is_empty() {
                anyhow::bail!("usage: {command} <name>.. [--reason <text>]");
            }
            for name in &args.positional {
                if find(&declared, name).is_none() {
                    return Err(unknown(name, &declared));
                }
            }
            check_reason(args.option("reason"))?;
        }
        "features:reset" => {
            if args.positional.len() != 1 {
                anyhow::bail!("usage: features:reset <name>");
            }
        }
        other => anyhow::bail!("unknown command `{other}`"),
    }
    let db = crate::db::connect(config).await?;
    let result = run_on(&db, command, &args, &declared, config, out).await;
    let _ = db.close().await;
    result
}

async fn run_on(
    db: &DatabaseConnection,
    command: &str,
    args: &Args,
    declared: &[Feature],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let rows = rows(db).await?;
    if command == "features:list" {
        return list(declared, &rows, out);
    }
    let row = |name: &str| rows.iter().find(|row| row.name == name);
    let reason = args.option("reason");
    let enabled = match command {
        "features:on" => Some(true),
        "features:off" => Some(false),
        _ => None,
    };
    let changes: Vec<(&str, Option<Row<'_>>)> = args
        .positional
        .iter()
        .map(|name| (name.as_str(), enabled.map(|enabled| (enabled, reason))))
        .collect();
    if enabled.is_none() {
        for &(name, _) in &changes {
            if find(declared, name).is_none() && row(name).is_none() {
                return Err(unknown(name, declared));
            }
        }
    }

    // Turning a feature off is what one does when something is wrong: a bus that does not answer
    // only makes the change slower to arrive.
    let bus = match crate::bus::Bus::start(config, db).await {
        Ok(bus) => Some(bus),
        Err(error) => {
            writeln!(
                out,
                "The bus does not answer ({error:#}): the app takes up to 30 s to see the change."
            )?;
            None
        }
    };
    let stored = store(db, bus.as_ref(), &changes).await;
    if let Some(bus) = &bus {
        bus.close();
    }
    stored?;

    for &(name, _) in &changes {
        let feature = find(declared, name);
        let before = row(name)
            .map(|row| row.enabled)
            .or_else(|| feature.map(|feature| feature.default));
        let after = enabled.or_else(|| feature.map(|feature| feature.default));
        let (Some(before), Some(after)) = (before, after) else {
            tracing::warn!(
                target: "rwfw::features",
                feature = name,
                "the row of the feature `{name}`, which is not declared, was deleted"
            );
            writeln!(out, "{name}: not declared; its row is deleted.")?;
            continue;
        };
        // At `warn`, which production keeps: this line is the only record of the change.
        tracing::warn!(
            target: "rwfw::features",
            feature = name,
            before,
            after,
            reason,
            "feature `{name}` set by command"
        );
        let source = if enabled.is_none() {
            " (the value of the code)"
        } else {
            ""
        };
        writeln!(out, "{name}: {} -> {}{source}", word(before), word(after))?;
    }
    if db.get_database_backend() == DatabaseBackend::Sqlite {
        writeln!(out, "The app takes up to 30 s to see it (SQLite).")?;
    }
    Ok(())
}

async fn rows(db: &DatabaseConnection) -> anyhow::Result<Vec<Stored>> {
    let table = table(db.get_database_backend());
    let rows = sql!("SELECT name, enabled, reason, changed_at FROM {table:raw} ORDER BY name")
        .all(db)
        .await
        .map_err(table_error)?;
    rows.iter()
        .map(|row| {
            Ok(Stored {
                name: row.try_get("", "name")?,
                enabled: get_bool(row, "enabled")?,
                reason: row.try_get("", "reason")?,
                changed_at: get_time(row, "changed_at")?,
            })
        })
        .collect()
}

/// Each declared feature, then the rows left of features that are not declared.
fn list(declared: &[Feature], rows: &[Stored], out: &mut impl Write) -> anyhow::Result<()> {
    let left: Vec<&Stored> = rows
        .iter()
        .filter(|row| find(declared, &row.name).is_none())
        .collect();
    if declared.is_empty() && left.is_empty() {
        writeln!(out, "No features.")?;
        return Ok(());
    }
    let line = |name: &str, value: bool, row: Option<&Stored>, about: &str| {
        [
            name.to_string(),
            word(value).to_string(),
            if row.is_some() { "command" } else { "code" }.to_string(),
            row.and_then(|row| row.changed_at)
                .map(|at| at.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                .unwrap_or_else(|| "-".to_string()),
            row.and_then(|row| row.reason.as_deref())
                .filter(|reason| !reason.is_empty())
                .map_or_else(|| "-".to_string(), one_line),
            one_line(about),
        ]
    };
    let mut table = vec![[
        "NAME".to_string(),
        "VALUE".to_string(),
        "SOURCE".to_string(),
        "SINCE".to_string(),
        "REASON".to_string(),
        "DESCRIPTION".to_string(),
    ]];
    for feature in declared {
        let row = rows.iter().find(|row| row.name == feature.name);
        let value = row.map_or(feature.default, |row| row.enabled);
        table.push(line(feature.name, value, row, feature.about()));
    }
    for row in left {
        table.push(line(&row.name, row.enabled, Some(row), "not declared"));
    }
    crate::jobs::admin::print_table(&table, out)
}

/// `text` without what would break a line of the table.
fn one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
}

fn word(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

fn find<'a>(declared: &'a [Feature], name: &str) -> Option<&'a Feature> {
    declared.iter().find(|feature| feature.name == name)
}

fn unknown(name: &str, declared: &[Feature]) -> anyhow::Error {
    anyhow::anyhow!("no feature is named `{name}`; {}", names(declared))
}
