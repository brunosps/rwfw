//! The ledger's part of the worker's maintenance and of `/health`
//! (`docs/specs/r22-email.md`, sections 8 and 15).

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use sea_orm::DatabaseConnection;

use super::ledger;
use super::run::TARGET;
use super::transport::budget_name;
use crate::app::AppState;

const BATCH: u32 = 500;
/// The longest a round of the reconciliation or of the prune takes.
const BUDGET: Duration = Duration::from_secs(10);

/// Reconcile the rows whose job ended without the run or the hook, delete the final rows past
/// `mail.keep_days`, and warn while mails are overdue.
pub(crate) async fn maintain(state: &AppState, control: &DatabaseConnection) {
    let Some(mail) = &state.mail.inner else {
        return;
    };
    if !mail.table_seen.load(Ordering::Relaxed) {
        match ledger::table_exists(control).await {
            Ok(true) => mail.table_seen.store(true, Ordering::Relaxed),
            // The boot said it; the enqueue refuses.
            _ => return,
        }
    }
    let started = Instant::now();
    loop {
        match ledger::reconcile(control, state.clock.now(), BATCH).await {
            Ok(changed) => {
                if changed > 0 {
                    tracing::info!(target: TARGET, changed,
                        "mails whose job ended without them were settled");
                }
                if changed < u64::from(BATCH) || started.elapsed() > BUDGET {
                    break;
                }
            }
            Err(error) => {
                tracing::warn!(target: TARGET, "the reconciliation of the mails failed: {error}");
                break;
            }
        }
    }
    let keep = chrono::Duration::days(i64::from(mail.config.keep_days));
    let started = Instant::now();
    loop {
        match ledger::prune(control, state.clock.now() - keep, BATCH).await {
            Ok(deleted) if deleted >= u64::from(BATCH) && started.elapsed() < BUDGET => {}
            Ok(_) => break,
            Err(error) => {
                tracing::warn!(target: TARGET, "the prune of the mails failed: {error}");
                break;
            }
        }
    }
    match ledger::overdue(control, state.clock.now()).await {
        Ok(0) => {}
        Ok(overdue) => {
            let mut paused = Vec::new();
            for name in &mail.config.send_by {
                if mail.transports.budgeted.contains(name)
                    && let Ok(show) = state.budgets.show(&budget_name(name), "").await
                    && (show.paused_until.is_some() || show.probe_until.is_some())
                {
                    paused.push(name.as_str());
                }
            }
            tracing::warn!(target: TARGET, overdue, paused = %paused.join(", "),
                "mails are overdue: due more than 15 minutes ago and not sent \
                 (rwfw mail list --state queued)");
        }
        Err(error) => tracing::warn!(target: TARGET, "could not count the overdue mails: {error}"),
    }
}

/// The `mail` section of `/health`: the transports and the overdue mails.
pub(crate) async fn health(state: &AppState) -> serde_json::Value {
    let Some(mail) = &state.mail.inner else {
        return serde_json::Value::Null;
    };
    let overdue = tokio::time::timeout(
        Duration::from_secs(2),
        ledger::overdue(&state.db, state.clock.now()),
    )
    .await
    .ok()
    .and_then(Result::ok);
    serde_json::json!({
        "transports": mail.config.send_by,
        "overdue": overdue,
    })
}
