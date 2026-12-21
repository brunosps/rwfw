//! The bus: the instances of an app tell each other that something changed on a channel, so a
//! page refreshes, a worker wakes or a cache forgets. The guide is `docs/BUS.md`
//! (`rwfw docs bus`).
//!
//! ```ignore
//! use rwfw_core::bus::{Delivery, Message};
//!
//! // in the request's transaction: it goes out at the commit, and not at all on a rollback
//! state.bus.publish_in(&db, Message::new("orders.42", order.id)).await?;
//!
//! let mut sub = state.bus.subscribe(["orders.42"]).await?;
//! // read the state now; from here on nothing is lost without a gap
//! while let Some(delivery) = sub.recv().await {
//!     match delivery {
//!         Delivery::Message(message) => { /* message.channel(), message.id() */ }
//!         Delivery::Gap(_) => { /* messages may be lost: read the state again */ }
//!         _ => {}
//!     }
//! }
//! ```
//!
//! A message is a hint and the database is the truth: delivery is at most once, a gap says
//! when something may have been lost, and the one who receives reads the state again. Two
//! drivers: Postgres LISTEN/NOTIFY, which reaches every instance, and memory, the one of SQLite,
//! which stays in the process.

mod registry;
#[cfg(feature = "postgres")]
mod wire;

#[cfg(feature = "postgres")]
mod postgres;

use std::fmt::Display;
use std::sync::Arc;
use std::time::Duration;

use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection};

use crate::config::{AppConfig, BusDriver};
use registry::Registry;

pub use registry::Subscription;
#[cfg(feature = "testing")]
pub(crate) use registry::Tap;
pub(crate) use registry::{Freshness, Phase};

/// The prefix of the bus's own channels; a message cannot use it.
pub(crate) const RESERVED_PREFIX: &str = "rwfw.bus.";
/// The channel of the heartbeat's ping.
#[cfg(feature = "postgres")]
pub(crate) const PING_CHANNEL: &str = "rwfw.bus.ping";
/// The channel of the marker of a test's `settle()`.
#[cfg(feature = "testing")]
pub(crate) const SETTLE_CHANNEL: &str = "rwfw.bus.settle";

const MAX_CHANNEL: usize = 200;
const MAX_ID: usize = 200;
const MAX_ORIGIN: usize = 64;
/// How long `subscribe` waits for a bus that is not listening.
const SUBSCRIBE_WAIT: Duration = Duration::from_secs(5);

/// What one instance tells the others: a channel, an id and, optionally, the request that made
/// the change. The channel is a name such as `orders.42`; the id is opaque text the bus does
/// not read. Both are seen by every role of the database: put identifiers in them, never
/// content, personal data or secrets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    channel: String,
    id: String,
    origin: Option<String>,
}

impl Message {
    /// `Message::new("orders.42", order.id)`. The values are checked when the message is
    /// published: the channel is ASCII letters, digits, `.`, `_`, `:` and `-`, 1 to 200 bytes;
    /// the id is up to 200 bytes with no control character, and may be empty.
    pub fn new(channel: impl Into<String>, id: impl Display) -> Self {
        Self {
            channel: channel.into(),
            id: id.to_string(),
            origin: None,
        }
    }

    /// The request that made the change (Turbo's request id), so the tab that made it does not
    /// refresh itself: `[A-Za-z0-9_-]`, 1 to 64 bytes.
    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// Text from outside: escape it before it goes into HTML.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Text from outside, though always `[A-Za-z0-9_-]`: a received message whose origin is not
    /// comes without one.
    pub fn origin(&self) -> Option<&str> {
        self.origin.as_deref()
    }

    /// The checks of a message the app publishes.
    pub(crate) fn check(&self) -> Result<(), BusError> {
        check_channel(&self.channel)?;
        if self.channel.starts_with(RESERVED_PREFIX) {
            return Err(BusError::ReservedChannel(self.channel.clone()));
        }
        if self.id.len() > MAX_ID {
            return Err(BusError::InvalidMessage(format!(
                "bus message id is longer than {MAX_ID} bytes"
            )));
        }
        if self.id.chars().any(char::is_control) {
            return Err(BusError::InvalidMessage(
                "bus message id has a control character".into(),
            ));
        }
        if let Some(origin) = &self.origin
            && !valid_origin(origin)
        {
            return Err(BusError::InvalidMessage(
                "bus message origin is not valid: use ASCII letters, digits, `_` and `-`, 1 to \
                 64 bytes"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// A channel name: ASCII letters, digits, `.`, `_`, `:` and `-`, 1 to 200 bytes.
fn check_channel(channel: &str) -> Result<(), BusError> {
    let ok = !channel.is_empty()
        && channel.len() <= MAX_CHANNEL
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(BusError::InvalidChannel(channel.to_string()))
    }
}

/// An origin: `[A-Za-z0-9_-]`, 1 to 64 bytes. It goes into an attribute of other people's
/// pages, so nothing else passes.
fn valid_origin(origin: &str) -> bool {
    !origin.is_empty()
        && origin.len() <= MAX_ORIGIN
        && origin
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// What a subscription receives.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Delivery {
    Message(Message),
    /// Messages may have been lost since the last delivery: read the state again.
    Gap(Gap),
}

/// Messages may have been lost; [`reason`](Self::reason) says why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    reason: GapReason,
}

impl Gap {
    pub fn reason(&self) -> GapReason {
        self.reason
    }
}

/// Why a [`Gap`] came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GapReason {
    /// The bus listens again, after losing its connection or before it first listened.
    Resumed,
    /// The subscription was full: it holds `bus.buffer` messages, and the next ones were
    /// dropped.
    Overflow,
    /// A test sent it (`TestBus::gap`).
    Injected,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BusError {
    #[error(
        "bus channel `{0}` is not valid: use ASCII letters, digits, `.`, `_`, `:` and `-`, 1 to \
         200 bytes"
    )]
    InvalidChannel(String),
    #[error("bus channel `{0}` is reserved for the bus itself")]
    ReservedChannel(String),
    #[error("{0}")]
    InvalidMessage(String),
    #[error("subscribe needs at least one channel")]
    NoChannels,
    #[error("the bus was closed")]
    Closed,
    #[error(
        "the app's role cannot call pg_notify; run as a database admin: `GRANT EXECUTE ON \
         FUNCTION pg_notify(text, text) TO {0}`"
    )]
    Permission(String),
    #[error("{QUEUE_FULL}")]
    QueueFull,
    #[error(transparent)]
    Database(sea_orm::DbErr),
}

/// What a full queue of notifications means, for the bus's error and for the log of a commit
/// that failed on it.
pub(crate) const QUEUE_FULL: &str = "the Postgres notification queue is full; a session that \
     ran LISTEN is stuck in a transaction or not reading (pg_stat_activity: state 'idle in \
     transaction', or wait_event ClientWrite; the bus's own listener is application_name \
     rwfw_bus)";

/// Postgres's text when a commit finds the queue of notifications full.
pub(crate) fn is_queue_full(message: &str) -> bool {
    message.contains("too many notifications in the NOTIFY queue")
}

/// An app's bus: `state.bus`. Clones share it. See the [module](self).
#[derive(Clone)]
pub struct Bus {
    inner: Arc<Inner>,
}

struct Inner {
    registry: Arc<Registry>,
    driver: Driver,
    /// The app's pool, for `publish`.
    db: DatabaseConnection,
    refresh_jitter: Duration,
}

enum Driver {
    Memory,
    #[cfg(feature = "postgres")]
    Postgres(Arc<postgres::PgDriver>),
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.close();
    }
}

impl Inner {
    fn close(&self) {
        self.registry.close();
        #[cfg(feature = "postgres")]
        if let Driver::Postgres(pg) = &self.driver {
            pg.close();
        }
    }
}

impl std::fmt::Debug for Bus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bus")
            .field("driver", &self.driver_name())
            .field("listening", &self.is_listening())
            .finish_non_exhaustive()
    }
}

impl Bus {
    /// The app's bus, from the `bus:` section and the app's pool: the boot refuses the
    /// combinations that would not work, and checks `bus.listen_url` from end to end.
    pub(crate) async fn start(config: &AppConfig, db: &DatabaseConnection) -> anyhow::Result<Self> {
        let bus = config.bus()?;
        let backend = db.get_database_backend();
        let postgres = backend == DatabaseBackend::Postgres;
        match bus.driver {
            BusDriver::Memory if postgres => anyhow::bail!(
                "bus.driver is `memory`, but the database is Postgres; the memory bus cannot see \
                 when a transaction commits, so subscribers would hear of changes before they \
                 are visible. Use `auto` or `postgres`"
            ),
            BusDriver::Postgres if !postgres => {
                anyhow::bail!(
                    "bus.driver is `postgres`, but the database is SQLite; use `auto` or `memory`"
                )
            }
            _ => {}
        }
        if bus.listen_url.is_some() && !postgres {
            anyhow::bail!("bus.listen_url needs the Postgres driver");
        }
        let refresh_jitter = Duration::from_millis(bus.refresh_jitter_ms);
        if !postgres {
            let registry = Registry::with_history(
                bus.buffer,
                registry::Phase::Listening,
                bus.history_secs,
                bus.history_max,
            );
            return Ok(Self::with(
                registry,
                Driver::Memory,
                db.clone(),
                refresh_jitter,
            ));
        }
        #[cfg(feature = "postgres")]
        {
            let registry = Registry::with_history(
                bus.buffer,
                registry::Phase::Starting,
                bus.history_secs,
                bus.history_max,
            );
            let driver = postgres::PgDriver::new(config, &bus, db).await?;
            Ok(Self::with(
                registry,
                Driver::Postgres(Arc::new(driver)),
                db.clone(),
                refresh_jitter,
            ))
        }
        #[cfg(not(feature = "postgres"))]
        unreachable!("a Postgres database without the `postgres` feature")
    }

    /// A memory bus with no database behind it, for the bus's own tests.
    #[cfg(test)]
    pub(crate) fn memory_for_test(buffer: usize, refresh_jitter: Duration) -> Self {
        let registry = Registry::new(buffer, registry::Phase::Listening);
        Self::with(
            registry,
            Driver::Memory,
            DatabaseConnection::Disconnected,
            refresh_jitter,
        )
    }

    #[cfg(test)]
    pub(crate) fn registry_for_test(&self) -> &Arc<Registry> {
        &self.inner.registry
    }

    fn with(
        registry: Arc<Registry>,
        driver: Driver,
        db: DatabaseConnection,
        refresh_jitter: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                registry,
                driver,
                db,
                refresh_jitter,
            }),
        }
    }

    /// Publish now, on the app's pool, as a statement of its own. Inside a request that writes
    /// through `ScopedDb`, use [`publish_in`](Self::publish_in) with it: `publish` would reach
    /// the other instances before the commit, and they would read the old state.
    pub async fn publish(&self, message: Message) -> Result<(), BusError> {
        self.publish_in(&self.inner.db, message).await
    }

    /// Publish in `conn`'s transaction: the `ScopedDb`, a `Scope::begin` transaction, any
    /// transaction of the app's database, or the pool itself. On Postgres the message goes out
    /// when the transaction commits and not at all when it rolls back; identical messages of
    /// one transaction go out once. On the memory bus (SQLite) it goes out now.
    ///
    /// Inside a transaction, propagate the error with `?`: Postgres has aborted the
    /// transaction already. A full notification queue shows at the commit, not here.
    pub async fn publish_in<C: ConnectionTrait>(
        &self,
        conn: &C,
        message: Message,
    ) -> Result<(), BusError> {
        message.check()?;
        self.send(conn, message).await
    }

    /// [`publish_in`](Self::publish_in) for many messages, in one statement on Postgres.
    pub(crate) async fn publish_many_in<C: ConnectionTrait>(
        &self,
        conn: &C,
        messages: Vec<Message>,
    ) -> Result<(), BusError> {
        for message in &messages {
            message.check()?;
        }
        if messages.is_empty() {
            return Ok(());
        }
        match &self.inner.driver {
            Driver::Memory => {
                let _ = conn;
                for message in messages {
                    self.inner.registry.dispatch(message);
                }
                Ok(())
            }
            #[cfg(feature = "postgres")]
            Driver::Postgres(pg) => pg.notify_many(conn, &messages).await,
        }
    }

    /// Publish without the checks of an app's message: the bus's own channels.
    async fn send<C: ConnectionTrait>(&self, conn: &C, message: Message) -> Result<(), BusError> {
        match &self.inner.driver {
            Driver::Memory => {
                let _ = conn;
                self.inner.registry.dispatch(message);
                Ok(())
            }
            #[cfg(feature = "postgres")]
            Driver::Postgres(pg) => pg.notify(conn, &message).await,
        }
    }

    /// A subscription to `channels`, by exact name. Read the state after this returns: from
    /// then on, a change reaches the subscription, or a [`Gap`] does. When the bus is not
    /// listening (at the start, or while its connection is down), it waits up to 5 s; past
    /// that it returns anyway, and the subscription gets a gap when the bus listens again.
    pub async fn subscribe<I, S>(&self, channels: I) -> Result<Subscription, BusError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut names: Vec<String> = Vec::new();
        for channel in channels {
            let channel = channel.into();
            check_channel(&channel)?;
            if channel.starts_with(RESERVED_PREFIX) {
                return Err(BusError::ReservedChannel(channel));
            }
            if !names.contains(&channel) {
                names.push(channel);
            }
        }
        if names.is_empty() {
            return Err(BusError::NoChannels);
        }
        let subscription = self.inner.registry.register(names)?;
        self.start_listening();
        self.wait_listening(SUBSCRIBE_WAIT).await?;
        subscription.mark_returned();
        Ok(subscription)
    }

    /// Wait until the bus listens, up to `timeout`; `Ok(false)` when it did not.
    async fn wait_listening(&self, timeout: Duration) -> Result<bool, BusError> {
        match self.inner.registry.wait_listening(timeout).await {
            registry::Phase::Listening => Ok(true),
            registry::Phase::Closed => Err(BusError::Closed),
            _ => {
                self.inner.registry.warn_not_listening(timeout);
                Ok(false)
            }
        }
    }

    fn start_listening(&self) {
        #[cfg(feature = "postgres")]
        if let Driver::Postgres(pg) = &self.inner.driver {
            pg.start(&self.inner.registry);
        }
    }

    /// End the bus: every subscription ends (`recv` gives `None`), the listener stops, and
    /// `subscribe` gives [`BusError::Closed`]. Publishing still works. It can be called more
    /// than once. Whoever holds the app's state keeps the bus alive, so dropping the app is
    /// not enough to end it: a test app calls this when it ends, and a graceful shutdown will.
    pub fn close(&self) {
        self.inner.close();
    }

    /// How full the server's notification queue was at the bus's last heartbeat, when the bus
    /// listens on Postgres and the reading is recent: the job queue's breaker.
    pub(crate) fn notification_usage(&self) -> Option<f64> {
        match &self.inner.driver {
            Driver::Memory => None,
            #[cfg(feature = "postgres")]
            Driver::Postgres(pg) => pg.notification_usage(),
        }
    }

    /// The bus was closed: the tasks that live as long as the app stop.
    pub(crate) fn is_closed(&self) -> bool {
        self.inner.registry.phase() == registry::Phase::Closed
    }

    /// True when the bus hears what is published: always on the memory bus; on Postgres, once
    /// its listener has heard its own ping, until it loses its connection.
    pub fn is_listening(&self) -> bool {
        self.inner.registry.phase() == registry::Phase::Listening
    }

    /// Whether a page that knows everything up to `since` (ms of the system clock) missed a
    /// message on `channels`.
    pub(crate) fn freshness<'a>(
        &self,
        channels: impl IntoIterator<Item = &'a str>,
        since: u64,
        now: u64,
    ) -> registry::Freshness {
        self.inner.registry.freshness(channels, since, now)
    }

    /// Since when this instance knows of every message (ms of the system clock).
    pub(crate) fn known_since(&self) -> u64 {
        self.inner.registry.known_since(crate::streams::now_ms())
    }

    /// The subscriptions of this instance to `channel`.
    pub(crate) fn subscribers(&self, channel: &str) -> usize {
        self.inner.registry.subscribers(channel)
    }

    /// Watch the phase of the bus.
    pub(crate) fn watch_phase(&self) -> tokio::sync::watch::Receiver<registry::Phase> {
        self.inner.registry.watch_phase()
    }

    /// The `bus.refresh_jitter_ms`.
    pub(crate) fn refresh_jitter(&self) -> Duration {
        self.inner.refresh_jitter
    }

    /// A random wait of up to `bus.refresh_jitter_ms`, for the refresh a page gets on a gap:
    /// a gap reaches every connection at once, just as the database comes back.
    pub fn refresh_delay(&self) -> Duration {
        let max = self.inner.refresh_jitter.as_millis() as u64;
        if max == 0 {
            return Duration::ZERO;
        }
        let random = u64::from_le_bytes(
            uuid::Uuid::new_v4().as_bytes()[..8]
                .try_into()
                .expect("8 bytes"),
        );
        Duration::from_millis(random % (max + 1))
    }

    fn driver_name(&self) -> &'static str {
        match &self.inner.driver {
            Driver::Memory => "memory",
            #[cfg(feature = "postgres")]
            Driver::Postgres(_) => "postgres",
        }
    }
}

/// What the test harness needs from the bus.
#[cfg(feature = "testing")]
impl Bus {
    /// Record every message from now on, and listen if the bus does not yet.
    pub(crate) async fn tap(&self) -> Result<Arc<Tap>, String> {
        let tap = self.inner.registry.add_tap();
        self.start_listening();
        match self.inner.registry.wait_listening(SUBSCRIBE_WAIT).await {
            registry::Phase::Listening => Ok(tap),
            phase => Err(format!(
                "the bus is not listening after {}s (it is {phase:?})",
                SUBSCRIBE_WAIT.as_secs()
            )),
        }
    }

    /// Publish a marker and wait for it: then everything committed before has arrived.
    pub(crate) async fn settle(&self) -> Result<(), String> {
        match self.inner.registry.wait_listening(SUBSCRIBE_WAIT).await {
            registry::Phase::Listening => {}
            phase => return Err(format!("the bus is not listening (it is {phase:?})")),
        }
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let seen = self.inner.registry.settle_wait(&nonce);
        self.send(&self.inner.db, Message::new(SETTLE_CHANNEL, &nonce))
            .await
            .map_err(|error| format!("could not publish the marker: {error}"))?;
        match tokio::time::timeout(SUBSCRIBE_WAIT, seen).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err("the bus was closed".into()),
            Err(_) => Err(format!(
                "the marker did not come back in {}s (the bus is {})",
                SUBSCRIBE_WAIT.as_secs(),
                if self.is_listening() {
                    "listening"
                } else {
                    "not listening"
                }
            )),
        }
    }

    /// A gap to every subscription.
    pub(crate) fn inject_gap(&self) {
        self.inner.registry.gap_all(GapReason::Injected);
    }

    /// Drop the listener's own pings, so the heartbeat fails (the bus's tests).
    #[doc(hidden)]
    pub fn __drop_own_pings(&self, drop: bool) {
        #[cfg(feature = "postgres")]
        if let Driver::Postgres(pg) = &self.inner.driver {
            pg.drop_own_pings(drop);
        }
        let _ = drop;
    }
}

#[cfg(test)]
mod tests;
