//! The SQL of R33: the roles of a user on a resource, the climb of a child to its root, the
//! condition of a list and the writes of the framework's table.
//!
//! Every name the app declares goes through [`Sql::ident`], and every value as a bind
//! parameter. The tables of the query are named `rwfw_m0`, `rwfw_m1` and so on, so they never
//! meet the alias of the caller.
//!
//! The roles of a resource are the union of three reads, in one statement:
//!
//! - the rows of the user, and of the groups they belong to, on the resource;
//! - the roles the type above gives (`Memberships::inherit`), read on the row above;
//! - for a child type, the same two on the root of its chain, which a nested subquery per level
//!   finds.
//!
//! Each row counts only when it is active (`.active`), not past its `.until` and of the type
//! (`.kind`). A row with the user or the group `NULL` never matches.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use sea_orm::{DatabaseBackend, Value};
use uuid::Uuid;

use super::check::Registry;
use super::memberships::{Source, TableMemberships};
use super::{AuthzId, IdKind, Registration};
use crate::sql::{Sql, sql};

/// The alias of a table of the query, `rwfw_m0` and on. More than a type's chain, its groups and
/// its inheritance can use.
const ALIASES: [&str; 32] = [
    "rwfw_m0", "rwfw_m1", "rwfw_m2", "rwfw_m3", "rwfw_m4", "rwfw_m5", "rwfw_m6", "rwfw_m7",
    "rwfw_m8", "rwfw_m9", "rwfw_m10", "rwfw_m11", "rwfw_m12", "rwfw_m13", "rwfw_m14", "rwfw_m15",
    "rwfw_m16", "rwfw_m17", "rwfw_m18", "rwfw_m19", "rwfw_m20", "rwfw_m21", "rwfw_m22", "rwfw_m23",
    "rwfw_m24", "rwfw_m25", "rwfw_m26", "rwfw_m27", "rwfw_m28", "rwfw_m29", "rwfw_m30", "rwfw_m31",
];

/// How high a chain of parents goes before it is taken for a cycle. The boot refuses a real
/// cycle; this keeps a query from looping when the boot did not run.
pub(crate) const MAX_DEPTH: usize = 12;

/// The table of the framework's memberships.
pub(crate) const FRAMEWORK_TABLE: &str = "rwfw_memberships";

/// The id of a root, as a bind parameter and as `rwfw_memberships.resource_id` keeps it.
#[derive(Clone, Debug)]
pub(crate) struct RootId {
    pub(crate) value: Value,
    pub(crate) canonical: String,
}

impl RootId {
    pub(crate) fn of<I: AuthzId>(id: &I) -> Self {
        RootId {
            value: id.value(),
            canonical: id.canonical(),
        }
    }
}

/// One step up a chain of parents.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Hop {
    pub(crate) from_table: &'static str,
    pub(crate) from_id_column: &'static str,
    /// The column of `from_table` with the parent's id.
    pub(crate) column: &'static str,
    pub(crate) to_kind: &'static str,
}

/// The chain from `registration` up to its root, one hop per level. `Err` for a parent that is
/// not registered or a chain that does not end.
pub(crate) fn hops(registry: &Registry, registration: &Registration) -> Result<Vec<Hop>, String> {
    let mut hops = Vec::new();
    let mut table = registration.table;
    let mut id_column = registration.id_column;
    let mut parent = registration.parent;
    while let Some(up) = parent {
        if hops.len() >= MAX_DEPTH {
            return Err(format!(
                "the chain of parents of `{}` goes past {MAX_DEPTH} levels: a cycle?",
                registration.kind
            ));
        }
        if !registry.types.contains_key(up.kind) {
            return Err(format!(
                "the parent `{}` of `{}` is not registered",
                up.kind, registration.kind
            ));
        }
        hops.push(Hop {
            from_table: table,
            from_id_column: id_column,
            column: up.column,
            to_kind: up.kind,
        });
        table = up.table;
        id_column = up.id_column;
        parent = (up.up)();
    }
    Ok(hops)
}

/// `rwfw_m0.column`, with the alias as written (`alias` is a plain name, validated) and the
/// column quoted.
fn aref(alias: &'static str, column: &'static str) -> Sql {
    let column = Sql::ident(column);
    sql!("{alias:raw}.{column}")
}

/// `CAST(column AS TEXT)`: a role or a state that is a native enum compares as text.
fn text(column: Sql) -> Sql {
    sql!("CAST({column} AS TEXT)")
}

fn and(conditions: Vec<Sql>) -> Sql {
    Sql::join(conditions, " AND ")
}

/// What makes a row of the app's table count: `.active`, `.until` and `.kind`.
fn counting(table: &TableMemberships, alias: &'static str) -> Vec<Sql> {
    let mut conditions = Vec::new();
    if let Some((column, values)) = table.active {
        let column = text(aref(alias, column));
        conditions.push(sql!("{column} IN ({values:list})"));
    }
    if let Some(column) = table.until {
        let column = aref(alias, column);
        let now = Sql::now();
        conditions.push(sql!("({column} IS NULL OR {column} > {now})"));
    }
    if let Some((column, value)) = table.kind {
        let column = text(aref(alias, column));
        conditions.push(sql!("{column} = {value}"));
    }
    conditions
}

/// The rows of a type's memberships that belong to a user: where they come from, the conditions
/// that make them count and the expressions of the resource and the role.
struct Rows {
    from: Sql,
    conditions: Vec<Sql>,
    /// The resource's id: the app's column as it is, or `resource_id`'s text.
    resource: Sql,
    /// The role, as text.
    role: Sql,
}

/// Builds the queries of one check, one filter or one write.
pub(crate) struct Builder<'a> {
    registry: &'a Registry,
    backend: DatabaseBackend,
    next: usize,
}

impl<'a> Builder<'a> {
    pub(crate) fn new(registry: &'a Registry, backend: DatabaseBackend) -> Self {
        Builder {
            registry,
            backend,
            next: 0,
        }
    }

    fn alias(&mut self) -> &'static str {
        let alias = ALIASES[self.next];
        self.next += 1;
        alias
    }

    fn get(&self, kind: &str) -> Result<&'a Registration, String> {
        self.registry
            .types
            .get(kind)
            .ok_or_else(|| format!("the type `{kind}` is not registered"))
    }

    /// The registration that keeps the memberships of `registration`: itself, or the root of
    /// its chain.
    pub(crate) fn root_of<'r>(
        &self,
        registration: &'r Registration,
    ) -> Result<&'r Registration, String>
    where
        'a: 'r,
    {
        match registration.parent {
            None => Ok(registration),
            Some(_) => self.get(registration.root_kind),
        }
    }

    /// The text of an id in `rwfw_memberships.resource_id`'s form, from the app's column.
    fn canonical(&self, kind: IdKind, column: Sql) -> Sql {
        match kind {
            IdKind::Text => column,
            IdKind::Int => text(column),
            IdKind::Uuid => match self.backend {
                DatabaseBackend::Sqlite => sql!("lower(hex({column}))"),
                _ => sql!("replace(CAST({column} AS TEXT), '-', '')"),
            },
        }
    }

    /// The rows of `registration`'s memberships that count for `user`.
    fn rows(
        &mut self,
        registration: &Registration,
        user: Uuid,
        tenant: &str,
    ) -> Result<Rows, String> {
        let alias = self.alias();
        match &registration.memberships.source {
            Source::Framework => {
                let from = sql!("{FRAMEWORK_TABLE:raw} AS {alias:raw}");
                let tenant = tenant.to_string();
                let kind = registration.kind;
                let tenant_column = aref(alias, "tenant_id");
                let kind_column = aref(alias, "resource_kind");
                let user_column = aref(alias, "user_id");
                Ok(Rows {
                    from,
                    conditions: vec![
                        sql!("{tenant_column} = {tenant}"),
                        sql!("{kind_column} = {kind}"),
                        sql!("{user_column} = {user}"),
                    ],
                    resource: aref(alias, "resource_id"),
                    role: aref(alias, "role"),
                })
            }
            Source::Table(table) => {
                let (resource, user_column, role) = match (table.resource, table.user, table.role) {
                    (Some(resource), Some(user), Some(role)) => (resource, user, role),
                    _ => {
                        return Err(format!(
                            "the table `{}` of `{}` needs .resource(..), .user(..) and .role(..)",
                            table.table, registration.kind
                        ));
                    }
                };
                let from = {
                    let name = Sql::ident(table.table);
                    sql!("{name} AS {alias:raw}")
                };
                let user_column = aref(alias, user_column);
                let person = match &table.groups {
                    None => sql!("{user_column} = {user}"),
                    Some((group_column, members)) => {
                        let group_alias = self.alias();
                        let group_column = aref(alias, group_column);
                        let members_table = Sql::ident(members.table);
                        let member_group = aref(group_alias, members.group);
                        let member_user = aref(group_alias, members.user);
                        sql!(
                            "({user_column} = {user} OR {group_column} IN (SELECT {member_group} \
                             FROM {members_table} AS {group_alias:raw} WHERE {member_user} = {user}))"
                        )
                    }
                };
                let mut conditions = vec![person];
                conditions.extend(counting(table, alias));
                Ok(Rows {
                    from,
                    conditions,
                    resource: aref(alias, resource),
                    role: text(aref(alias, role)),
                })
            }
            Source::Root => Err(format!(
                "`{}` keeps its memberships on its root, not in a table of its own",
                registration.kind
            )),
        }
    }

    /// Every membership of the app's table that counts on the resource `id`, for the command
    /// that lists them: one row `(rwfw_user, rwfw_group, rwfw_role)` each. `rwfw_group` is the
    /// group's id as text, `NULL` for a person's row or a table without groups.
    pub(crate) fn listed(&mut self, table: &TableMemberships, id: Value) -> Result<Sql, String> {
        let (Some(resource), Some(user), Some(role)) = (table.resource, table.user, table.role)
        else {
            return Err(format!(
                "the table `{}` needs .resource(..), .user(..) and .role(..)",
                table.table
            ));
        };
        let alias = self.alias();
        let group = match &table.groups {
            None => sql!("CAST(NULL AS TEXT)"),
            Some((column, members)) => {
                // The form of the group's id: the boot read it from the members' table.
                let kind = self
                    .registry
                    .group_tables
                    .iter()
                    .find(|known| known.table == members.table && known.group == members.group)
                    .map_or(IdKind::Int, |known| known.kind);
                let column = aref(alias, column);
                match (kind, self.backend) {
                    // The boot takes SQLite's untyped or text column as text, and it may hold
                    // the 16 bytes of a uuid or a number, which do not read as text.
                    (IdKind::Text, DatabaseBackend::Sqlite) => sql!(
                        "CASE typeof({column}) WHEN 'blob' THEN lower(hex({column})) \
                         ELSE CAST({column} AS TEXT) END"
                    ),
                    (IdKind::Text, _) => text(column),
                    (kind, _) => self.canonical(kind, column),
                }
            }
        };
        let mut conditions = vec![{
            let resource = aref(alias, resource);
            sql!("{resource} = {id}")
        }];
        conditions.extend(counting(table, alias));
        let (user, role) = (aref(alias, user), text(aref(alias, role)));
        let (name, conditions) = (Sql::ident(table.table), and(conditions));
        Ok(sql!(
            "SELECT {user} AS rwfw_user, {group} AS rwfw_group, {role} AS rwfw_role \
             FROM {name} AS {alias:raw} WHERE {conditions}"
        ))
    }

    /// The climb from a row of `registration` to the id of its root: nested subqueries, one per
    /// level, in `SELECT .. AS rwfw_root`. The id is `NULL` when the row, or one between it and
    /// the root, is missing. The root's own row is not read.
    pub(crate) fn root_id(
        &mut self,
        registration: &Registration,
        id: Value,
    ) -> Result<Sql, String> {
        let hops = hops(self.registry, registration)?;
        if hops.is_empty() {
            return Err(format!("`{}` is a root", registration.kind));
        }
        let mut expression = sql!("{id}");
        for hop in hops {
            let alias = self.alias();
            let column = aref(alias, hop.column);
            let id_column = aref(alias, hop.from_id_column);
            let table = Sql::ident(hop.from_table);
            expression = sql!(
                "(SELECT {column} FROM {table} AS {alias:raw} WHERE {id_column} = {expression})"
            );
        }
        Ok(sql!("SELECT {expression} AS rwfw_root"))
    }

    /// [`root_id`](Self::root_id) of many rows in one statement: one row `(rwfw_id, rwfw_root)`
    /// for each of `ids` that is in the type's table.
    pub(crate) fn climbs(
        &mut self,
        registration: &Registration,
        ids: Vec<Value>,
    ) -> Result<Sql, String> {
        let hops = hops(self.registry, registration)?;
        let Some((first, rest)) = hops.split_first() else {
            return Err(format!("`{}` is a root", registration.kind));
        };
        let row = self.alias();
        let own = aref(row, first.from_id_column);
        let mut expression = aref(row, first.column);
        for hop in rest {
            let alias = self.alias();
            let column = aref(alias, hop.column);
            let id_column = aref(alias, hop.from_id_column);
            let table = Sql::ident(hop.from_table);
            expression = sql!(
                "(SELECT {column} FROM {table} AS {alias:raw} WHERE {id_column} = {expression})"
            );
        }
        let table = Sql::ident(first.from_table);
        Ok(sql!(
            "SELECT {own} AS rwfw_id, {expression} AS rwfw_root FROM {table} AS {row:raw} \
             WHERE {own} IN ({ids:list})"
        ))
    }

    /// The roles `user` has on the root `root` at `id`, one row `(rwfw_src, rwfw_role)` each:
    /// `'d'` for a role of its own or its groups', `'u'` for a role of the type above (to map
    /// through `Inherit::pairs`).
    pub(crate) fn roles(
        &mut self,
        root: &Registration,
        id: &RootId,
        user: Uuid,
        tenant: &str,
    ) -> Result<Sql, String> {
        let rows = self.rows(root, user, tenant)?;
        let target = match root.memberships.source {
            Source::Framework => Value::from(id.canonical.clone()),
            _ => id.value.clone(),
        };
        let resource = rows.resource;
        let mut conditions = vec![sql!("{resource} = {target}")];
        conditions.extend(rows.conditions);
        let (from, role, conditions_sql) = (rows.from, rows.role, and(conditions));
        let direct =
            sql!("SELECT 'd' AS rwfw_src, {role} AS rwfw_role FROM {from} WHERE {conditions_sql}");
        let Source::Table(table) = &root.memberships.source else {
            return Ok(direct);
        };
        let Some(inherit) = &table.inherit else {
            return Ok(direct);
        };
        let up = self.get(inherit.kind)?;
        let up_rows = self.rows(up, user, tenant)?;
        let root_alias = self.alias();
        let root_table = Sql::ident(root.table);
        let above = aref(root_alias, inherit.column);
        let root_id = aref(root_alias, root.id_column);
        let own = id.value.clone();
        let above =
            sql!("(SELECT {above} FROM {root_table} AS {root_alias:raw} WHERE {root_id} = {own})");
        let above = match up.memberships.source {
            Source::Framework => self.canonical(up.id_kind, above),
            _ => above,
        };
        let up_resource = up_rows.resource;
        let mut conditions = vec![sql!("{up_resource} = {above}")];
        conditions.extend(up_rows.conditions);
        let (up_from, up_role, up_conditions) = (up_rows.from, up_rows.role, and(conditions));
        Ok(sql!(
            "{direct} UNION ALL SELECT 'u' AS rwfw_src, {up_role} AS rwfw_role \
             FROM {up_from} WHERE {up_conditions}"
        ))
    }

    /// [`roles`](Self::roles) of many roots in one statement: one row
    /// `(rwfw_rid, rwfw_src, rwfw_role)` each, `rwfw_rid` being the root's id as the memberships
    /// keep it (the app's column, or the framework's text).
    pub(crate) fn roles_many(
        &mut self,
        root: &Registration,
        ids: &[RootId],
        user: Uuid,
        tenant: &str,
    ) -> Result<Sql, String> {
        let rows = self.rows(root, user, tenant)?;
        let targets: Vec<Value> = ids
            .iter()
            .map(|id| match root.memberships.source {
                Source::Framework => Value::from(id.canonical.clone()),
                _ => id.value.clone(),
            })
            .collect();
        let resource = rows.resource;
        let (from, role) = (rows.from, rows.role);
        let conditions = and(rows.conditions);
        let direct = sql!(
            "SELECT {resource} AS rwfw_rid, 'd' AS rwfw_src, {role} AS rwfw_role FROM {from} \
             WHERE {resource} IN ({targets:list}) AND {conditions}"
        );
        let Source::Table(table) = &root.memberships.source else {
            return Ok(direct);
        };
        let Some(inherit) = &table.inherit else {
            return Ok(direct);
        };
        let up = self.get(inherit.kind)?;
        let up_rows = self.rows(up, user, tenant)?;
        let alias = self.alias();
        let root_table = Sql::ident(root.table);
        let root_id = aref(alias, root.id_column);
        let above = aref(alias, inherit.column);
        let above = match up.memberships.source {
            Source::Framework => self.canonical(up.id_kind, above),
            _ => above,
        };
        let own: Vec<Value> = ids.iter().map(|id| id.value.clone()).collect();
        let (up_resource, up_role, up_from) = (up_rows.resource, up_rows.role, up_rows.from);
        let up_conditions = and(up_rows.conditions);
        Ok(sql!(
            "{direct} UNION ALL SELECT {root_id} AS rwfw_rid, 'u' AS rwfw_src, {up_role} AS rwfw_role \
             FROM {root_table} AS {alias:raw}, {up_from} \
             WHERE {root_id} IN ({own:list}) AND {up_resource} = {above} AND {up_conditions}"
        ))
    }

    /// The ids of the roots where `user` has one of `names` (a role of its own, its groups' or
    /// inherited): what a list's condition looks for, in the form of the root's memberships.
    /// `None` when nothing can match.
    fn root_ids(
        &mut self,
        root: &Registration,
        user: Uuid,
        tenant: &str,
        names: &[&'static str],
    ) -> Result<Option<Sql>, String> {
        let rows = self.rows(root, user, tenant)?;
        let mut selects = Vec::new();
        if !names.is_empty() {
            let (resource, role, from) = (rows.resource, rows.role, rows.from);
            let conditions = and(rows.conditions);
            selects.push(sql!(
                "SELECT {resource} FROM {from} WHERE {conditions} AND {role} IN ({names:list})"
            ));
        }
        if let Source::Table(table) = &root.memberships.source
            && let Some(inherit) = &table.inherit
        {
            let above_names: Vec<&'static str> = inherit
                .pairs
                .iter()
                .filter(|(_, here)| names.contains(here))
                .map(|(above, _)| *above)
                .collect();
            if !above_names.is_empty() {
                let up = self.get(inherit.kind)?;
                let up_rows = self.rows(up, user, tenant)?;
                let (up_resource, up_role, up_from) =
                    (up_rows.resource, up_rows.role, up_rows.from);
                let up_conditions = and(up_rows.conditions);
                let alias = self.alias();
                let root_table = Sql::ident(root.table);
                let root_id = aref(alias, root.id_column);
                let above = aref(alias, inherit.column);
                let above = match up.memberships.source {
                    Source::Framework => self.canonical(up.id_kind, above),
                    _ => above,
                };
                selects.push(sql!(
                    "SELECT {root_id} FROM {root_table} AS {alias:raw} WHERE {above} IN \
                     (SELECT {up_resource} FROM {up_from} WHERE {up_conditions} \
                     AND {up_role} IN ({above_names:list}))"
                ));
            }
        }
        if selects.is_empty() {
            return Ok(None);
        }
        Ok(Some(Sql::join(selects, " UNION ")))
    }

    /// `alias.id IN (..)`: the rows of `registration`'s table `user` may reach with one of
    /// `names`, climbing the chain of parents to the root with one subquery per level. `alias`
    /// is the caller's, plain and validated. `None` when nothing can match.
    pub(crate) fn visible(
        &mut self,
        registration: &Registration,
        alias: &'static str,
        user: Uuid,
        tenant: &str,
        names: &[&'static str],
    ) -> Result<Option<Sql>, String> {
        let (hops, root) = self.climb(registration)?;
        let Some(ids) = self.root_ids(root, user, tenant, names)? else {
            return Ok(None);
        };
        // The id of the root as its memberships keep it: the app's column for a table, text for
        // the framework's.
        let as_text = matches!(root.memberships.source, Source::Framework).then_some(root.id_kind);
        Ok(Some(self.under(registration, alias, &hops, ids, as_text)))
    }

    /// `alias.id IN (..)`: the rows of `registration`'s table under the one root whose id is
    /// `canonical`, as [`visible`](Self::visible) climbs to it. For a guest's grant: no membership
    /// is read, and nothing comes from the type above.
    pub(crate) fn within(
        &mut self,
        registration: &Registration,
        alias: &'static str,
        canonical: &str,
    ) -> Result<Sql, String> {
        let (hops, root) = self.climb(registration)?;
        let id = canonical.to_string();
        Ok(self.under(registration, alias, &hops, sql!("{id}"), Some(root.id_kind)))
    }

    /// The hops from `registration` to its root, and the root.
    fn climb<'r>(
        &self,
        registration: &'r Registration,
    ) -> Result<(Vec<Hop>, &'r Registration), String>
    where
        'a: 'r,
    {
        let hops = hops(self.registry, registration)?;
        let root = self.root_of(registration)?;
        if hops.last().is_some_and(|hop| hop.to_kind != root.kind) {
            return Err(format!(
                "the chain of `{}` does not end at its root `{}`",
                registration.kind, root.kind
            ));
        }
        Ok((hops, root))
    }

    /// The rows of `registration`'s table whose root is in `ids`, with one subquery per level.
    /// `as_text` when `ids` are the root's ids in canonical text.
    fn under(
        &mut self,
        registration: &Registration,
        alias: &'static str,
        hops: &[Hop],
        mut ids: Sql,
        as_text: Option<IdKind>,
    ) -> Sql {
        let compare = |builder: &Self, column: Sql| match as_text {
            Some(kind) => builder.canonical(kind, column),
            None => column,
        };
        if hops.is_empty() {
            let column = compare(self, aref(alias, registration.id_column));
            return sql!("{column} IN ({ids})");
        }
        for (level, hop) in hops.iter().enumerate().rev() {
            let from_alias = if level == 0 { alias } else { self.alias() };
            let mut column = aref(from_alias, hop.column);
            if level + 1 == hops.len() {
                column = compare(self, column);
            }
            let condition = sql!("{column} IN ({ids})");
            if level == 0 {
                return condition;
            }
            let id_column = aref(from_alias, hop.from_id_column);
            let table = Sql::ident(hop.from_table);
            ids = sql!("SELECT {id_column} FROM {table} AS {from_alias:raw} WHERE {condition}");
        }
        unreachable!("the loop returns at level 0")
    }

    /// `INSERT .. ON CONFLICT DO NOTHING` of a membership of the framework's table.
    pub(crate) fn grant(
        tenant: &str,
        kind: &'static str,
        resource: &str,
        user: Uuid,
        role: &str,
    ) -> Sql {
        let (tenant, resource, role) = (tenant.to_string(), resource.to_string(), role.to_string());
        let now = Sql::now();
        sql!(
            "INSERT INTO rwfw_memberships (tenant_id, resource_kind, resource_id, user_id, role, \
             created_at) VALUES ({tenant}, {kind}, {resource}, {user}, {role}, {now}) \
             ON CONFLICT DO NOTHING"
        )
    }

    pub(crate) fn revoke(
        tenant: &str,
        kind: &'static str,
        resource: &str,
        user: Uuid,
        role: &str,
    ) -> Sql {
        let (tenant, resource, role) = (tenant.to_string(), resource.to_string(), role.to_string());
        sql!(
            "DELETE FROM rwfw_memberships WHERE tenant_id = {tenant} AND resource_kind = {kind} \
             AND resource_id = {resource} AND user_id = {user} AND role = {role}"
        )
    }

    /// The memberships of a resource of the framework's table, one row `(user_id, role)` each.
    pub(crate) fn framework_listed(tenant: &str, kind: &'static str, resource: &str) -> Sql {
        let (tenant, resource) = (tenant.to_string(), resource.to_string());
        sql!(
            "SELECT user_id, role FROM rwfw_memberships WHERE tenant_id = {tenant} \
             AND resource_kind = {kind} AND resource_id = {resource} ORDER BY role"
        )
    }

    /// The users with a row on a resource of the framework's table.
    pub(crate) fn members(tenant: &str, kind: &'static str, resource: &str) -> Sql {
        let (tenant, resource) = (tenant.to_string(), resource.to_string());
        sql!(
            "SELECT DISTINCT user_id FROM rwfw_memberships WHERE tenant_id = {tenant} \
             AND resource_kind = {kind} AND resource_id = {resource} LIMIT 501"
        )
    }

    pub(crate) fn forget(tenant: &str, kind: &'static str, resource: &str) -> Sql {
        let (tenant, resource) = (tenant.to_string(), resource.to_string());
        sql!(
            "DELETE FROM rwfw_memberships WHERE tenant_id = {tenant} AND resource_kind = {kind} \
             AND resource_id = {resource}"
        )
    }
}

/// The rows of `table` among `ids` that `condition` (a filter on the alias `rwfw_row`) lets
/// through: `can_many`'s batch.
pub(crate) fn candidates(
    table: &'static str,
    id_column: &'static str,
    ids: &[Value],
    condition: &Sql,
) -> Sql {
    let table = Sql::ident(table);
    let id_column = aref("rwfw_row", id_column);
    sql!(
        "SELECT {id_column} AS rwfw_id FROM {table} AS rwfw_row \
         WHERE {id_column} IN ({ids:list}) AND {condition}"
    )
}

/// The users of a group in a table of members, up to 501: past 500 the notice goes to everyone.
pub(crate) fn members_of(
    table: &'static str,
    group: &'static str,
    user: &'static str,
    id: Value,
) -> Sql {
    let table = Sql::ident(table);
    let (group, user) = (Sql::ident(group), Sql::ident(user));
    sql!("SELECT DISTINCT {user} AS rwfw_user FROM {table} WHERE {group} = {id} LIMIT 501")
}

/// Say once per process that the database has a role name the code does not know: it gives no
/// permission.
pub(crate) fn warn_unknown_role(kind: &str, name: &str) {
    static SEEN: OnceLock<Mutex<HashSet<(String, String)>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let first = seen
        .lock()
        .map(|mut seen| seen.insert((kind.to_string(), name.to_string())))
        .unwrap_or(false);
    if first {
        tracing::warn!(
            target: "rwfw::authz",
            kind,
            role = name,
            "a membership has a role the code does not know, which gives no permission"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authz::check::Registry;

    fn registry() -> Registry {
        Registry::new(Vec::new())
    }

    #[test]
    fn a_uuid_is_canonical_for_each_backend() {
        let registry = registry();
        let postgres = Builder::new(&registry, DatabaseBackend::Postgres);
        let sqlite = Builder::new(&registry, DatabaseBackend::Sqlite);
        let render = |sql: Sql, backend| sql.statement(backend).unwrap().sql;
        assert_eq!(
            render(
                postgres.canonical(IdKind::Uuid, aref("p", "id")),
                DatabaseBackend::Postgres
            ),
            "replace(CAST(p.\"id\" AS TEXT), '-', '')"
        );
        assert_eq!(
            render(
                sqlite.canonical(IdKind::Uuid, aref("p", "id")),
                DatabaseBackend::Sqlite
            ),
            "lower(hex(p.\"id\"))"
        );
        assert_eq!(
            render(
                postgres.canonical(IdKind::Int, aref("p", "id")),
                DatabaseBackend::Postgres
            ),
            "CAST(p.\"id\" AS TEXT)"
        );
        assert_eq!(
            render(
                postgres.canonical(IdKind::Text, aref("p", "id")),
                DatabaseBackend::Postgres
            ),
            "p.\"id\""
        );
    }

    #[test]
    fn the_aliases_are_numbered_from_zero() {
        let registry = registry();
        let mut builder = Builder::new(&registry, DatabaseBackend::Postgres);
        assert_eq!(builder.alias(), "rwfw_m0");
        assert_eq!(builder.alias(), "rwfw_m1");
    }
}
