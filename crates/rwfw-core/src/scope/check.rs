//! At startup, on Postgres: refuse what would switch the policies off for the app. It looks only
//! when the database has a table with row-level security or a policy, so an app without them
//! starts as before, even as a superuser.

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection};

use crate::sql::sql;

/// The tables with row-level security or a policy, seen by the app's role.
struct Table {
    name: String,
    enabled: bool,
    forced: bool,
    has_policy: bool,
    /// The app's role owns it, or has the privileges of its owner.
    owned: bool,
}

/// Fail, with one line per problem, when the policies would not apply to the app's connections.
pub(crate) async fn check(db: &DatabaseConnection) -> anyhow::Result<()> {
    if db.get_database_backend() != DatabaseBackend::Postgres {
        return Ok(());
    }
    let tables = protected_tables(db).await?;
    if tables.is_empty() {
        return Ok(());
    }

    let role = sql!(
        "SELECT current_user::text AS name, rolsuper, rolbypassrls
         FROM pg_roles WHERE rolname = current_user"
    )
    .one(db)
    .await?;
    let name: String = role.try_get("", "name")?;
    let mut problems = Vec::new();
    let names = list(tables.iter().filter(|t| t.enabled).map(|t| t.name.as_str()));
    if role.try_get::<bool>("", "rolsuper")? {
        problems.push(format!(
            "the app connects to Postgres as `{name}`, a superuser, and superusers ignore \
             row-level security, so {names} would be open to every tenant; set \
             `database.runtime_role` (docs/TENANCY.md)"
        ));
    } else {
        if role.try_get::<bool>("", "rolbypassrls")? {
            problems.push(format!(
                "the app's role `{name}` has BYPASSRLS, which ignores row-level security on \
                 {names}; use a role without it"
            ));
        }
        if let Some(unscoped) = super::role::unscoped_role(db).await?
            && inherits(db, &unscoped).await?
        {
            problems.push(format!(
                "the app's role `{name}` has the rights of `{unscoped}`, the role of \
                 Scope::unscoped, which sees every row of {names}; grant it `WITH INHERIT \
                 FALSE`, or make `{name}` NOINHERIT"
            ));
        }
    }

    for table in &tables {
        let t = &table.name;
        if table.has_policy && !table.enabled {
            problems.push(format!(
                "table `{t}` has policies, but row-level security is off, so they do not \
                 apply; `ALTER TABLE {t} ENABLE ROW LEVEL SECURITY`, or use `rwfw_protect`"
            ));
        } else if table.enabled && !table.forced && table.owned {
            problems.push(format!(
                "table `{t}` has row-level security, but the app's role `{name}` owns it, and \
                 the owner passes the policies; set `database.runtime_role` to a role that \
                 owns no table (docs/TENANCY.md)"
            ));
        }
    }

    for (view, table) in definer_views(db).await? {
        problems.push(format!(
            "view `{view}` reads `{table}`, which has row-level security, but runs as its \
             owner; `ALTER VIEW {view} SET (security_invoker = on)`"
        ));
    }

    if problems.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("{}", problems.join("\n"))
    }
}

/// The app's role has the rights of `role` (inherits it), not only the right to switch to it.
async fn inherits(db: &impl ConnectionTrait, role: &str) -> anyhow::Result<bool> {
    Ok(
        sql!("SELECT pg_has_role(current_user, {role}::name, 'USAGE') AS inherits")
            .one(db)
            .await?
            .try_get("", "inherits")?,
    )
}

async fn protected_tables(db: &impl ConnectionTrait) -> anyhow::Result<Vec<Table>> {
    let rows = sql!(
        "SELECT c.oid::regclass::text AS name,
                c.relrowsecurity AS enabled,
                c.relforcerowsecurity AS forced,
                EXISTS (SELECT 1 FROM pg_policy p WHERE p.polrelid = c.oid) AS has_policy,
                pg_has_role(current_user, c.relowner, 'USAGE') AS owned
         FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p')
           AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'
           AND (c.relrowsecurity OR EXISTS (SELECT 1 FROM pg_policy p WHERE p.polrelid = c.oid))
         ORDER BY 1"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(Table {
                name: row.try_get("", "name")?,
                enabled: row.try_get("", "enabled")?,
                forced: row.try_get("", "forced")?,
                has_policy: row.try_get("", "has_policy")?,
                owned: row.try_get("", "owned")?,
            })
        })
        .collect()
}

/// Views that read a table with row-level security and run as their owner (no
/// `security_invoker`): the policies are checked against the owner, not the app.
pub(crate) async fn definer_views(
    db: &impl ConnectionTrait,
) -> anyhow::Result<Vec<(String, String)>> {
    let rows = sql!(
        "SELECT DISTINCT v.oid::regclass::text AS view, t.oid::regclass::text AS tbl
         FROM pg_class v
         JOIN pg_rewrite r ON r.ev_class = v.oid
         JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid
                         AND d.refclassid = 'pg_class'::regclass
         JOIN pg_class t ON t.oid = d.refobjid
         WHERE v.relkind = 'v' AND t.relrowsecurity AND t.oid <> v.oid
           AND NOT coalesce((SELECT option_value::boolean
                             FROM pg_options_to_table(v.reloptions)
                             WHERE option_name = 'security_invoker'), false)
         ORDER BY 1, 2"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| Ok((row.try_get("", "view")?, row.try_get("", "tbl")?)))
        .collect()
}

/// `a`, `a` and `b`, or `a`, `b` and 3 other tables.
fn list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<_> = names.map(|name| format!("`{name}`")).collect();
    match names.len() {
        0 => "the protected tables".into(),
        1 => names[0].clone(),
        2 => format!("{} and {}", names[0], names[1]),
        3 => format!("{}, {} and {}", names[0], names[1], names[2]),
        n => format!("{}, {} and {} other tables", names[0], names[1], n - 2),
    }
}

#[cfg(test)]
mod tests {
    use super::list;

    #[test]
    fn the_list_names_a_few_tables() {
        assert_eq!(list([].into_iter()), "the protected tables");
        assert_eq!(list(["a"].into_iter()), "`a`");
        assert_eq!(list(["a", "b"].into_iter()), "`a` and `b`");
        assert_eq!(list(["a", "b", "c"].into_iter()), "`a`, `b` and `c`");
        assert_eq!(
            list(["a", "b", "c", "d", "e"].into_iter()),
            "`a`, `b` and 3 other tables"
        );
    }
}
