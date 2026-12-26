//! `/demo/notifications`: the session user's switches, one per notification and channel, from
//! `state.notify.preferences` (docs/NOTIFICATIONS.md). The user comes from the session, never
//! from the form.

use axum::Form;
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::i18n::{self, Locale};
use rwfw_core::notifications::Origin;
use rwfw_core::scope::ScopedDb;
use rwfw_core::view::View;
use rwfw_macros::route;
use serde::Deserialize;

/// What the screen says of a notification: the app's labels, not the framework's.
fn label(locale: &Locale, notification: &str) -> String {
    match notification {
        "demo.export_ready" => locale.t(i18n::key!("demo.notifications.export_ready")),
        "demo.review_keys" => locale.t(i18n::key!("demo.notifications.review_keys")),
        other => other.to_string(),
    }
}

fn channel_label(locale: &Locale, channel: &str) -> String {
    match channel {
        "database" => locale.t(i18n::key!("demo.notifications.channel_bell")),
        "mail" => locale.t(i18n::key!("demo.notifications.channel_mail")),
        other => other.to_string(),
    }
}

/// `GET /demo/notifications`.
pub async fn show(
    State(state): State<AppState>,
    v: View,
    db: ScopedDb,
    user: CurrentUser,
    locale: Locale,
) -> Result<Response, AppError> {
    let preferences = state.notify.preferences(&db, user.id).await?;
    let mut notifications: Vec<serde_json::Value> = Vec::new();
    for entry in state.notify.catalog() {
        let switches: Vec<serde_json::Value> = preferences
            .iter()
            .filter(|preference| preference.notification == entry.name)
            .map(|preference| {
                serde_json::json!({
                    "channel": preference.channel,
                    "label": channel_label(&locale, preference.channel),
                    "enabled": preference.enabled,
                    "locked": preference.locked,
                    "from_all": preference.origin == Origin::All,
                })
            })
            .collect();
        notifications.push(serde_json::json!({
            "name": entry.name,
            "label": label(&locale, entry.name),
            "mandatory": entry.mandatory,
            "switches": switches,
        }));
    }
    Ok(v.render(
        "demo/notifications",
        serde_json::json!({ "notifications": notifications }),
    )
    .into_response())
}

/// One switch, turned.
#[derive(Debug, Deserialize)]
pub struct Switch {
    notification: String,
    channel: String,
    enabled: bool,
}

/// `POST /demo/notifications`: turn one switch, for the session's user. A name or a channel
/// outside the catalog, or a mandatory notification, is a 400.
pub async fn set(
    State(state): State<AppState>,
    db: ScopedDb,
    user: CurrentUser,
    Form(switch): Form<Switch>,
) -> Result<Redirect, AppError> {
    state
        .notify
        .set_preference(
            &db,
            user.id,
            &switch.notification,
            &switch.channel,
            switch.enabled,
        )
        .await?;
    Ok(Redirect::to(&route!("/demo/notifications")))
}
