//! The `limits:*` commands, as `<app> __rwfw limits:show` (`rwfw limits ..` hands them over). The
//! command does not build the app, so it does not see the limits `RwfwApp::limits` declares: it
//! works on the rows of `rwfw_rate_limits` (the `database` driver) and of the budgets.

use std::io::Write;

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection};

use super::{database, stored_forms};
use crate::clock::Clock;
use crate::config::{AppConfig, StoreDriver};
use crate::services::{Args, Cursor, Store, Swept, command_error, memory_note};
use crate::sql::sql;

/// The commands, for `command.rs`.
pub(crate) const COMMANDS: [&str; 3] = ["limits:show", "limits:reset", "limits:prune"];

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let args = Args::parse(command, args, &[])?;
    let db = crate::db::connect(config).await?;
    let result = run_on(&db, command, &args, config, out).await;
    let _ = db.close().await;
    result
}

async fn run_on(
    db: &DatabaseConnection,
    command: &str,
    args: &Args,
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let store = Store::new(db.clone(), Clock::current(), "rate limits", "");
    let driver = super::resolve_driver(config.limits()?.driver, db.get_database_backend());
    let memory = driver == StoreDriver::Memory;
    match command {
        "limits:show" => {
            args.at_most(command, 1, "[<name>]")?;
            if memory {
                memory_note("rate limits", out)?;
            }
            show(&store, args.positional.first().map(String::as_str), out).await
        }
        "limits:reset" => {
            let (name, key) = match args.positional.as_slice() {
                [name] => (name.as_str(), None),
                [name, key] => (name.as_str(), Some(key.as_str())),
                _ => anyhow::bail!("usage: limits:reset <name> [<key>]"),
            };
            if memory {
                memory_note("rate limits", out)?;
            }
            reset(&store, name, key, config.secret_key().as_deref(), out).await
        }
        "limits:prune" => {
            args.at_most(command, 0, "")?;
            prune(&store, out).await
        }
        other => anyhow::bail!("unknown command `{other}`"),
    }
}

/// Each name with keys in the table: how many rows, how many count now (`tat` ahead), and how
/// many of these the last hit refused.
async fn show(store: &Store, name: Option<&str>, out: &mut impl Write) -> anyhow::Result<()> {
    let table = match store.backend() {
        DatabaseBackend::Sqlite => sql!("rwfw_rate_limits"),
        _ => sql!("public.rwfw_rate_limits"),
    };
    let now = store.now_sql();
    let only = match name {
        Some(name) => sql!(" WHERE name = {name}"),
        None => crate::sql::Sql::new(),
    };
    let rows = sql!(
        "SELECT name, count(*) AS rows_n,
                sum(CASE WHEN tat > {now} THEN 1 ELSE 0 END) AS active,
                sum(CASE WHEN tat > {now} AND NOT allowed THEN 1 ELSE 0 END) AS refused
           FROM {table}{only} GROUP BY name ORDER BY name"
    )
    .all(store.db())
    .await
    .map_err(command_error)?;
    if rows.is_empty() {
        match name {
            Some(name) => writeln!(out, "No keys of `{name}` in rwfw_rate_limits.")?,
            None => writeln!(out, "No keys in rwfw_rate_limits.")?,
        }
        return Ok(());
    }
    let number = |row: &sea_orm::QueryResult, column: &str| -> anyhow::Result<String> {
        let n = row.try_get::<Option<i64>>("", column)?.unwrap_or_default();
        Ok(n.to_string())
    };
    let mut table = vec![[
        "NAME".to_string(),
        "KEYS".to_string(),
        "ACTIVE".to_string(),
        "REFUSED".to_string(),
    ]];
    for row in &rows {
        table.push([
            row.try_get("", "name")?,
            number(row, "rows_n")?,
            number(row, "active")?,
            number(row, "refused")?,
        ]);
    }
    crate::jobs::admin::print_table(&table, out)?;
    writeln!(
        out,
        "ACTIVE: keys still counting; REFUSED: those the last hit refused. A key with nothing \
         active is gone for the limit, and the cleanup deletes it."
    )?;
    Ok(())
}

/// Delete a key in every form it may be stored in, or every key of the limit.
async fn reset(
    store: &Store,
    name: &str,
    key: Option<&str>,
    secret: Option<&[u8]>,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    if !super::valid_name(name) {
        anyhow::bail!("`{name}` is not a rate limit's name");
    }
    let deleted = match key {
        None => database::reset(store, name, None)
            .await
            .map_err(command_error)?,
        Some(key) => {
            let mut deleted = 0;
            for form in stored_forms(name, key, secret) {
                deleted += database::reset(store, name, Some(&form))
                    .await
                    .map_err(command_error)?;
            }
            deleted
        }
    };
    let what = if key.is_some() {
        "the key"
    } else {
        "every key"
    };
    writeln!(
        out,
        "Deleted {deleted} row(s) of `{name}` ({what}). An instance that refused it a moment \
         ago lets it go within 5 s."
    )?;
    Ok(())
}

/// Sweep `rwfw_rate_limits` to the end, then the budgets: the expired reservations charged, the
/// old periods, the free slots and the idle partitions.
async fn prune(store: &Store, out: &mut impl Write) -> anyhow::Result<()> {
    let cursor = Cursor::default();
    let mut keys = 0;
    loop {
        let (n, done) =
            crate::services::sweep(store.db(), store.now_sql(), Swept::RateLimits, &cursor)
                .await
                .map_err(command_error)?;
        keys += n;
        if done {
            break;
        }
    }
    let mut charged = 0;
    loop {
        let n = crate::budget::database::charge_expired(store)
            .await
            .map_err(command_error)?;
        charged += n;
        if n < 500 {
            break;
        }
    }
    let mut budget_rows = 0;
    loop {
        let (n, done) = crate::budget::database::prune(store)
            .await
            .map_err(command_error)?;
        budget_rows += n;
        if done {
            break;
        }
    }
    writeln!(
        out,
        "Deleted {keys} expired rate-limit key(s) and {budget_rows} old budget row(s); charged \
         {charged} expired reservation(s) at their estimate."
    )?;
    Ok(())
}
