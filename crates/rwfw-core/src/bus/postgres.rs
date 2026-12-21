//! The Postgres driver: one LISTEN per app on `bus.channel`, the logical channel inside the
//! payload ([`super::wire`]).
//!
//! The listener has a pool of its own, of one connection, made with the options of the app's
//! pool (so it acts as the runtime role), or with `bus.listen_url`. It opens on the first
//! subscription. Two tasks run it:
//! - the reader loops on `try_recv` and never runs SQL on the listener's connection after the
//!   LISTEN;
//! - the supervisor builds the listener, sends the heartbeat's ping through the app's pool and
//!   watches its deadline. When the deadline passes it aborts the reader, and the interrupted
//!   `PgListener` is thrown away whole, never reused.
//!
//! The bus listens once its ping came back: that proves the whole way, from what the app
//! publishes to the listener. Every entry into listening is a gap for the subscriptions
//! ([`Registry::set_phase`]).

use std::panic::AssertUnwindSafe;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sea_orm::sqlx::postgres::{
    PgConnectOptions, PgConnection, PgListener, PgNotification, PgPool, PgPoolOptions,
};
use sea_orm::sqlx::{self, Executor};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, RuntimeErr, Statement};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::registry::{Phase, Registry};
use super::{BusError, Message, PING_CHANNEL, is_queue_full, wire};
use crate::config::{AppConfig, BusConfig};

const TARGET: &str = "rwfw::bus";
/// The first wait before a new listener, doubled up to [`BACKOFF_MAX`].
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// How long a listener that never heard its own ping waits before the next one.
const DEAF_RETRY: Duration = Duration::from_secs(600);
/// The ping's pace while the listener starts, until one comes back.
const STARTING_PING: Duration = Duration::from_secs(1);
/// How long the boot's probe of `bus.listen_url` waits.
const PROBE_WAIT: Duration = Duration::from_secs(5);
/// Rounds of the heartbeat skipped in a row before a warning.
const SKIPS_WARN: u32 = 3;
/// The share of the server's notification queue that gives a warning.
const QUEUE_WARN: f64 = 0.5;
/// The connection's name in `pg_stat_activity`.
const APPLICATION_NAME: &str = "rwfw_bus";

pub(crate) struct PgDriver {
    shared: Arc<Shared>,
    started: AtomicBool,
}

/// What the two tasks and the publish share. It holds no reference to the bus.
struct Shared {
    /// `bus.channel`: the one Postgres channel of the app.
    pg_channel: String,
    heartbeat: Duration,
    /// The listener's connection: the app's pool's options, or `bus.listen_url`.
    listen_options: PgConnectOptions,
    /// The app's pool, for the ping.
    app_db: DatabaseConnection,
    /// The role the app acts as, for the message of a refused `pg_notify`.
    role: String,
    /// This bus, in the ids of its pings.
    instance: String,
    seq: AtomicU64,
    /// The highest number of this bus's pings that the listener heard.
    heard: watch::Sender<u64>,
    closed: watch::Sender<bool>,
    /// A test's hook: the listener does not hear its own pings.
    drop_own_pings: AtomicBool,
    /// When the last warning about an invalid payload went out (one a minute at most).
    invalid_warned: Mutex<Option<Instant>>,
    /// How full the server's notification queue was at the last ping (`f64` bits), and when:
    /// the job queue's breaker reads it.
    usage: Mutex<Option<(f64, Instant)>>,
}

impl PgDriver {
    /// How full the server's notification queue was at the last ping, from 0 to 1, if that
    /// ping is recent (two heartbeats).
    pub(crate) fn notification_usage(&self) -> Option<f64> {
        let usage = *self
            .shared
            .usage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        usage
            .filter(|(_, at)| at.elapsed() < self.shared.heartbeat * 2)
            .map(|(usage, _)| usage)
    }

    /// The driver of `db`, the app's pool. With `bus.listen_url`, the probe runs now: the only
    /// connection the bus opens at the boot.
    pub(crate) async fn new(
        config: &AppConfig,
        bus: &BusConfig,
        db: &DatabaseConnection,
    ) -> anyhow::Result<Self> {
        let app_options = (*db.get_postgres_connection_pool().connect_options()).clone();
        let runtime_role = crate::scope::role::runtime_role(config)?;
        let role = runtime_role
            .clone()
            .unwrap_or_else(|| app_options.get_username().to_string());
        let listen_options = match &bus.listen_url {
            Some(url) => {
                let url = match &runtime_role {
                    Some(role) => crate::db::with_role(url, role),
                    None => url.clone(),
                };
                PgConnectOptions::from_str(&url)
                    .map_err(|error| anyhow::anyhow!("bus.listen_url is not valid: {error}"))?
            }
            None => app_options.clone(),
        }
        .application_name(APPLICATION_NAME);
        let shared = Arc::new(Shared {
            pg_channel: bus.channel.clone(),
            heartbeat: Duration::from_secs(bus.heartbeat_secs),
            listen_options,
            app_db: db.clone(),
            role,
            instance: uuid::Uuid::new_v4().simple().to_string(),
            seq: AtomicU64::new(0),
            heard: watch::Sender::new(0),
            closed: watch::Sender::new(false),
            drop_own_pings: AtomicBool::new(false),
            invalid_warned: Mutex::new(None),
            usage: Mutex::new(None),
        });
        if bus.listen_url.is_some() {
            probe(&shared, &app_options).await?;
        }
        Ok(Self {
            shared,
            started: AtomicBool::new(false),
        })
    }

    /// `SELECT pg_notify($1, $2)` on `conn`, with the values bound.
    pub(crate) async fn notify<C: ConnectionTrait>(
        &self,
        conn: &C,
        message: &Message,
    ) -> Result<(), BusError> {
        let payload = wire::encode(message)?;
        conn.execute(notify_statement(&self.shared.pg_channel, payload))
            .await
            .map(drop)
            .map_err(|error| self.shared.error(error))
    }

    /// Many notices in one statement: `pg_notify` over the payloads.
    pub(crate) async fn notify_many<C: ConnectionTrait>(
        &self,
        conn: &C,
        messages: &[Message],
    ) -> Result<(), BusError> {
        let mut values: Vec<sea_orm::Value> = vec![self.shared.pg_channel.clone().into()];
        let mut rows = Vec::with_capacity(messages.len());
        for message in messages {
            values.push(wire::encode(message)?.into());
            rows.push(format!("(${})", values.len()));
        }
        let sql = format!(
            "SELECT pg_notify($1, v.p) FROM (VALUES {}) AS v (p)",
            rows.join(", ")
        );
        conn.execute(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await
        .map(drop)
        .map_err(|error| self.shared.error(error))
    }

    /// Open the listener and its tasks, the first time.
    pub(crate) fn start(&self, registry: &Arc<Registry>) {
        if *self.shared.closed.borrow() || self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let supervisor = Supervisor {
            shared: self.shared.clone(),
            registry: registry.clone(),
            backoff: BACKOFF_MIN,
            warned: false,
        };
        tokio::spawn(supervisor.run());
    }

    /// End the tasks: the reader is aborted and the listener's pool closed.
    pub(crate) fn close(&self) {
        self.shared.closed.send_replace(true);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn drop_own_pings(&self, drop: bool) {
        self.shared.drop_own_pings.store(drop, Ordering::SeqCst);
    }
}

fn notify_statement(channel: &str, payload: String) -> Statement {
    Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT pg_notify($1, $2)",
        [channel.into(), payload.into()],
    )
}

impl Shared {
    fn error(&self, error: DbErr) -> BusError {
        let message = error.to_string();
        if message.contains("permission denied for function pg_notify") {
            BusError::Permission(self.role.clone())
        } else if is_queue_full(&message) {
            BusError::QueueFull
        } else {
            BusError::Database(error)
        }
    }

    /// One notification from the reader: the bus's own channels first, then the map.
    fn receive(&self, registry: &Registry, notification: &PgNotification) {
        // `payload()` panics on bytes that are not UTF-8, which a `SQL_ASCII` database lets a
        // trigger send: the notification is dropped, the reader goes on.
        let decoded = std::panic::catch_unwind(AssertUnwindSafe(|| {
            (notification.channel() == self.pg_channel)
                .then(|| wire::decode(notification.payload()))
        }));
        match decoded {
            Err(panic) => {
                let reason = panic
                    .downcast_ref::<&str>()
                    .map(|text| text.to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "a panic".into());
                tracing::warn!(target: TARGET, "a bus message could not be decoded and was dropped: {reason}");
            }
            Ok(None) => {}
            Ok(Some(Err(invalid))) => self.warn_invalid(invalid),
            Ok(Some(Ok(message))) if message.channel() == PING_CHANNEL => {
                self.ping_heard(message.id())
            }
            Ok(Some(Ok(message))) => registry.dispatch(message),
        }
    }

    /// A ping came back: this bus's own (`instance:seq`) counts, another instance's is dropped.
    fn ping_heard(&self, id: &str) {
        let Some((instance, seq)) = id.rsplit_once(':') else {
            return;
        };
        if instance != self.instance || self.drop_own_pings.load(Ordering::SeqCst) {
            return;
        }
        let Ok(seq) = seq.parse::<u64>() else {
            return;
        };
        self.heard.send_if_modified(|last| {
            let newer = seq > *last;
            if newer {
                *last = seq;
            }
            newer
        });
    }

    fn warn_invalid(&self, invalid: wire::Invalid) {
        let mut last = self
            .invalid_warned
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|at| at.elapsed() < Duration::from_secs(60)) {
            return;
        }
        *last = Some(Instant::now());
        match invalid {
            wire::Invalid::NotJson => tracing::warn!(
                target: TARGET,
                "ignored a message on `{}` that is not a bus payload (a JSON object with `c`)",
                self.pg_channel
            ),
            wire::Invalid::Channel(channel) => tracing::warn!(
                target: TARGET,
                "ignored a message on `{}` with an invalid channel `{channel}`",
                self.pg_channel
            ),
        }
    }
}

/// What the reader tells the supervisor.
enum Event {
    /// `try_recv` gave `Ok(None)`: sqlx reconnected and ran the LISTEN again. What committed
    /// in between is lost.
    Reconnected,
    /// `try_recv` failed: the listener is dead.
    Failed(sqlx::Error),
}

/// How a listener ended.
enum End {
    /// `close()`, or the bus was dropped.
    Closed,
    /// The database does not exist any more (SQLSTATE 3D000): the bus closes.
    Gone,
    /// It failed: a new one after the backoff.
    Failed,
    /// It never heard its own ping.
    Deaf,
}

/// The outcome of a heartbeat's ping.
enum Ping {
    Sent(u64),
    /// No connection of the app's pool in time, or an error: the round is skipped.
    Skipped,
    Closed,
    Gone,
}

struct Supervisor {
    shared: Arc<Shared>,
    registry: Arc<Registry>,
    backoff: Duration,
    /// The warning of this outage went out.
    warned: bool,
}

impl Supervisor {
    async fn run(mut self) {
        loop {
            if *self.shared.closed.borrow() {
                return;
            }
            let opened = tokio::select! {
                _ = until_closed(self.shared.closed.subscribe()) => return,
                opened = open(&self.shared) => opened,
            };
            let end = match opened {
                Ok((pool, listener)) => self.listen(pool, listener).await,
                Err(error) if is_gone(&error) => End::Gone,
                Err(error) => {
                    self.warn_outage(&format!("the bus listener could not connect: {error}"));
                    End::Failed
                }
            };
            let wait = match end {
                End::Closed => return,
                End::Gone => {
                    self.registry.close();
                    return;
                }
                End::Failed => {
                    self.registry.set_phase(Phase::Out);
                    let wait = self.backoff;
                    self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
                    wait
                }
                End::Deaf => {
                    self.registry.set_phase(Phase::Out);
                    tracing::error!(
                        target: TARGET,
                        "the bus listener did not hear its own ping: it may sit behind a \
                         transaction-mode pooler, where LISTEN breaks other clients' connections; \
                         set bus.listen_url to the primary (docs/BUS.md). Retrying in 10 minutes"
                    );
                    self.warned = true;
                    self.backoff = BACKOFF_MIN;
                    DEAF_RETRY
                }
            };
            tokio::select! {
                _ = until_closed(self.shared.closed.subscribe()) => return,
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// The warning of an outage: once, until the bus listens again.
    fn warn_outage(&mut self, message: &str) {
        if !self.warned {
            self.warned = true;
            tracing::warn!(target: TARGET, "{message}");
        }
    }

    /// Run one listener until it ends: the reader in a task of its own, the heartbeat here.
    async fn listen(&mut self, pool: PgPool, listener: PgListener) -> End {
        let (events_tx, mut events) = mpsc::unbounded_channel();
        let reader = tokio::spawn(read(
            listener,
            self.shared.clone(),
            self.registry.clone(),
            events_tx,
        ));
        let end = self.watch(&mut events).await;
        reader.abort();
        let _ = reader.await;
        // The aborted listener runs UNLISTEN and gives its connection back; then the pool
        // closes it. A connection that hangs does not hold the supervisor.
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), pool.close()).await;
        });
        end
    }

    /// The heartbeat of one listener: ping, deadline and the reader's events.
    async fn watch(&mut self, events: &mut mpsc::UnboundedReceiver<Event>) -> End {
        let heartbeat = self.shared.heartbeat;
        let mut heard = self.shared.heard.subscribe();
        // Listening (the ping came back since the listener opened or sqlx reconnected).
        let mut listening = false;
        // This listener heard its own ping at least once.
        let mut ever_heard = false;
        // The first ping not back yet, and when it is late.
        let mut pending: Option<(u64, Instant)> = None;
        let mut next_ping = Instant::now();
        let mut skips = 0u32;
        loop {
            let wake = pending.map_or(next_ping, |(_, deadline)| deadline.min(next_ping));
            tokio::select! {
                biased;
                _ = until_closed(self.shared.closed.subscribe()) => return End::Closed,
                event = events.recv() => match event {
                    Some(Event::Reconnected) => {
                        self.warn_outage(
                            "the bus listener lost its connection; subscribers get a gap when it \
                             listens again",
                        );
                        self.registry.set_phase(Phase::Starting);
                        listening = false;
                        next_ping = Instant::now();
                    }
                    Some(Event::Failed(error)) => {
                        if is_gone(&error) {
                            return End::Gone;
                        }
                        self.warn_outage(
                            "the bus listener lost its connection; subscribers get a gap when it \
                             listens again",
                        );
                        tracing::debug!(target: TARGET, "the bus listener failed: {error}");
                        return End::Failed;
                    }
                    None => {
                        // The reader ended without a word: it panicked.
                        self.warn_outage("the bus listener stopped; rebuilding it");
                        return End::Failed;
                    }
                },
                _ = heard.changed() => {
                    let last = *heard.borrow_and_update();
                    if let Some((seq, _)) = pending
                        && last >= seq
                    {
                        pending = None;
                        ever_heard = true;
                        if !listening {
                            listening = true;
                            self.registry.set_phase(Phase::Listening);
                            self.warned = false;
                            self.backoff = BACKOFF_MIN;
                            next_ping = Instant::now() + heartbeat;
                        }
                    }
                }
                _ = tokio::time::sleep_until(wake) => {
                    let now = Instant::now();
                    if let Some((_, deadline)) = pending
                        && now >= deadline
                    {
                        if !ever_heard {
                            return End::Deaf;
                        }
                        tracing::warn!(
                            target: TARGET,
                            "the bus heartbeat did not come back in {}s; rebuilding the listener",
                            heartbeat.as_secs()
                        );
                        self.warned = true;
                        return End::Failed;
                    }
                    if now >= next_ping {
                        match self.ping().await {
                            Ping::Sent(seq) => {
                                skips = 0;
                                if pending.is_none() {
                                    pending = Some((seq, Instant::now() + heartbeat));
                                }
                            }
                            Ping::Skipped => {
                                skips += 1;
                                if skips == SKIPS_WARN {
                                    tracing::warn!(
                                        target: TARGET,
                                        "the bus heartbeat could not get a connection from the \
                                         app's pool {SKIPS_WARN} times in a row"
                                    );
                                }
                            }
                            Ping::Closed => return End::Closed,
                            Ping::Gone => return End::Gone,
                        }
                        next_ping = Instant::now() + if listening { heartbeat } else { STARTING_PING };
                    }
                }
            }
        }
    }

    /// Publish a ping through the app's pool, and read how full the server's queue is.
    async fn ping(&self) -> Ping {
        let seq = self.shared.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("{}:{seq}", self.shared.instance);
        let payload = wire::encode(&Message::new(PING_CHANNEL, id)).expect("a ping encodes");
        let statement = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT pg_notify($1, $2), pg_notification_queue_usage() AS usage",
            [self.shared.pg_channel.as_str().into(), payload.into()],
        );
        let wait = self.shared.heartbeat / 2;
        let result = tokio::select! {
            _ = until_closed(self.shared.closed.subscribe()) => return Ping::Closed,
            result = tokio::time::timeout(wait, self.shared.app_db.query_one(statement)) => result,
        };
        match result {
            Err(_) => Ping::Skipped,
            Ok(Err(DbErr::ConnectionAcquire(sea_orm::ConnAcquireErr::ConnectionClosed))) => {
                Ping::Closed
            }
            Ok(Err(error)) if db_error_is_gone(&error) => Ping::Gone,
            Ok(Err(error)) => {
                tracing::debug!(target: TARGET, "the bus heartbeat could not publish: {error}");
                Ping::Skipped
            }
            Ok(Ok(row)) => {
                let usage = row
                    .and_then(|row| row.try_get::<f64>("", "usage").ok())
                    .unwrap_or(0.0);
                *self
                    .shared
                    .usage
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some((usage, Instant::now()));
                if usage > QUEUE_WARN {
                    tracing::warn!(
                        target: TARGET,
                        "the Postgres notification queue is {:.0}% full; a session that ran \
                         LISTEN may be stuck in a long transaction or not reading",
                        usage * 100.0
                    );
                }
                Ping::Sent(seq)
            }
        }
    }
}

/// Resolves once the bus is closed. (`watch::Receiver::wait_for` gives a future that is not
/// `Send`.)
async fn until_closed(mut closed: watch::Receiver<bool>) {
    loop {
        if *closed.borrow_and_update() {
            return;
        }
        if closed.changed().await.is_err() {
            return;
        }
    }
}

/// The reader: `try_recv` in a loop, never SQL.
async fn read(
    mut listener: PgListener,
    shared: Arc<Shared>,
    registry: Arc<Registry>,
    events: mpsc::UnboundedSender<Event>,
) {
    loop {
        match listener.try_recv().await {
            Ok(Some(notification)) => shared.receive(&registry, &notification),
            Ok(None) => {
                if events.send(Event::Reconnected).is_err() {
                    return;
                }
            }
            Err(error) => {
                let _ = events.send(Event::Failed(error));
                return;
            }
        }
    }
}

/// A listener on `bus.channel`, in a pool of its own of one connection.
async fn open(shared: &Shared) -> Result<(PgPool, PgListener), sqlx::Error> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .min_connections(0)
        .acquire_timeout(Duration::from_secs(10))
        .idle_timeout(None)
        .max_lifetime(None)
        .after_connect(|conn, _meta| Box::pin(async move { prepare_session(conn).await }))
        .connect_lazy_with(shared.listen_options.clone());
    let listener = async {
        let mut listener = PgListener::connect_with(&pool).await?;
        listener.listen(&shared.pg_channel).await?;
        Ok::<_, sqlx::Error>(listener)
    }
    .await;
    match listener {
        Ok(listener) => Ok((pool, listener)),
        Err(error) => {
            pool.close().await;
            Err(error)
        }
    }
}

/// The settings of the listener's session, before the LISTEN and on every reconnection of
/// sqlx: the listener sends nothing after the LISTEN, so the server must not end it as idle;
/// and a half-open connection must end in about a minute, not in 15, so it does not hold the
/// server's queue.
async fn prepare_session(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    let version = conn.server_version_num().unwrap_or(0);
    let mut sql = String::from(
        "SET tcp_keepalives_idle = 30; SET tcp_keepalives_interval = 10; \
         SET tcp_keepalives_count = 3",
    );
    if version >= 120_000 {
        sql.push_str("; SET tcp_user_timeout = 60000");
    }
    if version >= 140_000 {
        sql.push_str("; SET idle_session_timeout = 0");
    }
    conn.execute(sql.as_str()).await?;
    Ok(())
}

/// The boot's probe of `bus.listen_url`: LISTEN there, publish a random value through the app's
/// pool, and wait for it. A read replica refuses the LISTEN; another server or another
/// database does not hear the value.
async fn probe(shared: &Shared, app_options: &PgConnectOptions) -> anyhow::Result<()> {
    let channel = format!("rwfw_probe_{}", uuid::Uuid::new_v4().simple());
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(PROBE_WAIT)
        .connect_lazy_with(shared.listen_options.clone());
    let result = async {
        let mut listener = PgListener::connect_with(&pool)
            .await
            .map_err(|error| anyhow::anyhow!("bus.listen_url cannot connect: {error}"))?;
        listener.listen(&channel).await.map_err(|error| {
            anyhow::anyhow!(
                "bus.listen_url cannot LISTEN: {error}; point it at the primary, not a read \
                 replica"
            )
        })?;
        shared
            .app_db
            .execute(notify_statement(&channel, nonce.clone()))
            .await
            .map_err(|error| anyhow::anyhow!("the bus could not publish its probe: {error}"))?;
        let heard = tokio::time::timeout(PROBE_WAIT, async {
            loop {
                match listener.try_recv().await {
                    Ok(Some(notification)) if notification.channel() == channel => {
                        let payload = std::panic::catch_unwind(AssertUnwindSafe(|| {
                            notification.payload().to_string()
                        }));
                        if payload.is_ok_and(|payload| payload == nonce) {
                            return true;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
        })
        .await
        .unwrap_or(false);
        drop(listener);
        if !heard {
            anyhow::bail!(
                "bus.listen_url does not hear what the app publishes: a probe sent through \
                 database.url (server {}, database `{}`) did not reach bus.listen_url (server \
                 {}, database `{}`) in {}s; point both at the same primary",
                app_options.get_host(),
                app_options.get_database().unwrap_or("?"),
                shared.listen_options.get_host(),
                shared.listen_options.get_database().unwrap_or("?"),
                PROBE_WAIT.as_secs()
            );
        }
        Ok(())
    }
    .await;
    let _ = tokio::time::timeout(PROBE_WAIT, pool.close()).await;
    result
}

/// The database is gone (SQLSTATE 3D000), as at the end of a test.
fn is_gone(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.code())
        .is_some_and(|code| code == "3D000")
}

fn db_error_is_gone(error: &DbErr) -> bool {
    match error {
        DbErr::Conn(RuntimeErr::SqlxError(error))
        | DbErr::Exec(RuntimeErr::SqlxError(error))
        | DbErr::Query(RuntimeErr::SqlxError(error)) => is_gone(error),
        _ => false,
    }
}
