//! The `cache:*` commands, as `<app> __rwfw cache:clear` (`rwfw cache ..` hands them over). They
//! work on the `rwfw_cache` table of the `database` driver: the `memory` driver lives in each
//! process, which a command does not reach.

use std::io::Write;

use sea_orm::{ConnectionTrait, DatabaseConnection};

use super::database;
use crate::clock::Clock;
use crate::config::{AppConfig, StoreDriver};
use crate::services::{Args, Cursor, Store, Swept, command_error, memory_note};

/// The commands, for `command.rs`.
pub(crate) const COMMANDS: [&str; 2] = ["cache:clear", "cache:prune"];

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let args = Args::parse(command, args, &["prefix", "tenant"])?;
    args.at_most(command, 0, "[--prefix P] [--tenant T]")?;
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
    let driver = crate::limits::resolve_driver(config.cache()?.driver, db.get_database_backend());
    if driver == StoreDriver::Memory {
        memory_note("cache entries", out)?;
    }
    match command {
        "cache:clear" => {
            let deleted = database::clear(db, args.option("tenant"), args.option("prefix"))
                .await
                .map_err(command_error)?;
            writeln!(out, "Deleted {deleted} cache entr{}.", plural_y(deleted))?;
        }
        "cache:prune" => {
            if args.option("prefix").is_some() || args.option("tenant").is_some() {
                anyhow::bail!("`cache:prune` takes no option");
            }
            let store = Store::new(db.clone(), Clock::current(), "cache", "");
            let cursor = Cursor::default();
            let mut deleted = 0;
            loop {
                let (n, done) = crate::services::sweep(db, store.now_sql(), Swept::Cache, &cursor)
                    .await
                    .map_err(command_error)?;
                deleted += n;
                if done {
                    break;
                }
            }
            writeln!(
                out,
                "Deleted {deleted} expired cache entr{}.",
                plural_y(deleted)
            )?;
        }
        other => anyhow::bail!("unknown command `{other}`"),
    }
    Ok(())
}

fn plural_y(n: u64) -> &'static str {
    if n == 1 { "y" } else { "ies" }
}
