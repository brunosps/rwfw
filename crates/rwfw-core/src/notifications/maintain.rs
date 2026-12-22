//! The notifications' part of the worker's maintenance, of `/health` and of the boot
//! (`docs/specs/r26-notificacoes.md`, section 12).

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, DbErr};

use super::{Notifications, database, prefs};
use crate::app::AppState;
use crate::sql;
use crate::sql::Sql;

const TARGET: &str = "rwfw::notifications";
const BATCH: u32 = 500;
/// The longest a round of the prune takes.
const BUDGET: Duration = Duration::from_secs(10);
/// The longest `/health` waits for its count.
const HEALTH_WAIT: Duration = Duration::from_secs(2);
/// The names of preferences a warning lists.
const NAMES_SHOWN: usize = 5;

/// Delete the rows past `notifications.keep_days`, read or not. The marks and the preferences
/// do not expire. Tables missing at the boot are looked for again here: a `migrate` after the
/// boot takes effect without a restart nor a send.
pub(crate) async fn maintain(state: &AppState, control: &DatabaseConnection) {
    let notify = &state.notify;
    if !notify.is_used() {
        return;
    }
    if notify.is_missing() {
        notify.probe().await;
        if notify.is_missing() {
            return;
        }
    }
    let keep = chrono::Duration::days(i64::from(notify.config().keep_days));
    let before = state.clock.now() - keep;
    let started = Instant::now();
    loop {
        match database::prune(control, before, BATCH).await {
            Ok(deleted) if deleted >= u64::from(BATCH) && started.elapsed() < BUDGET => {}
            Ok(_) => break,
            Err(error) => {
                tracing::warn!(target: TARGET, "the prune of the notifications failed: {error}");
                break;
            }
        }
    }
}

/// The `notifications` section of `/health`: whether the tables are there, and the jobs of the
/// notifications that wait in their queues, with how long the oldest due one has waited.
/// `None` in an app without a notification.
pub(crate) async fn health(state: &AppState) -> Option<serde_json::Value> {
    let notify = &state.notify;
    if !notify.is_used() {
        return None;
    }
    let mut queues: Vec<String> = notify
        .inner
        .registered
        .values()
        .map(|registration| (registration.options)().queue.to_string())
        .collect();
    queues.sort();
    queues.dedup();
    let counted = tokio::time::timeout(HEALTH_WAIT, waiting(&state.db, &queues, state.clock.now()))
        .await
        .ok()
        .and_then(Result::ok);
    let (waiting, oldest_secs) = match counted {
        Some((waiting, oldest)) => (serde_json::json!(waiting), serde_json::json!(oldest)),
        None => (serde_json::Value::Null, serde_json::Value::Null),
    };
    Some(serde_json::json!({
        "table": !notify.is_missing(),
        "waiting": waiting,
        "oldest_secs": oldest_secs,
    }))
}

/// The jobs `notification:*` not yet run in `queues`, and the seconds the oldest due one has
/// waited past its `run_at` (0 when none is due).
async fn waiting(
    db: &impl ConnectionTrait,
    queues: &[String],
    now: DateTime<Utc>,
) -> Result<(i64, i64), DbErr> {
    let jobs = match db.get_database_backend() {
        DatabaseBackend::Sqlite => sql!("rwfw_jobs"),
        _ => sql!("public.rwfw_jobs"),
    };
    let at = Sql::time(now);
    let row = sql!(
        "SELECT COUNT(*) AS waiting, MIN(CASE WHEN run_at <= {at} THEN run_at END) AS oldest
           FROM {jobs}
          WHERE state IN ('scheduled', 'available') AND queue IN ({queues:list})
            AND name LIKE 'notification:%'"
    )
    .one(db)
    .await?;
    let waiting: i64 = row.try_get("", "waiting")?;
    let oldest = crate::sql::get_time(&row, "oldest")?
        .map(|at| (now - at).num_seconds().max(0))
        .unwrap_or(0);
    Ok((waiting, oldest))
}

/// At the boot: warn about the preferences whose notification no type of the binary has, nor
/// renamed from. They do nothing; `rwfw` does not delete them, as the app may bring the name
/// back.
pub(crate) async fn warn_orphans(notify: &Notifications) {
    let names = match prefs::by_name(&notify.inner.db).await {
        Ok(names) => names,
        Err(error) => {
            tracing::debug!(target: TARGET, "could not read the preferences: {error}");
            return;
        }
    };
    let known = |name: &str| {
        super::registrations().any(|registration| {
            registration.name == name || registration.renamed_from() == Some(name)
        })
    };
    if let Some(warning) = orphans(names, known) {
        tracing::warn!(target: TARGET, "{warning}");
    }
}

/// The warning about the preferences of names `known` does not know, if any.
fn orphans(names: Vec<(String, i64)>, known: impl Fn(&str) -> bool) -> Option<String> {
    let orphans: Vec<(String, i64)> = names
        .into_iter()
        .filter(|(name, _)| name != prefs::ALL && !known(name))
        .collect();
    if orphans.is_empty() {
        return None;
    }
    let count: i64 = orphans.iter().map(|(_, n)| n).sum();
    let mut shown: Vec<&str> = orphans
        .iter()
        .take(NAMES_SHOWN)
        .map(|(name, _)| name.as_str())
        .collect();
    if orphans.len() > NAMES_SHOWN {
        shown.push("…");
    }
    Some(format!(
        "notifications: {count} preferences name notifications that no longer exist ({})",
        shown.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preferences_of_names_no_type_has_are_counted() {
        let known = |name: &str| name == "shop.order_shipped";
        let names = |list: &[(&str, i64)]| {
            list.iter()
                .map(|(name, n)| (name.to_string(), *n))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            orphans(names(&[("*", 4), ("shop.order_shipped", 9)]), known),
            None
        );
        assert_eq!(
            orphans(
                names(&[("*", 1), ("shop.order_old", 12), ("shop.order_shipped", 3)]),
                known
            )
            .as_deref(),
            Some(
                "notifications: 12 preferences name notifications that no longer exist \
                 (shop.order_old)"
            )
        );
        let many: Vec<(String, i64)> = (0..7).map(|n| (format!("old.n{n}"), 1)).collect();
        assert_eq!(
            orphans(many, known).as_deref(),
            Some(
                "notifications: 7 preferences name notifications that no longer exist \
                 (old.n0, old.n1, old.n2, old.n3, old.n4, …)"
            )
        );
    }
}
