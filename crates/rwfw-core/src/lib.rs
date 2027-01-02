// `sql!` and the other `rwfw-macros` expansions name `::rwfw_core`, also inside this crate.
extern crate self as rwfw_core;

pub mod api_tokens;
pub mod app;
pub mod assets;
pub mod auth;
pub mod authz;
pub mod budget;
pub mod bus;
pub mod cache;
pub mod client_ip;
pub mod clock;
pub mod command;
pub mod config;
pub mod csrf;
pub mod db;
pub(crate) mod db_errors;
pub mod dev_reload;
pub mod error;
pub mod events;
pub mod features;
pub mod flash;
pub mod forms;
pub mod health;
pub mod i18n;
pub mod input;
pub mod jobs;
pub mod limits;
pub mod logging;
pub mod mail;
pub mod method_override;
pub mod migration;
pub mod module;
pub mod notifications;
pub mod pagination;
pub mod precognition;
pub mod process;
pub mod reactive;
pub mod repository;
pub mod routes;
pub mod schedule;
pub mod scope;
pub mod seal;
pub mod security;
pub(crate) mod services;
pub mod sql;
pub mod storage;
pub mod streams;
#[cfg(feature = "testing")]
pub mod testing;
pub mod trace;
pub mod use_case;
pub mod validation;
pub mod view;

/// Raw SQL whose captured variables go as bind parameters: `sql!("SELECT .. WHERE id = {id}")`.
/// It returns a [`sql::Sql`]; the guide is `docs/SQL.md`.
pub use rwfw_macros::sql;

/// The name of a declared channel, checked at compile time and at boot:
/// `channel!("shop.orders.{id}", id = order.id)?`. It returns a
/// `Result<`[`streams::ChannelName`]`, `[`streams::ChannelError`]`>`; the guide is
/// `docs/STREAMS.md`.
pub use rwfw_macros::channel;

/// A listener of the transaction: `#[listener(name = "shop.record_shipment")]` on an
/// `async fn(event: &OrderShipped, ctx: &EventContext<'_>)`, run by `state.dispatch(..)`; the
/// guide is `docs/EVENTS.md`.
pub use rwfw_macros::listener;

/// A notification: `#[notification(name = "shop.order_shipped")]` on its `impl Notification`, sent
/// with `state.notify.send_in(..)`; the guide is `docs/NOTIFICATIONS.md`.
pub use rwfw_macros::notification;

/// Not public API: what the `rwfw-macros` expansions name.
#[doc(hidden)]
pub mod __private {
    pub use axum;
    pub use inventory;
}

pub mod prelude {
    pub use crate::app::{AppContext, AppState};
    pub use crate::auth::CurrentUser;
    pub use crate::error::AppError;
    pub use crate::migration::Migration;
    pub use crate::module::{Module, ModuleRegistration, NavItem};
    pub use crate::scope::ScopedDb;
    pub use crate::sql;
    pub use crate::use_case::UseCase;
    pub use crate::view::shared::FlashData;
    pub use crate::view::{RedirectExt, View};
    pub use axum::extract::{Form, Path, Query, State};
    pub use axum::response::{IntoResponse, Redirect};
    pub use serde_json::json;
}
