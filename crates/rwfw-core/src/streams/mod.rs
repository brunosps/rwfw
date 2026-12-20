//! Live pages (R23): the channels a page may listen to (`channels.rs` of each module), the
//! signed name `<x-stream>` carries, and the one SSE endpoint `/__rwfw/stream`. The guide is
//! `docs/STREAMS.md`.
//!
//! ```ignore
//! // crates/modules/shop/src/channels.rs
//! pub fn declare(c: &mut Channels) {
//!     c.channel("shop.orders.{id}", order_owner);
//! }
//!
//! // The page:  <x-stream :channel="channel('shop.orders.{id}', id=order.id)" />
//! // The change: state.bus.publish_in(&txn, Message::new(channel!("shop.orders.{id}", id = order.id)?, order.id))
//! ```

pub mod channels;
pub(crate) mod template;
pub(crate) mod token;
mod uses;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub use channels::{Channels, IntoRule, Listen, Rule, RuleFuture, rules};
pub use uses::{__channel, ChannelError, ChannelName, ChannelUse, channel_uses};

use crate::config::{AppConfig, Role, StreamsConfig};
use channels::ChannelTable;

/// Now, in milliseconds of the system clock: what the streams count in, whatever the app's
/// `Clock` says. A data route gives it with its answer, so its client's `since` comes from the
/// server.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// When a request arrived, stamped by the outermost layer: the `t` of the tokens its page
/// signs, before any extractor read the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Arrival(pub(crate) u64);

impl Arrival {
    pub(crate) fn now() -> Self {
        Self(now_ms())
    }
}

/// The streams of the app: its channels, its key, its config.
#[derive(Clone)]
pub struct Streams {
    inner: Arc<Inner>,
}

struct Inner {
    table: ChannelTable,
    key: Option<[u8; 32]>,
    config: StreamsConfig,
}

impl Streams {
    pub(crate) fn new(table: ChannelTable, key: Option<[u8; 32]>, config: StreamsConfig) -> Self {
        Self {
            inner: Arc::new(Inner { table, key, config }),
        }
    }

    pub(crate) fn table(&self) -> &ChannelTable {
        &self.inner.table
    }

    pub(crate) fn key(&self) -> Option<&[u8; 32]> {
        self.inner.key.as_ref()
    }

    /// The `streams:` section.
    pub fn config(&self) -> &StreamsConfig {
        &self.inner.config
    }

    /// Whether some page may listen: the endpoint is mounted.
    pub fn serves_pages(&self) -> bool {
        self.inner.table.has_listenable()
    }
}

/// The base of the streams' key, as the boot finds it (`docs/STREAMS.md`, "The key"):
///
/// - the app's secret;
/// - the key `RwfwApp::streams_key` gave (the desktop's, random per run);
/// - in a declared development or test, one derived from the folder;
/// - with no environment declared, a random one, with a warning;
/// - else, with a channel a page may listen to and a role that serves HTTP, the boot stops.
pub(crate) fn resolve_key(
    config: &AppConfig,
    table: &ChannelTable,
    role: Role,
    given: Option<&[u8]>,
) -> anyhow::Result<Option<[u8; 32]>> {
    if !table.has_listenable() {
        return Ok(None);
    }
    let env = config.env();
    let base: Vec<u8> = if let Some(secret) = config.secret_key() {
        secret
    } else if let Some(given) = given {
        given.to_vec()
    } else if config.is_env_declared() && (config.is_development() || env == "test") {
        let root = std::env::current_dir()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "rwfw-development".to_string());
        use sha2::Digest;
        sha2::Sha256::digest(format!("rwfw-streams:{root}").as_bytes()).to_vec()
    } else if !config.is_env_declared() {
        tracing::warn!(
            target: "rwfw::streams",
            "RWFW_SECRET_KEY is unset and no environment is declared: the streams sign with a \
             key of this process, so each restart makes the open pages refresh once, and more \
             than one instance needs the secret"
        );
        uuid::Uuid::new_v4()
            .as_bytes()
            .iter()
            .chain(uuid::Uuid::new_v4().as_bytes())
            .copied()
            .collect()
    } else if role.serves_http() {
        let modules = table.listenable_modules();
        let module = modules.first().copied().unwrap_or("app");
        anyhow::bail!(
            "streams: RWFW_SECRET_KEY is required when env is {env} and module `{module}` \
             declares channels"
        );
    } else {
        // A worker signs no page.
        return Ok(None);
    };
    Ok(Some(token::subkey(&base, &env)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(rule: Rule) -> ChannelTable {
        let mut channels = Channels::new();
        channels.module = "shop".into();
        channels.channel("shop.orders.{id}", rule);
        ChannelTable::build(channels).unwrap()
    }

    fn config(pairs: &[(&str, &str)]) -> AppConfig {
        let mut config = AppConfig::for_test("sqlite::memory:")
            .unwrap()
            .outside_the_harness();
        for (key, value) in pairs {
            config = config.with_override(key, *value).unwrap();
        }
        config
    }

    #[test]
    fn production_without_a_secret_stops_the_boot() {
        let error = resolve_key(
            &config(&[("env", "production")]),
            &table(rules::anyone),
            Role::All,
            None,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "streams: RWFW_SECRET_KEY is required when env is production and module `shop` \
             declares channels"
        );
        // Staging too.
        assert!(
            resolve_key(
                &config(&[("env", "staging")]),
                &table(rules::anyone),
                Role::Web,
                None
            )
            .is_err()
        );
        // A worker signs nothing; only `nobody` channels need no key.
        assert_eq!(
            resolve_key(
                &config(&[("env", "production")]),
                &table(rules::anyone),
                Role::Worker,
                None
            )
            .unwrap(),
            None
        );
        assert_eq!(
            resolve_key(
                &config(&[("env", "production")]),
                &table(rules::nobody),
                Role::All,
                None
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn the_key_comes_from_the_secret_with_the_env() {
        let production = resolve_key(
            &config(&[("env", "production"), ("secret_key", "s3cret")]),
            &table(rules::anyone),
            Role::All,
            None,
        )
        .unwrap()
        .unwrap();
        let staging = resolve_key(
            &config(&[("env", "staging"), ("secret_key", "s3cret")]),
            &table(rules::anyone),
            Role::All,
            None,
        )
        .unwrap()
        .unwrap();
        assert_ne!(production, staging);
        assert_eq!(production, token::subkey(b"s3cret", "production"));
        let test = resolve_key(
            &config(&[("env", "test")]),
            &table(rules::anyone),
            Role::All,
            None,
        )
        .unwrap()
        .unwrap();
        let again = resolve_key(
            &config(&[("env", "test")]),
            &table(rules::anyone),
            Role::All,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(test, again);
        let given = resolve_key(
            &config(&[("env", "production")]),
            &table(rules::anyone),
            Role::All,
            Some(b"desktop"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(given, token::subkey(b"desktop", "production"));
    }
}
