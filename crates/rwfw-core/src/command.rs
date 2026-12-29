//! The commands `rwfw` runs inside the app's binary: `<app> __rwfw <command>`. The `main.rs`
//! of a generated app hands them here:
//!
//! ```ignore
//! if args.next().as_deref() == Some("__rwfw") {
//!     let args: Vec<String> = args.collect();
//!     return rwfw_core::command::run(&args, &config, app::run_migrations, app::registered_modules)
//!         .await;
//! }
//! ```
//!
//! - `migrate` applies what is pending, through the app's `run_migrations`, which may fix the
//!   order of the modules.
//! - `migrate:status` prints each migration and where it stands. It fails when one changed
//!   after it ran, because the next `migrate` would stop on it.
//! - `migrate:rollback [--step N] [--force]` undoes the last batch, or the last N migrations.
//!   With `env: production` it only lists them, unless `--force`.
//! - `jobs:status`, `jobs:list`, `jobs:show`, `jobs:retry`, `jobs:cancel`, `jobs:pause`,
//!   `jobs:resume`, `jobs:purge`, `jobs:batches` and `jobs:batch` look at and fix the job queue (`docs/JOBS.md`).
//! - `schedule:list`, `schedule:show`, `schedule:run`, `schedule:pause`, `schedule:resume` and
//!   `schedule:forget` look at and steer the schedules, from their rows (`docs/SCHEDULE.md`).
//! - `cache:clear` and `cache:prune` empty the `database` driver's cache (`docs/CACHE.md`).
//! - `limits:show`, `limits:reset` and `limits:prune` look at and clear the rate limits' keys;
//!   `budgets:show` and `budgets:resume` look at a budget and lift its pause
//!   (`docs/LIMITS.md`). They read the tables, not the declarations.
//! - `features:list`, `features:on`, `features:off` and `features:reset` look at and change the
//!   app's features (`docs/FEATURES.md`).
//! - `mail:list`, `mail:show` and `mail:retry` look at the mail ledger and send a mail again;
//!   `mail:send-test` sends a fixed message straight through a transport (`docs/MAIL.md`).
//! - `storage:check [<disk>]` writes, reads and deletes a probe on each disk, and checks the
//!   bucket and its CORS on S3 (`docs/STORAGE.md`).
//! - `authz:roles`, `authz:grant` and `authz:revoke` look at and change the roles on a resource
//!   (`docs/AUTH.md`). They need the built app, so [`crate::process::run`] answers them.
//! - `api-tokens:list` and `api-tokens:revoke` look at and revoke the API tokens
//!   (`docs/API_TOKENS.md`). They need the built app too.
//! - `<module>:<command>` runs a command a module declares in `Module::commands`, after every
//!   module's `check` (`docs/MODULES.md`).
//!
//! The names carry a colon on purpose: a `main.rs` from before them reads only the first word,
//! and would run `migrate` if `rwfw migrate rollback` sent `migrate rollback`.

use std::io::Write;

use crate::config::AppConfig;
use crate::migration::{self, MigrationReport, MigrationStatus, Rollback};
use crate::module::Module;

/// Run `command` and its arguments, printing to stdout.
pub async fn run<M, F>(
    args: &[String],
    config: &AppConfig,
    run_migrations: M,
    modules: F,
) -> anyhow::Result<()>
where
    M: AsyncFn(&AppConfig) -> anyhow::Result<MigrationReport>,
    F: Fn() -> Vec<Box<dyn Module>>,
{
    run_with(
        args,
        config,
        run_migrations,
        modules,
        &mut std::io::stdout(),
    )
    .await
}

/// [`run`], printing to `out`.
pub async fn run_with<M, F>(
    args: &[String],
    config: &AppConfig,
    run_migrations: M,
    modules: F,
    out: &mut impl Write,
) -> anyhow::Result<()>
where
    M: AsyncFn(&AppConfig) -> anyhow::Result<MigrationReport>,
    F: Fn() -> Vec<Box<dyn Module>>,
{
    let (command, rest) = match args.split_first() {
        Some((command, rest)) => (command.as_str(), rest),
        None => anyhow::bail!("Missing RWFW app command"),
    };
    match command {
        "migrate" => {
            no_arguments(command, rest)?;
            migrate(config, run_migrations, out).await
        }
        "migrate:status" => {
            no_arguments(command, rest)?;
            let db = crate::db::connect(config).await?;
            let statuses = migration::status(&db, &modules()).await?;
            print_status(&statuses, out)?;
            let changed = statuses
                .iter()
                .filter(|status| status.state == migration::MigrationState::Changed)
                .count();
            if changed > 0 {
                anyhow::bail!(
                    "{changed} migration(s) changed after they ran; the next migrate stops on them"
                );
            }
            Ok(())
        }
        "migrate:rollback" => {
            let options = RollbackOptions::parse(rest)?;
            let db = crate::db::connect(config).await?;
            roll_back(config, &db, &modules(), options, out).await
        }
        command if crate::jobs::admin::COMMANDS.contains(&command) => {
            crate::jobs::admin::run(command, rest, config, out).await
        }
        command if crate::schedule::admin::COMMANDS.contains(&command) => {
            crate::schedule::admin::run(command, rest, config, out).await
        }
        command if crate::cache::admin::COMMANDS.contains(&command) => {
            crate::cache::admin::run(command, rest, config, out).await
        }
        command if crate::limits::admin::COMMANDS.contains(&command) => {
            crate::limits::admin::run(command, rest, config, out).await
        }
        command if crate::features::admin::COMMANDS.contains(&command) => {
            crate::features::admin::run(command, rest, config, out).await
        }
        command if crate::budget::admin::COMMANDS.contains(&command) => {
            crate::budget::admin::run(command, rest, config, out).await
        }
        command if crate::mail::admin::COMMANDS.contains(&command) => {
            crate::mail::admin::run(command, rest, config, out).await
        }
        command if crate::storage::admin::COMMANDS.contains(&command) => {
            crate::storage::admin::run(command, rest, config, out).await
        }
        // `process::run` takes them before this: they need the built app.
        command if crate::api_tokens::admin::COMMANDS.contains(&command) => anyhow::bail!(
            "{command} needs the app built, which declares the types of the tokens: start the \
             app's main.rs with rwfw_core::process::run (docs/API_TOKENS.md)"
        ),
        command if crate::authz::admin::COMMANDS.contains(&command) => anyhow::bail!(
            "`{command}` reads the resource types the app declares in build_app: start the \
             app's main.rs with rwfw_core::process::run (docs/AUTH.md)"
        ),
        other => match other.split_once(':') {
            Some((module, name)) => {
                run_module_command(module, name, rest, config, &modules(), out).await
            }
            None => anyhow::bail!("Unknown RWFW app command: {other}"),
        },
    }
}

/// `<module>:<name>`: the command of a module, with the config checked by every module.
async fn run_module_command(
    module_name: &str,
    name: &str,
    args: &[String],
    config: &AppConfig,
    modules: &[Box<dyn Module>],
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let Some(module) = modules.iter().find(|module| module.name() == module_name) else {
        anyhow::bail!("Unknown RWFW app command: {module_name}:{name}");
    };
    let commands = module.commands();
    let Some(command) = commands.iter().find(|command| command.name == name) else {
        let mut known: Vec<String> = commands
            .iter()
            .map(|command| format!("{module_name}:{}", command.name))
            .collect();
        known.sort();
        if known.is_empty() {
            anyhow::bail!("module `{module_name}` has no commands");
        }
        anyhow::bail!(
            "module `{module_name}` has no command `{name}`; its commands are {}",
            known.join(", ")
        );
    };
    for module in modules {
        module
            .check(config)
            .map_err(|error| anyhow::anyhow!("module `{}`: {error:#}", module.name()))?;
    }
    let services = crate::module::ModuleServices::of(modules, config)?;
    let db = crate::db::connect(config).await?;
    let registry = std::sync::Arc::new(crate::jobs::registry::Registry::load(config)?);
    let bus = crate::bus::Bus::start(config, &db).await?;
    let jobs = crate::jobs::Jobs::new(
        db.clone(),
        bus,
        crate::clock::Clock::current(),
        config.jobs()?,
        registry,
    );
    let mut context = crate::module::CommandContext {
        services,
        config: config.clone(),
        db: db.clone(),
        jobs: jobs.clone(),
        args: args.to_vec(),
        out: Vec::new(),
    };
    let result = (command.run)(&mut context).await;
    out.write_all(&context.out)?;
    jobs.bus().close();
    let _ = db.close().await;
    result
}

fn no_arguments(command: &str, rest: &[String]) -> anyhow::Result<()> {
    match rest.first() {
        Some(argument) => anyhow::bail!("`{command}` takes no argument, not `{argument}`"),
        None => Ok(()),
    }
}

async fn migrate<M>(
    config: &AppConfig,
    run_migrations: M,
    out: &mut impl Write,
) -> anyhow::Result<()>
where
    M: AsyncFn(&AppConfig) -> anyhow::Result<MigrationReport>,
{
    writeln!(out, "Running migrations...")?;
    let report = run_migrations(config).await?;
    // The runtime role reads and writes the tables the migrations just made.
    crate::scope::role::prepare(config).await?;
    for migration in &report.applied {
        writeln!(out, "Applied {migration}")?;
    }
    if report.applied.is_empty() {
        writeln!(out, "No pending migrations.")?;
    } else {
        writeln!(out, "Applied {} migration(s).", report.applied.len())?;
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct RollbackOptions {
    what: Rollback,
    force: bool,
}

impl RollbackOptions {
    fn parse(args: &[String]) -> anyhow::Result<Self> {
        let mut options = Self {
            what: Rollback::LastBatch,
            force: false,
        };
        let mut args = args.iter();
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--force" => options.force = true,
                "--step" => {
                    let count = args
                        .next()
                        .and_then(|value| value.parse::<usize>().ok())
                        .filter(|count| *count > 0)
                        .ok_or_else(|| {
                            anyhow::anyhow!("--step takes a number of migrations, 1 or more")
                        })?;
                    options.what = Rollback::Steps(count);
                }
                other => {
                    anyhow::bail!("`migrate:rollback` takes --step N and --force, not `{other}`")
                }
            }
        }
        Ok(options)
    }
}

async fn roll_back(
    config: &AppConfig,
    db: &sea_orm::DatabaseConnection,
    modules: &[Box<dyn Module>],
    options: RollbackOptions,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let plan = migration::plan_rollback(db, modules, options.what).await?;
    if plan.is_empty() {
        writeln!(out, "Nothing to roll back.")?;
        return Ok(());
    }
    if config.env() == "production" && !options.force {
        writeln!(out, "env is production. This would roll back:")?;
        for migration in plan.migrations() {
            writeln!(out, "  {migration}")?;
        }
        anyhow::bail!("Nothing was rolled back. Run it again with --force to do it.");
    }
    for migration in plan.changed() {
        writeln!(
            out,
            "{migration} changed after it ran; rolling it back with the down in the code now."
        )?;
    }
    let report = plan.run(db).await?;
    for migration in &report.rolled_back {
        writeln!(out, "Rolled back {migration}")?;
    }
    writeln!(
        out,
        "Rolled back {} migration(s).",
        report.rolled_back.len()
    )?;
    Ok(())
}

fn print_status(statuses: &[MigrationStatus], out: &mut impl Write) -> anyhow::Result<()> {
    let rows: Vec<[String; 6]> = statuses
        .iter()
        .map(|status| {
            [
                status.module.clone(),
                status.version.clone(),
                status.name.clone(),
                status.state.to_string(),
                status
                    .batch
                    .map_or_else(|| "-".to_string(), |batch| batch.to_string()),
                if status.has_down { "yes" } else { "no" }.to_string(),
            ]
        })
        .collect();
    let header = ["Module", "Version", "Name", "Status", "Batch", "Down"].map(String::from);
    let mut widths = header.clone().map(|cell| cell.len());
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }
    for row in std::iter::once(&header).chain(&rows) {
        let line = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ");
        writeln!(out, "{}", line.trim_end())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn rollback_takes_a_step_and_force() {
        assert_eq!(
            RollbackOptions::parse(&[]).unwrap(),
            RollbackOptions {
                what: Rollback::LastBatch,
                force: false
            }
        );
        assert_eq!(
            RollbackOptions::parse(&args(&["--step", "2", "--force"])).unwrap(),
            RollbackOptions {
                what: Rollback::Steps(2),
                force: true
            }
        );
        for bad in [
            &["--step"][..],
            &["--step", "0"],
            &["--step", "x"],
            &["--all"],
        ] {
            assert!(RollbackOptions::parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_status_is_a_table() {
        let status = |module: &str, state, batch, has_down| MigrationStatus {
            module: module.into(),
            version: "20261209153000".into(),
            name: "create_products".into(),
            state,
            batch,
            applied_at: None,
            has_down,
        };
        let mut out = Vec::new();
        print_status(
            &[
                status("blog", migration::MigrationState::Applied, Some(2), true),
                status("rwfw", migration::MigrationState::Pending, None, false),
            ],
            &mut out,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Module  Version         Name             Status   Batch  Down\n\
             blog    20261209153000  create_products  applied  2      yes\n\
             rwfw    20261209153000  create_products  pending  -      no\n"
        );
    }
}
