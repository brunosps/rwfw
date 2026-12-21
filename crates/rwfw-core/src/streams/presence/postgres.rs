//! The presence's SQL on Postgres. The time of every statement is the test clock's when set,
//! else the database's (`statement_timestamp()`), as the jobs': an instance with a wrong clock
//! does not sweep the others' rows.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbErr};

use super::{Gone, Row};
use crate::sql::{Sql, sql};

/// The time of a statement.
fn ts(now: Option<DateTime<Utc>>) -> Sql {
    sql!("COALESCE({now}::timestamptz, statement_timestamp())")
}

/// `secs` as an interval.
fn secs(duration: Duration) -> Sql {
    let secs = duration.as_secs_f64();
    sql!("({secs}::double precision * interval '1 second')")
}

/// `rows`, written or written again: a row swept during an outage comes back.
pub(super) async fn insert(
    db: &impl ConnectionTrait,
    rows: &[Row],
    instance: &str,
    now: Option<DateTime<Utc>>,
    ttl: Duration,
    cap: Duration,
) -> Result<(), DbErr> {
    let rows = serde_json::to_string(rows).expect("rows are JSON");
    let (t1, t2, t3, t4) = (ts(now), ts(now), ts(now), ts(now));
    let (cap1, cap2, ttl) = (secs(cap), secs(cap), secs(ttl));
    sql!(
        "INSERT INTO public.rwfw_presence
             (id, key, channels, instance, closing, opened_at, ends_at, expires_at)
         SELECT r.id::uuid, r.key, r.channels, {instance}::uuid, FALSE, {t1}, {t2} + {cap1},
                LEAST({t3} + {ttl}, {t4} + {cap2})
         FROM jsonb_to_recordset({rows}::jsonb) AS r(id text, key text, channels text)
         ON CONFLICT (id) DO UPDATE
         SET channels = EXCLUDED.channels, instance = EXCLUDED.instance, closing = FALSE,
             expires_at = LEAST(EXCLUDED.expires_at, rwfw_presence.ends_at)"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Renew the rows of `ids`: the ones that came back.
pub(super) async fn renew(
    db: &impl ConnectionTrait,
    ids: &[String],
    now: Option<DateTime<Utc>>,
    ttl: Duration,
) -> Result<Vec<String>, DbErr> {
    let ids = serde_json::to_string(ids).expect("ids are JSON");
    let (now, ttl) = (ts(now), secs(ttl));
    let rows = sql!(
        "UPDATE public.rwfw_presence SET expires_at = LEAST({now} + {ttl}, ends_at)
         WHERE id IN (SELECT value::uuid FROM jsonb_array_elements_text({ids}::jsonb))
         RETURNING id::text AS id"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| row.try_get::<String>("", "id"))
        .collect()
}

/// The new channels of `rows`.
pub(super) async fn set_channels(db: &impl ConnectionTrait, rows: &[Row]) -> Result<(), DbErr> {
    let rows = serde_json::to_string(rows).expect("rows are JSON");
    sql!(
        "UPDATE public.rwfw_presence AS p SET channels = r.channels
         FROM jsonb_to_recordset({rows}::jsonb) AS r(id text, key text, channels text)
         WHERE p.id = r.id::uuid"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The rows of `ids` are closing: they live `grace` more, at most.
pub(super) async fn depart(
    db: &impl ConnectionTrait,
    ids: &[String],
    now: Option<DateTime<Utc>>,
    grace: Duration,
) -> Result<(), DbErr> {
    let ids = serde_json::to_string(ids).expect("ids are JSON");
    let (now, grace) = (ts(now), secs(grace));
    sql!(
        "UPDATE public.rwfw_presence
         SET closing = TRUE, expires_at = LEAST(expires_at, {now} + {grace})
         WHERE id IN (SELECT value::uuid FROM jsonb_array_elements_text({ids}::jsonb))"
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Every row of `instance` is closing: the shutdown.
pub(super) async fn close_instance(
    db: &impl ConnectionTrait,
    instance: &str,
    now: Option<DateTime<Utc>>,
    grace: Duration,
) -> Result<u64, DbErr> {
    let (now, grace) = (ts(now), secs(grace));
    sql!(
        "UPDATE public.rwfw_presence
         SET closing = TRUE, expires_at = LEAST(expires_at, {now} + {grace})
         WHERE instance = {instance}::uuid"
    )
    .execute(db)
    .await
}

/// Delete the expired rows; the ones whose key has no live row left, with their channels.
pub(super) async fn sweep(
    db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<Gone>, DbErr> {
    let (t1, t2, t3) = (ts(now), ts(now), ts(now));
    let rows = sql!(
        "WITH gone AS (
             DELETE FROM public.rwfw_presence WHERE expires_at <= {t1}
             RETURNING key, channels, closing, opened_at
         )
         SELECT g.key, g.channels, g.closing,
                EXTRACT(EPOCH FROM ({t2} - g.opened_at))::double precision AS age,
                NOT EXISTS (
                    SELECT 1 FROM public.rwfw_presence p WHERE p.key = g.key AND p.expires_at > {t3}
                ) AS offline
         FROM gone g"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(Gone {
                key: row.try_get("", "key")?,
                channels: row.try_get("", "channels")?,
                closing: row.try_get("", "closing")?,
                age: row.try_get::<f64>("", "age")?.max(0.0),
                offline: row.try_get("", "offline")?,
            })
        })
        .collect()
}

/// Whether `key` has a row that has not expired (`connected`: and is not closing).
pub(super) async fn has<C: ConnectionTrait + ?Sized>(
    db: &C,
    key: &str,
    connected: bool,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let now = ts(now);
    let closing = if connected {
        sql!(" AND NOT closing")
    } else {
        Sql::new()
    };
    let statement = sql!(
        "SELECT EXISTS (
             SELECT 1 FROM public.rwfw_presence WHERE key = {key} AND expires_at > {now}{closing}
         ) AS found"
    )
    .statement(db.get_database_backend())?;
    let row = db
        .query_one(statement)
        .await?
        .ok_or_else(|| DbErr::Custom("EXISTS gave no row".into()))?;
    row.try_get("", "found")
}

/// The keys of `keys` that are online.
pub(super) async fn online_keys<C: ConnectionTrait + ?Sized>(
    db: &C,
    keys: &[String],
    now: Option<DateTime<Utc>>,
) -> Result<Vec<String>, DbErr> {
    let keys = serde_json::to_string(keys).expect("keys are JSON");
    let now = ts(now);
    let statement = sql!(
        "SELECT DISTINCT key FROM public.rwfw_presence
         WHERE key IN (SELECT value FROM jsonb_array_elements_text({keys}::jsonb))
           AND expires_at > {now}"
    )
    .statement(db.get_database_backend())?;
    db.query_all(statement)
        .await?
        .iter()
        .map(|row| row.try_get("", "key"))
        .collect()
}
