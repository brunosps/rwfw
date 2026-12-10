//! The role the app acts as (`database.runtime_role`): made and given its grants by the login,
//! the owner of the tables, at startup and on `migrate`.
//!
//! The role owns nothing and runs no DDL: it reads and writes the rows the policies let it, and
//! cannot alter a table, switch row-level security off or drop a policy. It is made NOINHERIT,
//! so a role granted to it gives it the right to switch (`SET ROLE`), not that role's rows.
//!
//! The role of `Scope::unscoped` (`rwfw_unscoped_role()`, made by `rwfw_enable`) gets the same
//! grants, and the login and the app's role may switch to it without inheriting it.

use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::config::AppConfig;
use crate::sql::sql;

/// A role name the config may give: `[a-z_][a-z0-9_]*`, at most 63 bytes, so it goes in DDL and
/// in the connection's options without quoting surprises.
pub(crate) fn validate(role: &str) -> anyhow::Result<()> {
    let mut chars = role.chars();
    let valid = role.len() <= 63
        && chars
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !valid {
        anyhow::bail!(
            "database.runtime_role `{role}` is not a role name rwfw takes: lowercase letters, \
             digits and `_`, starting with a letter or `_`"
        );
    }
    Ok(())
}

/// The role of `config`, on Postgres, once its name is checked.
pub(crate) fn runtime_role(config: &AppConfig) -> anyhow::Result<Option<String>> {
    let database = config.database()?;
    let Some(role) = database.runtime_role.filter(|role| !role.trim().is_empty()) else {
        return Ok(None);
    };
    if crate::db::is_sqlite(&database.url) || !database.url.starts_with("postgres") {
        return Ok(None);
    }
    validate(&role)?;
    Ok(Some(role))
}

/// Make the runtime role when it is missing, and give it its grants, connected as the login. A
/// no-op without `database.runtime_role`, on SQLite, and when the login is the role itself.
pub async fn prepare(config: &AppConfig) -> anyhow::Result<()> {
    let Some(role) = runtime_role(config)? else {
        return Ok(());
    };
    let url = config.database()?.url;
    let db = crate::db::connect_url_with(&url, Some(1)).await?;
    let result = prepare_on(&db, &role).await;
    let _ = db.close().await;
    result
}

async fn prepare_on(db: &DatabaseConnection, role: &str) -> anyhow::Result<()> {
    let login = sql!(
        "SELECT current_user::text AS name, rolsuper, rolcreaterole
         FROM pg_roles WHERE rolname = current_user"
    )
    .one(db)
    .await?;
    let name: String = login.try_get("", "name")?;
    let superuser: bool = login.try_get("", "rolsuper")?;
    let create_role: bool = login.try_get("", "rolcreaterole")?;
    if name == role {
        // Two logins: the app's is the role itself, and `migrate` gives the grants.
        return Ok(());
    }

    if !exists(db, role).await? {
        if !(superuser || create_role) {
            anyhow::bail!(
                "role `{role}` does not exist and `{name}` cannot create it; run as a database \
                 admin: `CREATE ROLE {role} NOLOGIN NOINHERIT; GRANT {role} TO {name};`"
            );
        }
        let quoted = quote(role);
        // rwfw: raw sql: CREATE ROLE takes no parameters; the name is checked and quoted.
        let created = db
            .execute_unprepared(&format!("CREATE ROLE {quoted} NOLOGIN NOINHERIT"))
            .await;
        // Two tests booting at once may both try: the other one made it.
        if let Err(error) = created
            && !exists(db, role).await?
        {
            return Err(error.into());
        }
    }

    if !superuser {
        let member = sql!("SELECT pg_has_role(current_user, {role}::name, 'MEMBER') AS member")
            .one(db)
            .await?
            .try_get::<bool>("", "member")?;
        if !member {
            let (role_q, login_q) = (quote(role), quote(&name));
            // rwfw: raw sql: GRANT takes no parameters; both names are quoted.
            let granted = db
                .execute_unprepared(&format!("GRANT {role_q} TO {login_q}"))
                .await;
            if granted.is_err() {
                anyhow::bail!(
                    "`{name}` cannot act as `{role}`; run as a database admin: \
                     `GRANT {role} TO {name};`"
                );
            }
        }
    }

    let unscoped = unscoped_role(db).await?;
    grant(db, role).await?;
    if let Some(unscoped) = &unscoped {
        grant(db, unscoped).await?;
        let version = server_version(db).await?;
        // The login switches to it in the app's connections, unless it is a superuser; the app's
        // role switches to it when it is a login of its own.
        if !superuser {
            allow_switch(db, &name, unscoped, version).await;
        }
        allow_switch(db, role, unscoped, version).await;
    }
    Ok(())
}

/// The role of `Scope::unscoped`, when `rwfw_enable` made it.
pub(crate) async fn unscoped_role(db: &impl ConnectionTrait) -> anyhow::Result<Option<String>> {
    let row = sql!(
        "SELECT r.rolname::text AS name FROM pg_roles r
         WHERE to_regproc('public.rwfw_unscoped_role') IS NOT NULL
           AND r.rolname = (SELECT public.rwfw_unscoped_role())"
    )
    .optional(db)
    .await;
    match row {
        Ok(row) => Ok(row.map(|row| row.try_get("", "name")).transpose()?),
        // Before the core's migrations, the function does not exist yet.
        Err(error) if error.to_string().contains("rwfw_unscoped_role") => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn server_version(db: &DatabaseConnection) -> anyhow::Result<i32> {
    Ok(
        sql!("SELECT current_setting('server_version_num')::int AS version")
            .one(db)
            .await?
            .try_get("", "version")?,
    )
}

/// Let `member` switch to `target` (`SET ROLE`) without its rows: `WITH INHERIT FALSE` on
/// Postgres 16, and a plain grant before 16 only when `member` is NOINHERIT. What cannot be
/// granted goes to the log: only `Scope::unscoped` needs it, and it fails with the command.
async fn allow_switch(db: &DatabaseConnection, member: &str, target: &str, version: i32) {
    let can = if version >= 160_000 { "SET" } else { "MEMBER" };
    let allowed = sql!("SELECT pg_has_role({member}::name, {target}::name, {can}) AS allowed")
        .one(db)
        .await
        .and_then(|row| row.try_get::<bool>("", "allowed"));
    if matches!(allowed, Ok(true)) {
        return;
    }
    let (member_q, target_q) = (quote(member), quote(target));
    let statement = if version >= 160_000 {
        format!("GRANT {target_q} TO {member_q} WITH INHERIT FALSE, SET TRUE")
    } else {
        let inherits = sql!("SELECT rolinherit FROM pg_roles WHERE rolname = {member}")
            .one(db)
            .await
            .and_then(|row| row.try_get::<bool>("", "rolinherit"));
        if !matches!(inherits, Ok(false)) {
            tracing::warn!(
                "`{member}` inherits the roles granted to it, so rwfw does not grant it \
                 `{target}`, which sees every row; Scope::unscoped needs Postgres 16 there, or \
                 `ALTER ROLE {member} NOINHERIT`"
            );
            return;
        }
        format!("GRANT {target_q} TO {member_q}")
    };
    // rwfw: raw sql: GRANT takes no parameters; both names are quoted.
    if let Err(error) = db.execute_unprepared(&statement).await {
        tracing::warn!(
            "`{member}` cannot switch to `{target}`, so Scope::unscoped will fail there ({error}); \
             run as a database admin: `GRANT {target} TO {member};`"
        );
    }
}

async fn exists(db: &DatabaseConnection, role: &str) -> anyhow::Result<bool> {
    Ok(
        sql!("SELECT 1 AS found FROM pg_roles WHERE rolname = {role}")
            .optional(db)
            .await?
            .is_some(),
    )
}

/// The schemas of the database, without Postgres's own.
pub(crate) async fn schemas(db: &impl ConnectionTrait) -> anyhow::Result<Vec<String>> {
    let rows = sql!(
        "SELECT nspname::text AS name FROM pg_namespace
         WHERE nspname NOT LIKE 'pg\\_%' AND nspname <> 'information_schema'
         ORDER BY nspname"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| Ok(row.try_get::<String>("", "name")?))
        .collect()
}

/// Rows of every table and view, and the sequences, of every schema, also of the ones the login
/// creates later (default privileges): a table a migration or a test makes after the boot. A
/// schema or table the login may not grant on gives a warning from Postgres, not an error.
async fn grant(db: &DatabaseConnection, role: &str) -> anyhow::Result<()> {
    let role = quote(role);
    for schema in schemas(db).await? {
        let schema = quote(&schema);
        // rwfw: raw sql: GRANT takes no parameters; both names are quoted.
        db.execute_unprepared(&format!(
            "GRANT USAGE ON SCHEMA {schema} TO {role};
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA {schema} TO {role};
             GRANT USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA {schema} TO {role};
             ALTER DEFAULT PRIVILEGES IN SCHEMA {schema}
                 GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO {role};
             ALTER DEFAULT PRIVILEGES IN SCHEMA {schema}
                 GRANT USAGE, SELECT, UPDATE ON SEQUENCES TO {role};"
        ))
        .await?;
    }
    Ok(())
}

/// A Postgres identifier between double quotes, with the quotes inside doubled.
pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_names_are_plain_identifiers() {
        for role in ["coffrebox_runtime", "_r", "app2"] {
            assert!(validate(role).is_ok(), "{role}");
        }
        for role in [
            "",
            "Upper",
            "2app",
            "a-b",
            "a b",
            "x\";drop",
            &"a".repeat(64),
        ] {
            let error = validate(role).unwrap_err().to_string();
            assert!(error.contains("is not a role name"), "{role}: {error}");
        }
    }

    #[test]
    fn quote_doubles_the_quotes_inside() {
        assert_eq!(quote("public"), "\"public\"");
        assert_eq!(quote("a\"b"), "\"a\"\"b\"");
    }
}
