//! The `api-tokens:*` commands, for support: `<app> __rwfw api-tokens:list` and
//! `api-tokens:revoke` (`rwfw api-tokens ..` hands them over). The types of the tokens are
//! declared by the app's `build_app`, so [`process::run`](crate::process::run) builds the app and
//! gives its state.
//!
//! They connect as the login, and nobody is told of what they do.

use std::io::Write;

use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use uuid::Uuid;

use super::info::{self, Person, StopReason, TokenInfo, TokenState};
use super::store;
use crate::app::AppState;
use crate::jobs::admin::print_table;
use crate::services::Args;
use crate::sql::{Sql, get_time, sql};

/// The commands, for `process.rs`.
pub(crate) const COMMANDS: [&str; 2] = ["api-tokens:list", "api-tokens:revoke"];

/// How many tokens a list shows: more than that is read with a filter.
const LIMIT: usize = 200;

const LIST_USAGE: &str = "[--kind K] [--resource ID] [--tenant T] [--user EMAIL_OR_UUID] [--all]";
const REVOKE_USAGE: &str = "<id> [--reason TEXT] [--force]";

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    state: &AppState,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    // `Args` reads every option with a value: the one switch comes out before it.
    let (switch, options): (&str, &[&str]) = match command {
        "api-tokens:list" => ("--all", &["kind", "resource", "tenant", "user"]),
        _ => ("--force", &["reason"]),
    };
    let on = args.iter().any(|arg| arg == switch);
    let rest: Vec<String> = args.iter().filter(|arg| *arg != switch).cloned().collect();
    let args = Args::parse(command, &rest, options)?;
    let (count, usage) = match command {
        "api-tokens:list" => (0, LIST_USAGE),
        _ => (1, REVOKE_USAGE),
    };
    if args.positional.len() != count {
        anyhow::bail!("usage: {command} {usage}");
    }
    if !state.api_tokens.is_on() {
        anyhow::bail!("API tokens are off in this app: set api_tokens.enabled");
    }
    let db = crate::db::connect(&state.config).await?;
    let result = match command {
        "api-tokens:list" => list(state, &db, &args, on, out).await,
        _ => revoke(state, &db, &args, on, out).await,
    };
    let _ = db.close().await;
    result
}

/// The condition on `t` of the filters.
async fn filter(db: &DatabaseConnection, args: &Args, all: bool) -> anyhow::Result<Sql> {
    let mut which = sql!("1 = 1");
    if !all {
        which.push(sql!(" AND t.revoked_at IS NULL"));
    }
    if let Some(kind) = args.option("kind") {
        which.push(sql!(" AND t.resource_kind = {kind}"));
    }
    if let Some(typed) = args.option("resource") {
        // The table keeps a `Uuid` without hyphens, and a text id as it is: match either.
        let canonical =
            Uuid::parse_str(typed).map_or_else(|_| typed.to_string(), |id| id.simple().to_string());
        which.push(sql!(
            " AND (t.resource_id = {typed} OR t.resource_id = {canonical})"
        ));
    }
    if let Some(tenant) = args.option("tenant") {
        which.push(sql!(" AND t.tenant_id = {tenant}"));
    }
    if let Some(typed) = args.option("user") {
        // An id is taken as it is, so the tokens of a deleted account are still found.
        let user = match Uuid::parse_str(typed) {
            Ok(user) => user,
            Err(_) => crate::auth::find_user_id_by_email_key(db, typed)
                .await?
                .ok_or_else(|| anyhow::anyhow!("no user has the email {typed}"))?,
        };
        which.push(sql!(" AND t.user_id = {user}"));
    }
    Ok(which)
}

async fn list(
    state: &AppState,
    db: &DatabaseConnection,
    args: &Args,
    all: bool,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let which = filter(db, args, all).await?;
    // One more than the limit says whether there are others.
    let mut tokens = info::list(state, db, which, Some(LIMIT as i64 + 1)).await?;
    if tokens.is_empty() {
        writeln!(out, "No token to list.")?;
        return Ok(());
    }
    let more = tokens.len() > LIMIT;
    tokens.truncate(LIMIT);
    let mut rows = vec![
        [
            "Id",
            "State",
            "Name",
            "Resource",
            "Tenant",
            "Role",
            "Personal of",
            "Created by",
            "Hint",
            "Expires (UTC)",
            "Last used (UTC)",
        ]
        .map(String::from),
    ];
    rows.extend(tokens.iter().map(row_of));
    print_table(&rows, out)?;
    if more {
        writeln!(
            out,
            "There are more: only the first {LIMIT} are shown. Narrow it with --kind, \
             --resource, --tenant or --user."
        )?;
    }
    Ok(())
}

fn row_of(token: &TokenInfo) -> [String; 11] {
    [
        token.id.to_string(),
        state_of(token),
        one_line(&token.name),
        format!("{}/{}", token.kind, one_line(&token.resource_id)),
        token.tenant.as_deref().map_or_else(dash, one_line),
        token.role.clone(),
        token
            .owner
            .as_ref()
            .map_or_else(|| "resource".to_string(), who),
        token.created_by.as_ref().map_or_else(dash, who),
        token.hint.clone(),
        time(token.expires_at),
        token.last_used_at.map_or_else(dash, time),
    ]
}

fn state_of(token: &TokenInfo) -> String {
    match token.state {
        TokenState::Live => "live",
        TokenState::Expiring => "expiring",
        TokenState::Review => "review",
        TokenState::Stopped => match token.why {
            Some(StopReason::Role) => "stopped (role)",
            Some(StopReason::Credentials) => "stopped (credentials)",
            Some(StopReason::Account) => "stopped (account)",
            Some(StopReason::Undeclared) => "stopped (undeclared)",
            None => "stopped",
        },
        TokenState::Expired => "expired",
        TokenState::Revoked => "revoked",
    }
    .to_string()
}

/// The email, or the id once the account is gone.
fn who(person: &Person) -> String {
    person
        .email
        .as_deref()
        .map_or_else(|| person.id.to_string(), one_line)
}

/// People typed these: a line break would forge a row of the table.
fn one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
}

fn dash() -> String {
    "-".to_string()
}

fn time(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M").to_string()
}

async fn revoke(
    state: &AppState,
    db: &DatabaseConnection,
    args: &Args,
    force: bool,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let typed = args.positional[0].as_str();
    let id = Uuid::parse_str(typed)
        .map_err(|_| anyhow::anyhow!("the id of a token is a UUID, not `{typed}`"))?;
    // The row itself and not `info::list`: revoking must not depend on the app's owner rule.
    let row = sql!(
        "SELECT t.name, t.resource_kind, t.resource_id, t.role, t.revoked_at \
           FROM rwfw_api_tokens t WHERE t.id = {id}"
    )
    .optional(db)
    .await?;
    let Some(row) = row else {
        anyhow::bail!("no token has the id {id}");
    };
    let name: String = row.try_get("", "name")?;
    let kind: String = row.try_get("", "resource_kind")?;
    let resource: String = row.try_get("", "resource_id")?;
    let role: String = row.try_get("", "role")?;
    let shown = format!(
        "{id} (`{}`, {role} on {kind}/{})",
        one_line(&name),
        one_line(&resource)
    );
    let already = format!("Token {shown} was already revoked. Nobody was told.");
    if get_time(&row, "revoked_at")?.is_some() {
        writeln!(out, "{already}")?;
        return Ok(());
    }
    if state.config.env() == "production" && !force {
        writeln!(out, "env is production. This would revoke token {shown}.")?;
        anyhow::bail!(
            "Nothing was revoked and nobody was told. Run it again with --force to do it."
        );
    }
    let reason = args.option("reason");
    // None: someone else revoked it since the read above.
    if store::revoke(db, sql!("t.id = {id}"), None, reason).await? == 0 {
        writeln!(out, "{already}")?;
    } else {
        writeln!(out, "Revoked token {shown}. Nobody was told.")?;
    }
    Ok(())
}
