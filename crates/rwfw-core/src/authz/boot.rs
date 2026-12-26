//! The boot's checks of the resource types (`RwfwApp::resource`): the declarations first, which
//! need no database, then the tables, the columns and their types, once the migrations ran.
//! Each refusal says the type and the column.

use std::collections::HashMap;

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection};

use super::check::{GroupTable, Registry};
use super::memberships::{Source, TableMemberships};
use super::query::FRAMEWORK_TABLE;
use super::{IdKind, Registration};
use crate::sql::{Sql, sql};

/// The checks of the boot: refuses the app with the first problem.
pub(crate) async fn check(db: &DatabaseConnection, registry: &mut Registry) -> anyhow::Result<()> {
    if registry.all.is_empty() {
        return Ok(());
    }
    check_declarations(registry).map_err(|problem| anyhow::anyhow!("authz: {problem}"))?;
    let groups = check_tables(db, registry)
        .await
        .map_err(|problem| anyhow::anyhow!("authz: {problem}"))?;
    registry.group_tables = groups;
    for warning in index_warnings_in(db, registry).await? {
        tracing::warn!(target: "rwfw::authz", "{warning}");
    }
    Ok(())
}

fn who(registration: &Registration) -> String {
    format!("{} (KIND `{}`)", registration.type_name, registration.kind)
}

fn column_name(name: &str) -> bool {
    Sql::is_ident(name) && !name.contains('.')
}

fn named(registration: &Registration, what: &str, name: &str, dotted: bool) -> Result<(), String> {
    let valid = if dotted {
        Sql::is_ident(name)
    } else {
        column_name(name)
    };
    if valid {
        Ok(())
    } else {
        Err(format!(
            "{}: {what} `{name}` is not a name: use [A-Za-z_][A-Za-z0-9_]*{}",
            who(registration),
            if dotted {
                ", with an optional `schema.`"
            } else {
                ""
            }
        ))
    }
}

/// What needs no database: repeated `KIND`s, the names, the chains of parents, the memberships
/// of each kind of type, the inheritance and the matrix.
pub(crate) fn check_declarations(registry: &Registry) -> Result<(), String> {
    let mut kinds: HashMap<&str, &Registration> = HashMap::new();
    for registration in &registry.all {
        if let Some(first) = kinds.insert(registration.kind, registration) {
            return Err(format!(
                "{} and {} have the same KIND `{}`: it names the type in the framework's table, \
                 the CLI and the log, so it is unique in the app",
                who(first),
                registration.type_name,
                registration.kind
            ));
        }
    }
    for registration in &registry.all {
        let this = who(registration);
        named(registration, "TABLE", registration.table, true)?;
        named(registration, "ID_COLUMN", registration.id_column, false)?;
        if let Some((role, action)) = registration.view_gaps.first() {
            return Err(format!(
                "{this}: the role `{role}` may `{action}` but not VIEW; whoever may do something \
                 sees the resource, so `allows(role, VIEW)` must hold wherever another action does"
            ));
        }
        if let Some(action) = registration.admin_gaps.first() {
            return Err(format!(
                "{this}: the global admin passes `{action}` but not VIEW; whoever may do \
                 something sees the resource, so `admin_passes(VIEW)` must hold wherever another \
                 action does"
            ));
        }
        if registration.token_gap {
            return Err(format!(
                "{this}: an API token passes `{}` but not VIEW; whoever may do something sees the \
                 resource, so `token_passes(VIEW)` must hold wherever another action does",
                registration.token_actions.join("`, `")
            ));
        }
        if registration.token_roles && registration.parent.is_some() {
            return Err(format!(
                "{this}: has a PARENT, and a token is of a root: declare `token_roles` on the type \
                 at the top of its chain"
            ));
        }
        // The chain of parents ends at the root.
        let mut seen = vec![registration.kind];
        let mut parent = registration.parent;
        let mut last = registration.kind;
        while let Some(up) = parent {
            named(registration, "the parent's table", up.table, true)?;
            named(registration, "the parent's id column", up.id_column, false)?;
            named(registration, "the column of the parent", up.column, false)?;
            if seen.contains(&up.kind) {
                return Err(format!(
                    "{this}: the chain of parents loops: {} -> {}",
                    seen.join(" -> "),
                    up.kind
                ));
            }
            if !registry.types.contains_key(up.kind) {
                return Err(format!(
                    "{this}: its parent `{}` is not registered: add `.resource::<..>(..)` for it",
                    up.kind
                ));
            }
            seen.push(up.kind);
            last = up.kind;
            parent = (up.up)();
        }
        if registration.parent.is_some() && last != registration.root_kind {
            return Err(format!(
                "{this}: the chain of parents ends at `{last}`, but its Root is `{}`",
                registration.root_kind
            ));
        }
        match (&registration.memberships.source, registration.parent) {
            (Source::Root, None) => {
                return Err(format!(
                    "{this}: has no PARENT, so it keeps the memberships: declare a table or \
                     Memberships::framework(), not Memberships::root()"
                ));
            }
            (Source::Table(_) | Source::Framework, Some(_)) => {
                return Err(format!(
                    "{this}: has a PARENT, so its memberships are its root's: declare \
                     Memberships::root()"
                ));
            }
            (Source::Root, Some(_)) => {
                let root = registry.types.get(registration.root_kind);
                if root.is_some_and(|root| matches!(root.memberships.source, Source::Root)) {
                    return Err(format!(
                        "{this}: its Root `{}` declares Memberships::root() too",
                        registration.root_kind
                    ));
                }
                if root.is_some_and(|root| root.role_type != registration.role_type) {
                    return Err(format!(
                        "{this}: its Role is not its Root's `{}`",
                        registration.root_kind
                    ));
                }
            }
            (Source::Table(table), None) => table_declaration(registry, registration, table)?,
            (Source::Framework, None) => {}
        }
    }
    Ok(())
}

fn table_declaration(
    registry: &Registry,
    registration: &Registration,
    table: &TableMemberships,
) -> Result<(), String> {
    let this = who(registration);
    named(registration, "the memberships' table", table.table, true)?;
    for (what, column) in [
        (".resource(..)", table.resource),
        (".user(..)", table.user),
        (".role(..)", table.role),
    ] {
        match column {
            Some(column) => named(registration, what, column, false)?,
            None => {
                return Err(format!(
                    "{this}: the memberships of `{}` need {what}",
                    table.table
                ));
            }
        }
    }
    if let Some((column, members)) = &table.groups {
        named(registration, ".groups(..)'s column", column, false)?;
        named(registration, "the groups' table", members.table, true)?;
        named(registration, "the groups' column", members.group, false)?;
        named(registration, "the groups' user column", members.user, false)?;
    }
    if let Some((column, _)) = table.active {
        named(registration, ".active(..)'s column", column, false)?;
    }
    if let Some(column) = table.until {
        named(registration, ".until(..)'s column", column, false)?;
    }
    if let Some((column, _)) = table.kind {
        named(registration, ".kind(..)'s column", column, false)?;
    }
    if let Some(inherit) = &table.inherit {
        named(registration, ".inherit(..)'s column", inherit.column, false)?;
        if inherit.role_type != registration.role_type {
            return Err(format!(
                "{this}: .inherit::<{}, _>(..) gives roles of type `{}`, but the Role of the type \
                 is `{}`",
                inherit.kind, inherit.role_type_name, registration.role_type_name
            ));
        }
        match registry.types.get(inherit.kind) {
            None => {
                return Err(format!(
                    "{this}: it inherits from `{}`, which is not registered",
                    inherit.kind
                ));
            }
            Some(up) if matches!(up.memberships.source, Source::Root) => {
                return Err(format!(
                    "{this}: it inherits from `{}`, which keeps no memberships of its own: \
                     inheritance goes one level, to a type with a table or the framework's",
                    inherit.kind
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// What a column holds, for the compatibility with an id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Uuid,
    Int,
    Text,
    Time,
    /// A type the check does not know, or SQLite's untyped column.
    Other,
}

impl Family {
    fn of(backend: DatabaseBackend, data_type: &str) -> Family {
        match backend {
            DatabaseBackend::Postgres => match data_type {
                "uuid" => Family::Uuid,
                "smallint" | "integer" | "bigint" => Family::Int,
                "text" | "character varying" | "character" | "USER-DEFINED" => Family::Text,
                "timestamp with time zone" | "timestamp without time zone" | "date" => Family::Time,
                _ => Family::Other,
            },
            _ => {
                let declared = data_type.to_uppercase();
                if declared.contains("INT") {
                    Family::Int
                } else if declared.contains("CHAR")
                    || declared.contains("CLOB")
                    || declared.contains("TEXT")
                {
                    Family::Text
                } else if declared.contains("UUID") {
                    Family::Uuid
                } else if declared.contains("TIME") || declared.contains("DATE") {
                    Family::Time
                } else {
                    Family::Other
                }
            }
        }
    }

    fn of_id(kind: IdKind) -> Family {
        match kind {
            IdKind::Uuid => Family::Uuid,
            IdKind::Int => Family::Int,
            IdKind::Text => Family::Text,
        }
    }

    /// Whether a column of this family holds what `expected` is. SQLite keeps what it is given,
    /// so its untyped, text and uuid columns all hold a Uuid, which a sample then checks.
    fn holds(self, backend: DatabaseBackend, expected: Family) -> bool {
        if self == expected || expected == Family::Other {
            return true;
        }
        match backend {
            DatabaseBackend::Postgres => false,
            _ => match expected {
                Family::Uuid => matches!(self, Family::Text | Family::Other),
                Family::Text | Family::Time => matches!(self, Family::Other | Family::Text),
                Family::Int | Family::Other => false,
            },
        }
    }
}

type Columns = HashMap<String, Family>;

/// The tables of the check, read once each.
struct Tables<'a> {
    db: &'a DatabaseConnection,
    backend: DatabaseBackend,
    columns: HashMap<&'static str, Option<Columns>>,
}

impl<'a> Tables<'a> {
    async fn columns(&mut self, table: &'static str) -> Result<Option<&Columns>, String> {
        if !self.columns.contains_key(table) {
            let found = read_columns(self.db, self.backend, table)
                .await
                .map_err(|error| format!("could not read the columns of `{table}`: {error}"))?;
            self.columns.insert(table, found);
        }
        Ok(self.columns.get(table).and_then(Option::as_ref))
    }

    /// Check that `table.column` exists and holds what `expected` is.
    async fn column(
        &mut self,
        registration: &Registration,
        table: &'static str,
        column: &'static str,
        expected: Family,
        what: &str,
    ) -> Result<Family, String> {
        let backend = self.backend;
        let this = who(registration);
        let Some(columns) = self.columns(table).await? else {
            return Err(format!(
                "{this}: the table `{table}` does not exist: run migrate"
            ));
        };
        let Some(found) = columns.get(column).copied() else {
            return Err(format!(
                "{this}: the table `{table}` has no column `{column}` ({what})"
            ));
        };
        if !found.holds(backend, expected) {
            return Err(format!(
                "{this}: `{table}.{column}` ({what}) is {found:?}, but it holds {expected:?}"
            ));
        }
        // SQLite keeps a Uuid as the 16 bytes the driver writes; text would never match.
        if backend == DatabaseBackend::Sqlite && expected == Family::Uuid {
            let (table_sql, column_sql) = (Sql::ident(table), Sql::ident(column));
            let sample = sql!(
                "SELECT typeof({column_sql}) AS kind FROM {table_sql} \
                 WHERE {column_sql} IS NOT NULL LIMIT 1"
            )
            .optional(self.db)
            .await
            .map_err(|error| format!("could not read a sample of `{table}.{column}`: {error}"))?;
            if let Some(row) = sample {
                let kind: String = row.try_get("", "kind").unwrap_or_default();
                if kind != "blob" {
                    return Err(format!(
                        "{this}: `{table}.{column}` ({what}) keeps its uuids as {kind}, but the \
                         driver binds a Uuid as a 16-byte blob on SQLite, so nothing would match: \
                         write them with a bound Uuid"
                    ));
                }
            }
        }
        Ok(found)
    }
}

async fn read_columns(
    db: &DatabaseConnection,
    backend: DatabaseBackend,
    table: &str,
) -> Result<Option<Columns>, sea_orm::DbErr> {
    let (schema, name) = match table.split_once('.') {
        Some((schema, name)) => (Some(schema.to_string()), name.to_string()),
        None => (None, table.to_string()),
    };
    let rows = match backend {
        DatabaseBackend::Postgres => match &schema {
            Some(schema) => sql!(
                "SELECT CAST(column_name AS TEXT) AS name, CAST(data_type AS TEXT) AS kind \
                 FROM information_schema.columns WHERE table_name = {name} AND table_schema = {schema}"
            ),
            None => sql!(
                "SELECT CAST(column_name AS TEXT) AS name, CAST(data_type AS TEXT) AS kind \
                 FROM information_schema.columns WHERE table_name = {name} \
                 AND table_schema = ANY (current_schemas(false))"
            ),
        },
        _ => match &schema {
            Some(schema) => {
                sql!("SELECT name, type AS kind FROM pragma_table_info({name}, {schema})")
            }
            None => sql!("SELECT name, type AS kind FROM pragma_table_info({name})"),
        },
    }
    .all(db)
    .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut columns = HashMap::new();
    for row in rows {
        let name: String = row.try_get("", "name")?;
        let kind: Option<String> = row.try_get("", "kind")?;
        columns.insert(name, Family::of(backend, kind.as_deref().unwrap_or("")));
    }
    Ok(Some(columns))
}

/// The tables and the columns of every type, with their types. Gives the tables of the groups'
/// members, for `Authz::changed`.
async fn check_tables(
    db: &DatabaseConnection,
    registry: &Registry,
) -> Result<Vec<GroupTable>, String> {
    let backend = db.get_database_backend();
    let mut tables = Tables {
        db,
        backend,
        columns: HashMap::new(),
    };
    let mut groups: Vec<GroupTable> = Vec::new();
    for registration in &registry.all {
        let id = Family::of_id(registration.id_kind);
        tables
            .column(
                registration,
                registration.table,
                registration.id_column,
                id,
                "the id",
            )
            .await?;
        if let Some(parent) = registration.parent {
            let mut hop_table = registration.table;
            let mut up = Some(parent);
            while let Some(parent) = up {
                let to = registry.types.get(parent.kind).map(|to| to.id_kind);
                let expected = Family::of_id(to.unwrap_or(IdKind::Text));
                tables
                    .column(
                        registration,
                        hop_table,
                        parent.column,
                        expected,
                        "the parent's id",
                    )
                    .await?;
                hop_table = parent.table;
                up = (parent.up)();
            }
        }
        match &registration.memberships.source {
            Source::Root => {}
            Source::Framework => {
                if tables.columns(FRAMEWORK_TABLE).await?.is_none() {
                    return Err(format!(
                        "{}: the table `{FRAMEWORK_TABLE}` does not exist: run migrate",
                        who(registration)
                    ));
                }
            }
            Source::Table(table) => {
                let (Some(resource), Some(user), Some(role)) =
                    (table.resource, table.user, table.role)
                else {
                    continue;
                };
                let name = table.table;
                tables
                    .column(registration, name, resource, id, ".resource(..)")
                    .await?;
                tables
                    .column(registration, name, user, Family::Uuid, ".user(..)")
                    .await?;
                tables
                    .column(registration, name, role, Family::Text, ".role(..)")
                    .await?;
                if let Some((column, members)) = &table.groups {
                    let group = tables
                        .column(registration, name, column, Family::Other, ".groups(..)")
                        .await?;
                    tables
                        .column(
                            registration,
                            members.table,
                            members.group,
                            group,
                            "the groups' column",
                        )
                        .await?;
                    tables
                        .column(
                            registration,
                            members.table,
                            members.user,
                            Family::Uuid,
                            "the groups' user",
                        )
                        .await?;
                    let kind = match group {
                        Family::Uuid => IdKind::Uuid,
                        Family::Int => IdKind::Int,
                        _ => IdKind::Text,
                    };
                    let entry = GroupTable {
                        table: members.table,
                        group: members.group,
                        user: members.user,
                        kind,
                    };
                    if !groups.contains(&entry) {
                        groups.push(entry);
                    }
                }
                if let Some((column, _)) = table.active {
                    tables
                        .column(registration, name, column, Family::Text, ".active(..)")
                        .await?;
                }
                if let Some(column) = table.until {
                    tables
                        .column(registration, name, column, Family::Time, ".until(..)")
                        .await?;
                }
                if let Some((column, _)) = table.kind {
                    tables
                        .column(registration, name, column, Family::Text, ".kind(..)")
                        .await?;
                }
                if let Some(inherit) = &table.inherit {
                    let up = registry.types.get(inherit.kind).map(|up| up.id_kind);
                    let expected = Family::of_id(up.unwrap_or(IdKind::Text));
                    tables
                        .column(
                            registration,
                            registration.table,
                            inherit.column,
                            expected,
                            ".inherit(..)",
                        )
                        .await?;
                }
            }
        }
    }
    Ok(groups)
}

/// On Postgres, a warning for each column the queries start from (the user, the resource and the
/// groups' user) that no index starts with: without one, every check and every list reads the
/// whole table. Nothing on SQLite.
pub(crate) async fn index_warnings_in(
    db: &DatabaseConnection,
    registry: &Registry,
) -> Result<Vec<String>, sea_orm::DbErr> {
    let mut warnings = Vec::new();
    if db.get_database_backend() != DatabaseBackend::Postgres {
        return Ok(warnings);
    }
    let mut wanted: Vec<(String, &'static str, &'static str, &'static str)> = Vec::new();
    for registration in &registry.all {
        let Source::Table(table) = &registration.memberships.source else {
            continue;
        };
        let (Some(resource), Some(user)) = (table.resource, table.user) else {
            continue;
        };
        wanted.push((who(registration), table.table, user, "the user's"));
        wanted.push((who(registration), table.table, resource, "the resource's"));
        if let Some((_, members)) = &table.groups {
            wanted.push((
                who(registration),
                members.table,
                members.user,
                "the groups' user",
            ));
        }
    }
    let mut seen = Vec::new();
    for (owner, table, column, what) in wanted {
        if seen.contains(&(table, column)) {
            continue;
        }
        seen.push((table, column));
        let found = sql!(
            "SELECT 1 FROM pg_index i JOIN pg_attribute a \
             ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0] \
             WHERE i.indrelid = to_regclass({table}) AND a.attname = {column} \
             AND i.indpred IS NULL LIMIT 1"
        )
        .optional(db)
        .await?
        .is_some();
        if !found {
            warnings.push(format!(
                "{owner}: no index starts with `{table}.{column}`, {what} column, so the checks and \
                 the lists read the whole table: CREATE INDEX ON {table} ({column})"
            ));
        }
    }
    Ok(warnings)
}

/// The warnings of the boot's index check, for a test that reads them (the boot logs them).
#[doc(hidden)]
pub async fn index_warnings(state: &crate::app::AppState) -> Result<Vec<String>, sea_orm::DbErr> {
    index_warnings_in(&state.db, &state.authz).await
}
