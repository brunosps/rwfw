//! The `mail:*` commands, as `<app> __rwfw mail:list` (`rwfw mail ..` hands them over): the
//! ledger for support, the retry of a mail, and a test message straight through a transport
//! (`docs/specs/r22-email.md`, sections 12 and 14).

use std::collections::HashMap;
use std::io::Write;
use std::time::SystemTime;

use sea_orm::DatabaseConnection;

use super::ledger::{self, ListFilter, MailRecord, MailState};
use super::transport::{Open, Transports};
use super::{Address, Envelope, MailConfig, MailId, TransportConfig, render};
use crate::config::AppConfig;
use crate::jobs::admin::{cut, parse_age, time};
use crate::services::{Args, command_error};

/// The commands, for `command.rs`.
pub(crate) const COMMANDS: [&str; 4] = ["mail:list", "mail:show", "mail:retry", "mail:send-test"];

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    if command == "mail:send-test" {
        return send_test(args, config, out).await;
    }
    let force = args.iter().any(|arg| arg == "--force");
    let args: Vec<String> = args
        .iter()
        .filter(|arg| *arg != "--force")
        .cloned()
        .collect();
    if force && command != "mail:retry" {
        anyhow::bail!("`{command}` does not take --force");
    }
    let allowed: &[&str] = match command {
        "mail:list" => &["state", "to", "mailable", "tenant", "since", "limit"],
        _ => &[],
    };
    let args = Args::parse(command, &args, allowed)?;
    let db = crate::db::connect(config).await?;
    let result = async {
        if !ledger::table_exists(&db).await.map_err(command_error)? {
            anyhow::bail!("the rwfw_mails table is missing: run the app's `migrate` command");
        }
        match command {
            "mail:list" => list(&db, &args, out).await,
            "mail:show" => show(&db, &args, out).await,
            "mail:retry" => retry(&db, &args, force, config, out).await,
            other => anyhow::bail!("unknown command `{other}`"),
        }
    }
    .await;
    let _ = db.close().await;
    result
}

async fn list(db: &DatabaseConnection, args: &Args, out: &mut impl Write) -> anyhow::Result<()> {
    args.at_most(
        "mail:list",
        0,
        "[--state S] [--to E] [--mailable N] [--tenant T] [--since 1h] [--limit N]",
    )?;
    if let Some(state) = args.option("state")
        && MailState::parse(state).is_none()
    {
        anyhow::bail!(
            "--state is one of queued, sending, sent, failed, uncertain, skipped, cancelled"
        );
    }
    let since = match args.option("since") {
        Some(text) => {
            let Some(seconds) = parse_age(text) else {
                anyhow::bail!("--since takes an age: 30m, 1h, 2d");
            };
            Some(crate::clock::now() - chrono::Duration::milliseconds((seconds * 1000.0) as i64))
        }
        None => None,
    };
    let limit = match args.option("limit") {
        Some(text) => text
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| anyhow::anyhow!("--limit takes a number from 1 to 1000"))?,
        None => 50,
    };
    let filter = ListFilter {
        state: args.option("state").map(str::to_string),
        to: args.option("to").map(str::to_string),
        mailable: args.option("mailable").map(str::to_string),
        tenant: args.option("tenant").map(str::to_string),
        since,
        limit,
    };
    let rows = ledger::list(db, &filter).await.map_err(command_error)?;
    if rows.is_empty() {
        writeln!(out, "No mails.")?;
        return Ok(());
    }
    writeln!(
        out,
        "{:36}  {:19}  {:9}  {:24}  {:28}  SUBJECT",
        "ID", "CREATED", "STATE", "MAILABLE", "TO"
    )?;
    for row in &rows {
        writeln!(
            out,
            "{:36}  {:19}  {:9}  {:24}  {:28}  {}",
            row.id.to_string(),
            time(row.created_at),
            row.state.as_str(),
            cut(&row.mailable, 24),
            cut(&first_recipient(row), 28),
            cut(&row.subject, 40)
        )?;
    }
    Ok(())
}

/// The first `to`, with how many more.
fn first_recipient(row: &MailRecord) -> String {
    let all: Vec<&str> = ["to", "cc", "bcc"]
        .iter()
        .filter_map(|kind| row.recipients.get(kind).and_then(|list| list.as_array()))
        .flatten()
        .filter_map(|address| address.get("email").and_then(|email| email.as_str()))
        .collect();
    match all.split_first() {
        None => "-".to_string(),
        Some((first, [])) => first.to_string(),
        Some((first, rest)) => format!("{first} +{}", rest.len()),
    }
}

fn mail_id(command: &str, args: &Args) -> anyhow::Result<MailId> {
    let [id] = args.positional.as_slice() else {
        anyhow::bail!("usage: {command} <id>");
    };
    id.parse::<MailId>()
        .map_err(|_| anyhow::anyhow!("`{id}` is not a mail id (a UUID, from mail:list)"))
}

async fn read(db: &DatabaseConnection, id: MailId) -> anyhow::Result<MailRecord> {
    ledger::read(db, id)
        .await
        .map_err(command_error)?
        .ok_or_else(|| anyhow::anyhow!("mail {id} does not exist"))
}

async fn show(db: &DatabaseConnection, args: &Args, out: &mut impl Write) -> anyhow::Result<()> {
    let row = read(db, mail_id("mail:show", args)?).await?;
    let optional = |value: Option<String>| value.unwrap_or_else(|| "-".to_string());
    let lines: Vec<(&str, String)> = vec![
        ("id", row.id.to_string()),
        ("mailable", row.mailable.clone()),
        ("state", row.state.as_str().to_string()),
        ("reason", optional(row.reason.clone())),
        (
            "tenant",
            if row.tenant_id.is_empty() {
                "-".into()
            } else {
                row.tenant_id.clone()
            },
        ),
        ("job", optional(row.job_id.map(|id| format!("#{id}")))),
        ("message_id", row.message_id.clone()),
        ("sender", row.sender.clone()),
        ("recipients", row.recipients.to_string()),
        (
            "sent_to",
            optional(row.sent_to.as_ref().map(ToString::to_string)),
        ),
        ("subject", row.subject.clone()),
        ("transport", optional(row.transport.clone())),
        ("uncertain_on", optional(row.uncertain_on.clone())),
        ("provider_id", optional(row.provider_id.clone())),
        ("attempts", row.attempts.to_string()),
        ("last_error", optional(row.last_error.clone())),
        ("created_at", time(row.created_at)),
        ("sent_at", optional(row.sent_at.map(time))),
        ("updated_at", time(row.updated_at)),
    ];
    for (name, value) in lines {
        writeln!(out, "{name:12}  {value}")?;
    }
    Ok(())
}

async fn retry(
    db: &DatabaseConnection,
    args: &Args,
    force: bool,
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let row = read(db, mail_id("mail:retry", args)?).await?;
    if !matches!(row.state, MailState::Failed | MailState::Uncertain) {
        anyhow::bail!(
            "mail {} is {}; only failed and uncertain mails are retried",
            row.id,
            row.state.as_str()
        );
    }
    let Some(job) = row.job_id else {
        anyhow::bail!("mail {} has no job to retry", row.id);
    };
    let has_failed = super::job::registered()
        .iter()
        .find(|registration| registration.name == row.mailable)
        .is_some_and(|registration| registration.has_failed);
    if has_failed && !force {
        anyhow::bail!(
            "mail `{}` has a `failed`, which already ran for this mail and does not run back: \
             the retry sends a mail about something the app may have undone. Run it again with \
             --force to send it anyway",
            row.mailable
        );
    }
    crate::jobs::admin::run("jobs:retry", &[job.to_string()], config, out).await
}

/// A fixed message straight through a transport, without the queue, the ledger or the budget:
/// host, port, TLS and credentials, checked before the first real mail.
async fn send_test(
    args: &[String],
    config: &AppConfig,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let args = Args::parse("mail:send-test", args, &["to", "transport"])?;
    args.at_most("mail:send-test", 0, "--to E [--transport T]")?;
    let Some(to) = args.option("to") else {
        anyhow::bail!("usage: mail:send-test --to E [--transport T]");
    };
    let to = Address::parse(to).map_err(|error| anyhow::anyhow!("--to: {error}"))?;
    let Some(mail) = config.mail()? else {
        anyhow::bail!("the app has no mail section: set mail.transports (docs/MAIL.md)");
    };
    let name = match args.option("transport") {
        Some(name) => name.to_string(),
        None => match mail.send_by.first() {
            Some(name) => name.clone(),
            None => anyhow::bail!("the app has no mail transport: set mail.transports"),
        },
    };
    let Some(transport) = mail.transports.get(&name) else {
        let known: Vec<&str> = mail.transports.keys().map(String::as_str).collect();
        anyhow::bail!(
            "mail transport `{name}` does not exist (the app has: {})",
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        );
    };
    match transport {
        TransportConfig::App => anyhow::bail!(
            "mail transport `{name}` has driver: app; it lives in the app's RwfwApp, which this \
             command does not build: send a mail from the app instead"
        ),
        TransportConfig::Memory => anyhow::bail!(
            "mail transport `{name}` has driver: memory; it would end with this command"
        ),
        _ => {}
    }
    let Some(from) = mail.from.clone() else {
        anyhow::bail!("mail.from is not set: the test message needs a sender");
    };
    let single = MailConfig {
        transports: [(name.clone(), transport.clone())].into_iter().collect(),
        send_by: vec![name.clone()],
        implicit: true,
        ..mail.clone()
    };
    let transports = Transports::build(&single, &HashMap::new(), config.is_development_declared())?;
    let Some(driver) = transports.get(&name) else {
        anyhow::bail!("mail transport `{name}` did not build");
    };
    let id = MailId::new();
    let title = config.app_title();
    let envelope = Envelope::to(to.clone()).subject(format!("{title}: a test message from rwfw"));
    let draft = render::Draft {
        name: "rwfw.send_test",
        id,
        message_id: render::message_id(id, &from),
        from,
        reply_to: None,
        routed: envelope.route(&MailConfig::default()),
        subject: envelope.subject_line().to_string(),
        headers: Vec::new(),
        locale: None,
        html: None,
        text: Some(format!(
            "This is a test message from {title}, sent by `rwfw mail send-test` through the \
             transport `{name}`.\n\nIf it arrived, the transport works.\n"
        )),
        attachments: Vec::new(),
        date: SystemTime::now(),
    };
    let message = tokio::task::spawn_blocking(move || render::finish(draft)).await??;
    writeln!(
        out,
        "Sending a test message to {} through `{name}`...",
        to.email()
    )?;
    match driver.deliver(&message, &Open).await {
        Ok(delivered) => {
            match delivered.provider_id {
                Some(id) => writeln!(out, "Sent: the transport took it (id {id}).")?,
                None => writeln!(out, "Sent: the transport took it.")?,
            }
            for (email, why) in &delivered.refused {
                writeln!(out, "  refused: {email}: {why}")?;
            }
            Ok(())
        }
        Err(refusal) => anyhow::bail!("not sent ({}): {}", refusal.class(), refusal.error()),
    }
}
