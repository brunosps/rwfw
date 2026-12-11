//! `rwfw migrate`, `rwfw migrate status`, `rwfw migrate rollback` and `rwfw jobs ..`: they run
//! inside the app's binary (`cargo run -p <app> -- __rwfw <command>`), which hands them to
//! `rwfw_core::command`.

use std::io::IsTerminal;
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// What an app whose `main.rs` predates `rwfw migrate status` and `rollback` answers.
const OLD_MAIN: &str = "Unknown RWFW app command: migrate:";

pub async fn run(args: &[String]) -> anyhow::Result<()> {
    let app_package = crate::commands::app::package_name();
    let mut command = Command::new("cargo");
    command
        .args(["run", "-p", &app_package, "--", "__rwfw"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped());
    // The error output passes through here, to spot an old `main.rs`; keep cargo's colours.
    if std::io::stderr().is_terminal() {
        command.env("CARGO_TERM_COLOR", "always");
    }
    let mut child = command.spawn()?;

    let mut old_main = false;
    if let Some(stderr) = child.stderr.take() {
        let mut lines = BufReader::new(stderr).lines();
        let mut out = tokio::io::stderr();
        while let Some(line) = lines.next_line().await? {
            old_main |= line.contains(OLD_MAIN);
            out.write_all(line.as_bytes()).await?;
            out.write_all(b"\n").await?;
        }
    }
    let status = child.wait().await?;

    if old_main {
        anyhow::bail!(
            "This app's main.rs only knows `__rwfw migrate`. UPGRADING.md (0.1.0-alpha.15 → \
             0.1.0-alpha.16, \"rwfw migrate status and rollback\") shows the lines that add \
             `rwfw migrate status` and `rollback`."
        );
    }
    if !status.success() {
        anyhow::bail!("The app's `{}` failed with {status}", args.join(" "));
    }
    Ok(())
}
