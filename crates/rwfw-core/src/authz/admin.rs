//! The `authz:*` commands, as `<app> __rwfw authz:roles` and the others (`rwfw authz ..` hands
//! them over). The resource types are declared by the app's `build_app`, so
//! [`process::run`](crate::process::run) builds the app and gives its state.
//!
//! They connect as the login, and read the app's tables in a transaction without a tenant scope,
//! or with `--tenant`'s.

use std::io::Write;

use sea_orm::{ConnectionTrait, DatabaseConnection};
use uuid::Uuid;

use super::memberships::{Source, TableMemberships};
use super::query::{Builder, RootId};
use super::{AuthzId, IdKind, Registration};
use crate::app::AppState;
use crate::jobs::admin::print_table;
use crate::scope::Scope;
use crate::services::Args;
use crate::sql::{Sql, sql};

/// The commands, for `process.rs` and `command.rs`.
pub(crate) const COMMANDS: [&str; 3] = ["authz:roles", "authz:grant", "authz:revoke"];

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    state: &AppState,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let args = Args::parse(command, args, &["tenant"])?;
    let (count, usage) = match command {
        "authz:roles" => (2, "<kind> <id> [--tenant T]"),
        _ => (4, "<kind> <id> <email> <role> [--tenant T]"),
    };
    if args.positional.len() != count {
        anyhow::bail!("usage: {command} {usage}");
    }
    let registration = registration_of(state, &args.positional[0])?;
    let id = id_of(registration, &args.positional[1])?;
    let db = crate::db::connect(&state.config).await?;
    let result = match command {
        "authz:roles" => roles(state, &db, registration, &id, args.option("tenant"), out).await,
        _ => {
            write(
                state,
                &db,
                command == "authz:grant",
                registration,
                &id,
                &args,
                out,
            )
            .await
        }
    };
    let _ = db.close().await;
    result
}

fn registration_of<'a>(state: &'a AppState, kind: &str) -> anyhow::Result<&'a Registration> {
    if let Some(registration) = state.authz.types.get(kind) {
        return Ok(registration);
    }
    let mut known: Vec<&str> = state.authz.types.keys().copied().collect();
    known.sort_unstable();
    if known.is_empty() {
        anyhow::bail!("the app declares no resource type: see RwfwApp::resource (docs/AUTH.md)");
    }
    anyhow::bail!(
        "no resource type has the KIND `{kind}`; the app's are {}",
        known.join(", ")
    )
}

/// The id typed, as a bind parameter and in the text of `rwfw_memberships.resource_id`.
fn id_of(registration: &Registration, text: &str) -> anyhow::Result<RootId> {
    let kind = registration.kind;
    Ok(match registration.id_kind {
        IdKind::Uuid => RootId::of(
            &Uuid::parse_str(text)
                .map_err(|_| anyhow::anyhow!("the id of `{kind}` is a UUID, not `{text}`"))?,
        ),
        IdKind::Int => RootId::of(
            &text
                .parse::<i64>()
                .map_err(|_| anyhow::anyhow!("the id of `{kind}` is a number, not `{text}`"))?,
        ),
        IdKind::Text => RootId::of(&text.to_string()),
    })
}

/// An id read from `column`.
fn read_id(
    row: &sea_orm::QueryResult,
    column: &str,
    kind: IdKind,
) -> Result<Option<RootId>, sea_orm::DbErr> {
    Ok(match kind {
        IdKind::Uuid => Uuid::read_opt(row, column)?.map(|id| RootId::of(&id)),
        IdKind::Int => i64::read_opt(row, column)?.map(|id| RootId::of(&id)),
        IdKind::Text => String::read_opt(row, column)?.map(|id| RootId::of(&id)),
    })
}

/// A command of the app of `state`, with what it printed: for a test, which has no process to
/// run it in.
#[doc(hidden)]
pub async fn run_for_test(state: &AppState, line: &[&str]) -> anyhow::Result<String> {
    let (command, args) = line.split_first().expect("a command");
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let mut out = Vec::new();
    run(command, &args, state, &mut out).await?;
    Ok(String::from_utf8(out)?)
}

/// Whether the resource's row is there.
async fn exists(
    db: &impl ConnectionTrait,
    registration: &Registration,
    id: &RootId,
) -> Result<bool, sea_orm::DbErr> {
    let table = Sql::ident(registration.table);
    let column = Sql::ident(registration.id_column);
    let value = id.value.clone();
    Ok(
        sql!("SELECT 1 AS one FROM {table} WHERE {column} = {value}")
            .optional(db)
            .await?
            .is_some(),
    )
}

/// One line of the list: the role, who has it and where it comes from.
type Line = [String; 3];

async fn roles(
    state: &AppState,
    db: &DatabaseConnection,
    registration: &Registration,
    id: &RootId,
    tenant: Option<&str>,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let scope = match tenant {
        Some(tenant) => Scope::new().tenant(tenant),
        None => Scope::unscoped("rwfw authz roles"),
    };
    let tx = scope.begin(db).await?;
    let backend = tx.get_database_backend();
    let shown = id.canonical.clone();
    if !exists(&tx, registration, id).await? {
        anyhow::bail!("`{}` has no row with the id {shown}", registration.kind);
    }
    // A child's memberships are its root's.
    let mut root = registration;
    let mut root_id = id.clone();
    if registration.parent.is_some() {
        root = Builder::new(&state.authz, backend)
            .root_of(registration)
            .map_err(anyhow::Error::msg)?;
        let query = Builder::new(&state.authz, backend)
            .root_id(registration, id.value.clone())
            .map_err(anyhow::Error::msg)?;
        let found = match query.optional(&tx).await? {
            Some(row) => read_id(&row, "rwfw_root", root.id_kind)?,
            None => None,
        };
        let Some(found) = found else {
            anyhow::bail!(
                "`{}` {shown} has no {} above it: a row on the way is missing",
                registration.kind,
                root.kind
            );
        };
        root_id = found;
    }
    let tenant = tenant.unwrap_or_default();
    let here = format!("{} {}", root.kind, root_id.canonical);
    let mut lines = members(state, &tx, root, &root_id, tenant, &here).await?;
    if let Source::Table(table) = &root.memberships.source
        && let Some(inherit) = &table.inherit
    {
        let up = registration_of(state, inherit.kind)?;
        let column = Sql::ident(inherit.column);
        let root_table = Sql::ident(root.table);
        let id_column = Sql::ident(root.id_column);
        let value = root_id.value.clone();
        let row =
            sql!("SELECT {column} AS rwfw_above FROM {root_table} WHERE {id_column} = {value}")
                .optional(&tx)
                .await?;
        let above = match row {
            Some(row) => read_id(&row, "rwfw_above", up.id_kind)?,
            None => None,
        };
        if let Some(above) = above {
            let from = format!("{} {}", up.kind, above.canonical);
            for [role, who, _] in members(state, &tx, up, &above, tenant, &from).await? {
                if let Some((_, given)) = inherit.pairs.iter().find(|(from, _)| *from == role) {
                    lines.push([given.to_string(), who, format!("{from} ({role})")]);
                }
            }
        }
    }
    tx.rollback().await?;
    if lines.is_empty() {
        writeln!(out, "No one has a role on {} {shown}.", registration.kind)?;
        return Ok(());
    }
    lines.sort();
    lines.dedup();
    let mut rows = vec![["Role", "Who", "From"].map(String::from)];
    rows.extend(lines);
    print_table(&rows, out)
}

/// The memberships that count on the resource `id` of a type that keeps its own.
async fn members(
    state: &AppState,
    db: &impl ConnectionTrait,
    registration: &Registration,
    id: &RootId,
    tenant: &str,
    from: &str,
) -> anyhow::Result<Vec<Line>> {
    let mut lines = Vec::new();
    match &registration.memberships.source {
        Source::Framework => {
            let query = Builder::framework_listed(tenant, registration.kind, &id.canonical);
            for row in query.all(db).await? {
                let user: Uuid = row.try_get("", "user_id")?;
                let role: String = row.try_get("", "role")?;
                lines.push([role, user_of(db, user).await?, from.to_string()]);
            }
        }
        Source::Table(table) => {
            lines = listed(state, db, table, id, from).await?;
        }
        Source::Root => anyhow::bail!("`{}` keeps its memberships on its root", registration.kind),
    }
    Ok(lines)
}

async fn listed(
    state: &AppState,
    db: &impl ConnectionTrait,
    table: &TableMemberships,
    id: &RootId,
    from: &str,
) -> anyhow::Result<Vec<Line>> {
    let query = Builder::new(&state.authz, db.get_database_backend())
        .listed(table, id.value.clone())
        .map_err(anyhow::Error::msg)?;
    let mut lines = Vec::new();
    for row in query.all(db).await? {
        let Some(role) = row.try_get::<Option<String>>("", "rwfw_role")? else {
            continue; // a row without a role gives none
        };
        if let Some(user) = row.try_get::<Option<Uuid>>("", "rwfw_user")? {
            lines.push([role.clone(), user_of(db, user).await?, from.to_string()]);
        }
        if let Some(group) = row.try_get::<Option<String>>("", "rwfw_group")? {
            lines.push([role, format!("group {group}"), from.to_string()]);
        }
    }
    Ok(lines)
}

/// The user's email and id, or the id alone without `auth_users` or without the user.
async fn user_of(db: &impl ConnectionTrait, user: Uuid) -> anyhow::Result<String> {
    Ok(match crate::auth::user_address(db, user).await? {
        Some(address) => format!("{} ({user})", address.email),
        None => user.to_string(),
    })
}

/// `authz:grant` and `authz:revoke`, on the framework's table.
async fn write(
    state: &AppState,
    db: &DatabaseConnection,
    grant: bool,
    registration: &Registration,
    id: &RootId,
    args: &Args,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    let kind = registration.kind;
    let command = if grant { "grant" } else { "revoke" };
    match &registration.memberships.source {
        Source::Framework => {}
        Source::Table(table) => anyhow::bail!(
            "`{kind}` keeps its memberships in the app's table `{}`: `authz {command}` writes \
             only rwfw_memberships (Memberships::framework()); change that table in the app",
            table.table
        ),
        Source::Root => anyhow::bail!(
            "`{kind}` has the memberships of its root: run `authz {command} {} <id> ..`",
            registration.root_kind
        ),
    }
    let email = args.positional[2].as_str();
    let role = args.positional[3].as_str();
    let Some(role) = registration.roles.iter().find(|known| **known == role) else {
        anyhow::bail!(
            "`{kind}` has no role `{role}`; its roles are {}",
            registration.roles.join(", ")
        );
    };
    let Some(user) = crate::auth::find_user_id_by_email_key(db, email).await? else {
        anyhow::bail!("no user has the email {email}");
    };
    let tenant = args.option("tenant").unwrap_or_default();
    // The resource's tenant is in the app's code, which the command does not load: it says where
    // it wrote, because a role in another tenant counts for nothing.
    let shown = match args.option("tenant") {
        Some(tenant) => format!("{} (tenant {tenant})", id.canonical),
        None => format!("{} (no tenant)", id.canonical),
    };
    let changed = if grant {
        // A mistyped id would give a role on nothing. A revoke takes it even without the row.
        let scope = match args.option("tenant") {
            Some(tenant) => Scope::new().tenant(tenant),
            None => Scope::unscoped("rwfw authz grant"),
        };
        let tx = scope.begin(db).await?;
        let found = exists(&tx, registration, id).await?;
        tx.rollback().await?;
        if !found {
            anyhow::bail!("`{kind}` has no row with the id {shown}");
        }
        Builder::grant(tenant, kind, &id.canonical, user, role)
            .execute(db)
            .await?
    } else {
        Builder::revoke(tenant, kind, &id.canonical, user, role)
            .execute(db)
            .await?
    } > 0;
    // As `Authz::grant`: the open channels of the user check again.
    if changed {
        crate::streams::recheck_user(&state.bus, db, user).await?;
    }
    match (grant, changed) {
        (true, true) => writeln!(out, "Granted `{role}` on {kind} {shown} to {email}.")?,
        (true, false) => writeln!(out, "{email} already has `{role}` on {kind} {shown}.")?,
        (false, true) => writeln!(out, "Revoked `{role}` on {kind} {shown} from {email}.")?,
        (false, false) => writeln!(out, "{email} did not have `{role}` on {kind} {shown}.")?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::Memberships;
    use super::super::points::fixture::Doc;
    use super::*;

    #[test]
    fn the_id_typed_is_read_as_the_type_keeps_it() {
        let registration = Registration::of::<Doc>(Memberships::framework());
        assert_eq!(registration.roles, ["owner", "reader"]);
        assert_eq!(id_of(&registration, "42").unwrap().canonical, "42");
        let error = id_of(&registration, "x").unwrap_err().to_string();
        assert_eq!(error, "the id of `doc` is a number, not `x`");
    }
}
