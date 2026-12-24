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
pub mod data;
pub(crate) mod endpoint;
pub(crate) mod machine;
pub(crate) mod presence;
pub(crate) mod registry;
pub mod socket;
pub(crate) mod sse;
pub(crate) mod template;
pub(crate) mod token;
mod uses;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sea_orm::{ConnectionTrait, DbErr};

pub use channels::{CanOn, Channels, IntoRule, Listen, Rule, RuleFuture, rules};
pub use data::{Data, RecheckMissing, RecheckSet};
pub use socket::{Call, CallPresence, Fresh, Socket, SocketStream, Taken};
pub use uses::{__channel, ChannelError, ChannelName, ChannelUse, channel_uses};

use crate::bus::{Bus, BusError, Message};
use crate::config::{AppConfig, MaxTotal, Role, StreamsConfig};
use channels::ChannelTable;

/// Published by mod-auth's logout with the user's id: the live pages of that session stop, the
/// person's other sessions stay.
pub const SIGNED_OUT: &str = "auth.signed_out";
/// Published by mod-auth when an account's credentials change, with the user's id.
pub const SESSIONS_REVOKED: &str = "auth.sessions_revoked";
/// The notice of [`recheck_user`], [`recheck_all`] and [`recheck_key`].
pub const RECHECK: &str = "rwfw.streams.recheck";

/// A random number from `low` to `high`, both included.
pub(crate) fn random_ms(low: u64, high: u64) -> u64 {
    if high <= low {
        return low;
    }
    let random = u64::from_le_bytes(
        uuid::Uuid::new_v4().as_bytes()[..8]
            .try_into()
            .expect("8 bytes"),
    );
    low + random % (high - low + 1)
}

/// The open streams of `user` check their session and rules again within 2 s: call it in the
/// transaction that changed the user's access (a role taken away, a membership ended). It
/// publishes on `db`, so the notice goes out with the commit.
pub async fn recheck_user<C: ConnectionTrait>(
    bus: &Bus,
    db: &C,
    user: uuid::Uuid,
) -> Result<(), BusError> {
    bus.publish_in(db, Message::new(RECHECK, user)).await
}

/// Every open stream checks again: a permission left a role, which changes the access of
/// everyone who has it. The checks spread over up to 30 s.
pub async fn recheck_all<C: ConnectionTrait>(bus: &Bus, db: &C) -> Result<(), BusError> {
    bus.publish_in(db, Message::new(RECHECK, "*")).await
}

/// The data streams opened with `.key(key)` check again (`docs/STREAMS.md`, "Outside the
/// browser").
pub async fn recheck_key<C: ConnectionTrait>(bus: &Bus, db: &C, key: &str) -> Result<(), BusError> {
    bus.publish_in(db, Message::new(RECHECK, format!("key:{key}")))
        .await
}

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
    registry: Arc<registry::Registry>,
    /// The presence of this instance; its id is the instance's.
    presence: presence::Presence,
}

impl Streams {
    pub(crate) fn new(
        table: ChannelTable,
        key: Option<[u8; 32]>,
        config: StreamsConfig,
        clock: crate::clock::Clock,
        harness: bool,
    ) -> Self {
        // `auto` reads the open files at boot when the app declares a channel, any rule, and
        // else at the first slot (a socket with calls only), so a process that opens no stream
        // keeps its limit.
        let total = match config.max_total {
            MaxTotal::Fixed(total) => registry::Total::Fixed(total as usize),
            MaxTotal::Auto if !table.is_empty() => registry::Total::Fixed(auto_total()),
            MaxTotal::Auto => registry::Total::Auto,
        };
        let registry = registry::Registry::new(
            registry::Ceilings {
                per_user: config.max_per_user as usize,
                per_ip: config.max_per_ip as usize,
                per_key: config.socket_max_per_key as usize,
                total,
            },
            Duration::from_secs(config.recheck_secs),
            config.socket_calls_in_flight as usize,
        );
        let presence = presence::Presence::new(&config, clock, harness);
        Self {
            inner: Arc::new(Inner {
                table,
                key,
                config,
                registry,
                presence,
            }),
        }
    }

    pub(crate) fn registry(&self) -> &Arc<registry::Registry> {
        &self.inner.registry
    }

    /// What `/health` shows: the open streams, the refreshes a second over the last minute and
    /// since when the bus of this instance knows of every message.
    pub(crate) fn health(&self, bus: &Bus) -> serde_json::Value {
        serde_json::json!({
            "open": self.inner.registry.open(),
            "sockets": self.inner.registry.sockets(),
            "refreshes_per_second": self.inner.registry.refreshes_per_second(),
            "known_since": bus.known_since(),
            "presence": self.inner.presence.health(),
        })
    }

    /// This process's id among the instances.
    pub(crate) fn instance(&self) -> uuid::Uuid {
        self.inner.presence.instance()
    }

    pub(crate) fn presence(&self) -> &presence::Presence {
        &self.inner.presence
    }

    /// Whether `key` is online: a connection with `.presence` keeps it, or one that closed
    /// less than `streams.presence_grace_secs` ago (a reconnection does not blink). Not an
    /// ack: a dead connection the sign of life has not caught yet still counts. `db` is the
    /// pool, a `ScopedDb` or a transaction.
    pub async fn online<C: ConnectionTrait + ?Sized>(
        &self,
        db: &C,
        key: &str,
    ) -> Result<bool, DbErr> {
        self.inner.presence.has(db, key, false).await
    }

    /// Whether `key` has a connection that is not closing: for "delivered". Not an ack either.
    pub async fn connected<C: ConnectionTrait + ?Sized>(
        &self,
        db: &C,
        key: &str,
    ) -> Result<bool, DbErr> {
        self.inner.presence.has(db, key, true).await
    }

    /// The keys of `keys` that are [`online`](Self::online), in one query.
    pub async fn online_keys<C, I, S>(&self, db: &C, keys: I) -> Result<HashSet<String>, DbErr>
    where
        C: ConnectionTrait + ?Sized,
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let keys: Vec<String> = keys.into_iter().map(Into::into).collect();
        self.inner.presence.online_keys(db, &keys).await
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

/// `streams.max_total: auto`: 80% of the open files.
pub(crate) fn auto_total() -> usize {
    (open_files() / 10 * 8).max(1)
}

/// The open files this process may have: the soft limit, raised to the hard one first (Unix),
/// since every stream holds a socket. 10 000 where the limit cannot be read.
fn open_files() -> usize {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit and setrlimit write and read the struct passed, nothing else.
        unsafe {
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                return 10_000;
            }
            if limit.rlim_cur < limit.rlim_max {
                let raised = libc::rlimit {
                    rlim_cur: limit.rlim_max,
                    rlim_max: limit.rlim_max,
                };
                if libc::setrlimit(libc::RLIMIT_NOFILE, &raised) == 0 {
                    limit = raised;
                }
            }
        }
        usize::try_from(limit.rlim_cur)
            .unwrap_or(usize::MAX)
            .min(10_000_000)
    }
    #[cfg(not(unix))]
    {
        10_000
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
) -> anyhow::Result<Option<[u8; 32]>> {
    if !table.has_listenable() {
        return Ok(None);
    }
    let env = config.env();
    let base: Vec<u8> = if let Some(secret) = config.secret_key() {
        secret
    } else if let Some(given) = config.streams_key() {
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
    fn an_app_of_nobody_channels_holds_more_than_one_stream() {
        // `auto` was 1 when no page could listen: the second data stream got `full`.
        let streams = Streams::new(
            table(rules::nobody),
            None,
            StreamsConfig::default(),
            crate::clock::Clock::current(),
            true,
        );
        let registry = streams.registry();
        let first = registry.reserve(
            registry::Bucket::Ip("1.1.1.1".into()),
            None,
            None,
            Some("device:1".into()),
        );
        let second = registry.reserve(
            registry::Bucket::Ip("2.2.2.2".into()),
            None,
            None,
            Some("device:2".into()),
        );
        assert!(first.is_some() && second.is_some());
        assert_eq!(registry.open(), 2);
        // No channel at all: `auto` is read at the first slot.
        let empty = ChannelTable::build(Channels::new()).unwrap();
        let streams = Streams::new(
            empty,
            None,
            StreamsConfig::default(),
            crate::clock::Clock::current(),
            true,
        );
        let registry = streams.registry();
        let slots: Vec<_> = (0..3)
            .map(|n| {
                registry.reserve(
                    registry::Bucket::Ip(format!("10.0.0.{n}")),
                    None,
                    None,
                    None,
                )
            })
            .collect();
        assert!(slots.iter().all(Option::is_some));
    }

    #[test]
    fn production_without_a_secret_stops_the_boot() {
        let error = resolve_key(
            &config(&[("env", "production")]),
            &table(rules::anyone),
            Role::All,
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
            )
            .is_err()
        );
        // A worker signs nothing; only `nobody` channels need no key.
        assert_eq!(
            resolve_key(
                &config(&[("env", "production")]),
                &table(rules::anyone),
                Role::Worker,
            )
            .unwrap(),
            None
        );
        assert_eq!(
            resolve_key(
                &config(&[("env", "production")]),
                &table(rules::nobody),
                Role::All,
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
        )
        .unwrap()
        .unwrap();
        let staging = resolve_key(
            &config(&[("env", "staging"), ("secret_key", "s3cret")]),
            &table(rules::anyone),
            Role::All,
        )
        .unwrap()
        .unwrap();
        assert_ne!(production, staging);
        assert_eq!(production, token::subkey(b"s3cret", "production"));
        let test = resolve_key(
            &config(&[("env", "test")]),
            &table(rules::anyone),
            Role::All,
        )
        .unwrap()
        .unwrap();
        let again = resolve_key(
            &config(&[("env", "test")]),
            &table(rules::anyone),
            Role::All,
        )
        .unwrap()
        .unwrap();
        assert_eq!(test, again);
        // The desktop's key of the run: production without a secret boots, and each run signs
        // with another key.
        let desktop = |_| {
            resolve_key(
                &config(&[("env", "production")]).with_random_streams_key(),
                &table(rules::anyone),
                Role::All,
            )
            .unwrap()
            .unwrap()
        };
        assert_ne!(desktop(1), desktop(2));
    }
}
