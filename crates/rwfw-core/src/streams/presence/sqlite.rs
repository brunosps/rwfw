//! The presence's SQL on SQLite: the structure of Postgres's, in SQLite's dialect. The times
//! come from Rust (the test clock's, else the system's), as the text of `Sql::time`, which
//! compares as text; the lists go as one JSON parameter, read by `json_each`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbErr};

use super::{Gone, Row};
use crate::sql::{Sql, sql};

fn at(now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    now.unwrap_or_else(Utc::now)
}

fn plus(now: DateTime<Utc>, duration: Duration) -> Sql {
    Sql::time(now + chrono::Duration::from_std(duration).unwrap_or(chrono::TimeDelta::MAX))
}

pub(super) async fn insert(
    db: &impl ConnectionTrait,
    rows: &[Row],
    instance: &str,
    now: Option<DateTime<Utc>>,
    ttl: Duration,
    cap: Duration,
) -> Result<(), DbErr> {
    let now = at(now);
    for row in rows {
        let (id, key, channels) = (&row.id, &row.key, &row.channels);
        let (opened, ends, expires) = (Sql::time(now), plus(now, cap), plus(now, ttl.min(cap)));
        sql!(
            "INSERT INTO rwfw_presence
                 (id, key, channels, instance, closing, opened_at, ends_at, expires_at)
             VALUES ({id}, {key}, {channels}, {instance}, 0, {opened}, {ends}, {expires})
             ON CONFLICT (id) DO UPDATE
             SET channels = excluded.channels, instance = excluded.instance, closing = 0,
                 expires_at = MIN(excluded.expires_at, rwfw_presence.ends_at)"
        )
        .execute(db)
        .await?;
    }
    Ok(())
}

pub(super) async fn renew(
    db: &impl ConnectionTrait,
    ids: &[String],
    now: Option<DateTime<Utc>>,
    ttl: Duration,
) -> Result<Vec<String>, DbErr> {
    let ids = serde_json::to_string(ids).expect("ids are JSON");
    let expires = plus(at(now), ttl);
    let rows = sql!(
        "UPDATE rwfw_presence SET expires_at = MIN({expires}, ends_at)
         WHERE id IN (SELECT value FROM json_each({ids}))
         RETURNING id"
    )
    .all(db)
    .await?;
    rows.iter()
        .map(|row| row.try_get::<String>("", "id"))
        .collect()
}

pub(super) async fn set_channels(db: &impl ConnectionTrait, rows: &[Row]) -> Result<(), DbErr> {
    for row in rows {
        let (id, channels) = (&row.id, &row.channels);
        sql!("UPDATE rwfw_presence SET channels = {channels} WHERE id = {id}")
            .execute(db)
            .await?;
    }
    Ok(())
}

pub(super) async fn depart(
    db: &impl ConnectionTrait,
    ids: &[String],
    now: Option<DateTime<Utc>>,
    grace: Duration,
) -> Result<(), DbErr> {
    let ids = serde_json::to_string(ids).expect("ids are JSON");
    let until = plus(at(now), grace);
    sql!(
        "UPDATE rwfw_presence SET closing = 1, expires_at = MIN(expires_at, {until})
         WHERE id IN (SELECT value FROM json_each({ids}))"
    )
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn close_instance(
    db: &impl ConnectionTrait,
    instance: &str,
    now: Option<DateTime<Utc>>,
    grace: Duration,
) -> Result<u64, DbErr> {
    let until = plus(at(now), grace);
    sql!(
        "UPDATE rwfw_presence SET closing = 1, expires_at = MIN(expires_at, {until})
         WHERE instance = {instance}"
    )
    .execute(db)
    .await
}

pub(super) async fn sweep(
    db: &impl ConnectionTrait,
    now: Option<DateTime<Utc>>,
) -> Result<Vec<Gone>, DbErr> {
    let now = at(now);
    let cut = Sql::time(now);
    let rows = sql!(
        "DELETE FROM rwfw_presence WHERE expires_at <= {cut}
         RETURNING key, channels, closing, opened_at"
    )
    .all(db)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut gone = Vec::with_capacity(rows.len());
    for row in &rows {
        let opened: String = row.try_get("", "opened_at")?;
        let age = crate::jobs::driver::parse_time(&opened)
            .map(|opened| (now - opened).num_milliseconds().max(0) as f64 / 1000.0)
            .unwrap_or(0.0);
        gone.push(Gone {
            key: row.try_get("", "key")?,
            channels: row.try_get("", "channels")?,
            closing: super::get_bool(row, "closing")?,
            age,
            offline: true,
        });
    }
    let keys: Vec<&str> = gone.iter().map(|gone| gone.key.as_str()).collect();
    let alive = alive_keys(db, &keys, now).await?;
    for gone in &mut gone {
        gone.offline = !alive.contains(&gone.key);
    }
    Ok(gone)
}

async fn alive_keys<C: ConnectionTrait + ?Sized>(
    db: &C,
    keys: &[&str],
    now: DateTime<Utc>,
) -> Result<Vec<String>, DbErr> {
    let keys = serde_json::to_string(keys).expect("keys are JSON");
    let now = Sql::time(now);
    let statement = sql!(
        "SELECT DISTINCT key FROM rwfw_presence
         WHERE key IN (SELECT value FROM json_each({keys})) AND expires_at > {now}"
    )
    .statement(db.get_database_backend())?;
    db.query_all(statement)
        .await?
        .iter()
        .map(|row| row.try_get("", "key"))
        .collect()
}

pub(super) async fn has<C: ConnectionTrait + ?Sized>(
    db: &C,
    key: &str,
    connected: bool,
    now: Option<DateTime<Utc>>,
) -> Result<bool, DbErr> {
    let now = Sql::time(at(now));
    let closing = if connected {
        sql!(" AND closing = 0")
    } else {
        Sql::new()
    };
    let statement = sql!(
        "SELECT EXISTS (
             SELECT 1 FROM rwfw_presence WHERE key = {key} AND expires_at > {now}{closing}
         ) AS found"
    )
    .statement(db.get_database_backend())?;
    let row = db
        .query_one(statement)
        .await?
        .ok_or_else(|| DbErr::Custom("EXISTS gave no row".into()))?;
    super::get_bool(&row, "found")
}

pub(super) async fn online_keys<C: ConnectionTrait + ?Sized>(
    db: &C,
    keys: &[String],
    now: Option<DateTime<Utc>>,
) -> Result<Vec<String>, DbErr> {
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    alive_keys(db, &keys, at(now)).await
}
