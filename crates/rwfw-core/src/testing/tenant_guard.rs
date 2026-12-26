//! A test that fails when a tenant's table is not protected by row-level security, so a new
//! table cannot forget it (R17).

use sea_orm::{ConnectionTrait, DatabaseBackend};

use crate::sql::sql;

/// Fail, with one line per finding, when a table that has one of `columns` (the tenant's, such
/// as `&["account_id"]`) lacks row-level security or a policy, and when
/// a materialized view reads a protected table: row-level security does not apply to what a
/// materialized view holds. Each exception names the table and says why:
/// `&[("audit_events", "append-only, read by the owner only")]`. The job queue's tables
/// (`rwfw_jobs`, `rwfw_job_throttles`) are left out: the worker claims across tenants, and each
/// row carries the scope its job runs with (`docs/JOBS.md`). Nothing to check on SQLite.
///
/// ```ignore
/// #[rwfw_macros::test]
/// async fn every_account_table_is_protected(app: TestApp) {
///     assert_tenant_tables_protected(app.db(), &["account_id"], &[]).await;
/// }
/// ```
#[track_caller]
pub fn assert_tenant_tables_protected<'a>(
    db: &'a impl ConnectionTrait,
    columns: &'a [&'a str],
    exceptions: &'a [(&'a str, &'a str)],
) -> impl Future<Output = ()> + 'a {
    let caller = std::panic::Location::caller();
    async move {
        if let Some((table, _)) = exceptions.iter().find(|(_, why)| why.trim().is_empty()) {
            panic!("{caller}: the exception `{table}` needs a reason");
        }
        let findings = match findings(db, columns, exceptions).await {
            Ok(findings) => findings,
            Err(error) => panic!("{caller}: assert_tenant_tables_protected: {error:#}"),
        };
        if !findings.is_empty() {
            panic!(
                "{caller}: tenant tables without row-level security:\n{}",
                findings.join("\n")
            );
        }
    }
}

/// The framework's tables with a `tenant_id` that hold every tenant's rows on purpose: the job
/// queue's and its batches', the cache's, which keeps the tenant in its key, the mail ledger, which the worker
/// reads across tenants as it reads the queue, the rows of the notification bell, which a
/// sender writes for other users and every read filters by user, and the storage's pending
/// objects and deletes, which the framework writes and its maintenance works across tenants, and the
/// memberships of R33, which every query reads with the tenant named (the resource's, so the
/// creator of a resource has a role before the scope has its tenant), and the grants of the
/// guests and the API tokens, which are read before the scope has a tenant and compared with the
/// resource's.
const QUEUE_TABLES: [&str; 11] = [
    "rwfw_jobs",
    "rwfw_job_batches",
    "rwfw_job_throttles",
    "rwfw_job_queues",
    "rwfw_cache",
    "rwfw_mails",
    "rwfw_notifications",
    "rwfw_storage_pending",
    "rwfw_memberships",
    "rwfw_grants",
    "rwfw_api_tokens",
];

async fn findings(
    db: &impl ConnectionTrait,
    columns: &[&str],
    exceptions: &[(&str, &str)],
) -> anyhow::Result<Vec<String>> {
    if db.get_database_backend() != DatabaseBackend::Postgres || columns.is_empty() {
        return Ok(Vec::new());
    }
    let excepted = |name: &str| {
        let bare = name.rsplit_once('.').map_or(name, |(_, bare)| bare);
        if QUEUE_TABLES.contains(&bare) {
            return true;
        }
        exceptions.iter().any(|(table, _)| {
            *table == name
                || name
                    .rsplit_once('.')
                    .is_some_and(|(_, bare)| bare == *table)
        })
    };

    let rows = sql!(
        "SELECT c.oid::regclass::text AS name,
                min(a.attname::text) AS column_name,
                bool_or(c.relrowsecurity) AS enabled,
                EXISTS (SELECT 1 FROM pg_policy p WHERE p.polrelid = c.oid) AS has_policy
         FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
         WHERE c.relkind IN ('r', 'p')
           AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'
           AND a.attname::text IN ({columns:list})
         GROUP BY c.oid
         ORDER BY 1"
    )
    .all(db)
    .await?;

    let mut findings = Vec::new();
    for row in rows {
        let name: String = row.try_get("", "name")?;
        if excepted(&name) {
            continue;
        }
        let column: String = row.try_get("", "column_name")?;
        let enabled: bool = row.try_get("", "enabled")?;
        let has_policy: bool = row.try_get("", "has_policy")?;
        let missing = if !enabled {
            "no row-level security"
        } else if !has_policy {
            "no policy"
        } else {
            continue;
        };
        // rwfw: raw sql: a message that shows the SQL to write, not SQL that runs.
        findings.push(format!(
            "table `{name}` has column `{column}` but {missing}; protect it with `SELECT \
             rwfw_protect('{name}', '{column}')` in a migration, or list it as an exception \
             with a reason"
        ));
    }

    let views = sql!(
        "SELECT DISTINCT v.oid::regclass::text AS view, t.oid::regclass::text AS tbl
         FROM pg_class v
         JOIN pg_rewrite r ON r.ev_class = v.oid
         JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = r.oid
                         AND d.refclassid = 'pg_class'::regclass
         JOIN pg_class t ON t.oid = d.refobjid
         WHERE v.relkind = 'm' AND t.relrowsecurity AND t.oid <> v.oid
         ORDER BY 1, 2"
    )
    .all(db)
    .await?;
    for row in views {
        let view: String = row.try_get("", "view")?;
        if excepted(&view) {
            continue;
        }
        let table: String = row.try_get("", "tbl")?;
        findings.push(format!(
            "materialized view `{view}` reads `{table}`, which has row-level security, but \
             holds its rows for every tenant; drop it, or list it as an exception with a reason"
        ));
    }
    Ok(findings)
}
