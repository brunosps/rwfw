//! The presence (R25): a key, `device:7`, stays online in `rwfw_presence` while a connection
//! opened with `.presence(channels)` lives, and the channels hear when it comes and goes. The
//! guide is `docs/SOCKETS.md`, "Presence".
//!
//! Each instance has one actor, the owner of every write of its rows. The connections only
//! touch the set in memory: one enters after its `open` and leaves by a guard's `Drop`. The
//! actor reconciles the set with the table in rounds: the entries, with a notice; the renewal of
//! the rows still in the set; the channels that changed; the departures, which keep the row the
//! grace more; and the sweep of the expired rows, with a notice for the keys left with none.
//!
//! The "now" of the SQL is the database's (Postgres) or the system's (SQLite), or the test
//! clock's when it is controlled: an instance with a wrong clock does not sweep the others.

mod postgres;
mod sqlite;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseConnection, DatabaseTransaction, DbErr, QueryResult,
    TransactionTrait,
};
use serde::Serialize;
use tokio::sync::Notify;
use uuid::Uuid;

use crate::bus::{Bus, Message};
use crate::clock::Clock;
use crate::config::StreamsConfig;

/// The 500 of `.presence` before the `migrate`.
pub(crate) const MISSING: &str =
    "the rwfw_presence table is missing: run the app's migrate command";

/// What makes a connection's `.presence` a 500: no key, a channel no pattern matches (errors
/// of the route), or the table missing.
pub(crate) fn problem(
    streams: &super::Streams,
    db: &DatabaseConnection,
    key: Option<&str>,
    channels: &[String],
) -> Option<String> {
    if key.is_none() {
        return Some("with .presence and no .key".to_string());
    }
    if let Some(channel) = channels
        .iter()
        .find(|channel| streams.table().find(channel).is_none())
    {
        return Some(format!(
            "with presence channel {channel:?} that no declared pattern matches"
        ));
    }
    streams
        .presence()
        .missing_now(db)
        .then(|| MISSING.to_string())
}

/// The 500 of a [`problem`]: the log says which; the body says the missing table, else nothing.
pub(crate) fn refusal(what: &str, problem: String) -> axum::response::Response {
    use axum::response::IntoResponse;
    let body = if problem == MISSING {
        tracing::error!(target: "rwfw::presence", "{what}: {MISSING}");
        MISSING
    } else {
        tracing::error!(target: "rwfw::streams", "{what} {problem}");
        "Internal server error"
    };
    (
        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        axum::Json(serde_json::json!({ "error": body })),
    )
        .into_response()
}

/// How often a refusal for the missing table looks for it again: the `migrate` of a deploy may
/// run after the instance started.
const PROBE_EVERY: Duration = Duration::from_secs(5);

/// How long the actor waits after an entry or a departure, to take the others of a deploy in
/// the same round.
const GATHER: Duration = Duration::from_millis(100);

/// What the round writes of a connection.
#[derive(Serialize)]
pub(super) struct Row {
    id: String,
    key: String,
    /// JSON: the channel names.
    channels: String,
}

/// A row the sweep deleted.
pub(super) struct Gone {
    key: String,
    channels: String,
    closing: bool,
    /// Seconds since the row was written.
    age: f64,
    /// No other live row of the key: the channels hear it.
    offline: bool,
}

/// The presence of this instance: its set and its actor.
#[derive(Clone)]
pub(crate) struct Presence {
    inner: Arc<Inner>,
}

struct Inner {
    instance: Uuid,
    clock: Clock,
    ttl: Duration,
    grace: Duration,
    /// The latest a row lives, whatever the renewals: 1.2 × `max_lifetime_secs`.
    cap: Duration,
    /// The test harness: the actor never starts; the test runs the rounds.
    harness: bool,
    set: Mutex<Set>,
    wake: Notify,
    started: AtomicBool,
    /// The table is missing: `.presence` answers 500.
    missing: AtomicBool,
    /// When a refusal last looked for the table.
    probed_at: Mutex<Option<std::time::Instant>>,
    /// The last round failed.
    failing: AtomicBool,
    /// The shutdown closed the rows: no more rounds.
    closed: AtomicBool,
    /// One round at a time: the actor's, a test's, the shutdown's.
    rounds: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct Set {
    live: HashMap<Uuid, Entry>,
    /// Rows to close: connections that left after a round took them.
    departed: HashSet<Uuid>,
}

struct Entry {
    key: Arc<str>,
    channels: Vec<String>,
    /// Bumped by each change of the channels.
    version: u64,
    /// A round took it: its row may be in the table.
    taken: bool,
    /// The version in the table, and its channels.
    written: Option<(u64, Vec<String>)>,
    /// When it entered, on the app's clock: past the cap, the round takes it out.
    joined: DateTime<Utc>,
}

/// What a round does.
#[derive(Clone, Copy, PartialEq)]
enum Round {
    /// Entries, channels and departures: what the connections changed.
    Changes,
    /// Everything, the renewal and the sweep too: the timer's, a test's.
    Full,
}

impl Presence {
    pub(crate) fn new(config: &StreamsConfig, clock: Clock, harness: bool) -> Self {
        Self {
            inner: Arc::new(Inner {
                instance: Uuid::new_v4(),
                clock,
                ttl: Duration::from_secs(config.presence_ttl_secs),
                grace: Duration::from_secs(config.presence_grace_secs),
                cap: Duration::from_secs(config.max_lifetime_secs).mul_f64(1.2),
                harness,
                set: Mutex::new(Set::default()),
                wake: Notify::new(),
                started: AtomicBool::new(false),
                missing: AtomicBool::new(false),
                probed_at: Mutex::new(None),
                failing: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                rounds: tokio::sync::Mutex::new(()),
            }),
        }
    }

    /// This process's id among the instances.
    pub(crate) fn instance(&self) -> Uuid {
        self.inner.instance
    }

    /// The `$now` of the SQL: the test clock's when it is controlled, else the statement's own.
    fn now(&self) -> Option<DateTime<Utc>> {
        self.inner
            .clock
            .is_controlled()
            .then(|| self.inner.clock.now())
    }

    /// Whether the table is known to be missing: `.presence` answers 500.
    pub(crate) fn missing(&self) -> bool {
        self.inner.missing.load(Ordering::Relaxed)
    }

    /// Look for the table: at the boot, and again from a refusal.
    pub(crate) async fn probe(&self, db: &impl ConnectionTrait) {
        let table = table(db.get_database_backend());
        let statement = format!("SELECT 1 FROM {table} WHERE 1 = 0");
        match db.execute_unprepared(&statement).await {
            Ok(_) => self.inner.missing.store(false, Ordering::Relaxed),
            Err(error) => self.note(&error),
        }
    }

    /// Whether the table is missing, for an opening with `.presence`. While it is, a refusal
    /// looks for it again in the background, every 5 s at most, so a `migrate` that ran after
    /// the boot takes effect without a restart: the client's next attempt opens.
    pub(crate) fn missing_now(&self, db: &DatabaseConnection) -> bool {
        if !self.missing() {
            return false;
        }
        let now = std::time::Instant::now();
        let due = {
            let mut probed_at = self.inner.probed_at.lock().expect("presence probe");
            let due = probed_at.is_none_or(|at| now.duration_since(at) >= PROBE_EVERY);
            if due {
                *probed_at = Some(now);
            }
            due
        };
        if due {
            let (presence, db) = (self.clone(), db.clone());
            tokio::spawn(async move { presence.probe(&db).await });
        }
        true
    }

    fn note(&self, error: &DbErr) {
        if is_missing_table(error) {
            self.inner.missing.store(true, Ordering::Relaxed);
        }
    }

    /// What `/health` shows.
    pub(crate) fn health(&self) -> serde_json::Value {
        let connections = self.inner.set.lock().expect("presence set").live.len();
        serde_json::json!({
            "connections": connections,
            "table": if self.missing() { "missing" } else { "ok" },
            "failing": self.inner.failing.load(Ordering::Relaxed),
        })
    }

    /// The ticket of a connection that will keep `key` online: it enters the set at
    /// [`Ticket::join`], after the `open`.
    pub(crate) fn ticket(&self, key: Arc<str>, channels: Vec<String>) -> Ticket {
        Ticket {
            presence: self.clone(),
            id: Uuid::new_v4(),
            key,
            channels,
        }
    }

    /// Start the actor, once, on the first connection with presence. Never in the harness.
    fn start(&self, db: &DatabaseConnection, bus: &Bus) {
        if self.inner.harness || self.inner.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let actor = Actor {
            presence: self.clone(),
            db: db.clone(),
            bus: bus.clone(),
        };
        tokio::spawn(self.inner.clock.clone().scope(actor.run()));
    }

    /// Change the channels of the connection `id`. False when it is not in the set (not yet
    /// open, or gone).
    pub(crate) fn set_channels(&self, id: Uuid, channels: Vec<String>) -> bool {
        let mut set = self.inner.set.lock().expect("presence set");
        let Some(entry) = set.live.get_mut(&id) else {
            return false;
        };
        if entry.channels != channels {
            entry.channels = channels;
            entry.version += 1;
            drop(set);
            self.inner.wake.notify_one();
        }
        true
    }

    /// One round now: everything, the renewal and the sweep too (`app.streams().sweep()`).
    #[cfg(feature = "testing")]
    pub(crate) async fn sweep(&self, db: &DatabaseConnection, bus: &Bus) -> Result<(), DbErr> {
        self.round(db, bus, Round::Full).await
    }

    /// The sweep alone: the boot's, which every web instance runs. A missing table is no
    /// error: the app may not use presence.
    pub(crate) async fn sweep_expired(&self, db: &DatabaseConnection, bus: &Bus) {
        let _round = self.inner.rounds.lock().await;
        if let Err(error) = self.sweep_step(db, bus).await {
            self.note(&error);
            if !is_missing_table(&error) {
                tracing::warn!(target: "rwfw::presence", %error, "presence sweep at the boot failed");
            }
        }
    }

    /// The shutdown: the rows of this instance close, and live the grace more. The others
    /// sweep them, or the connections come back first, on another instance.
    pub(crate) async fn close_instance(&self, db: &DatabaseConnection) {
        if !self.inner.started.load(Ordering::Acquire) {
            return;
        }
        let _round = self.inner.rounds.lock().await;
        self.inner.closed.store(true, Ordering::Release);
        let instance = self.inner.instance.to_string();
        let (now, grace) = (self.now(), self.inner.grace);
        let closed = match db.get_database_backend() {
            #[cfg(feature = "postgres")]
            DatabaseBackend::Postgres => postgres::close_instance(db, &instance, now, grace).await,
            _ => sqlite::close_instance(db, &instance, now, grace).await,
        };
        if let Err(error) = closed {
            tracing::warn!(target: "rwfw::presence", %error, "presence: closing the instance's rows failed");
        }
    }

    async fn round(&self, db: &DatabaseConnection, bus: &Bus, round: Round) -> Result<(), DbErr> {
        let _round = self.inner.rounds.lock().await;
        if self.inner.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let result = self.steps(db, bus, round).await;
        match &result {
            Ok(wrote) => {
                self.inner.failing.store(false, Ordering::Relaxed);
                // A round that ran a statement saw the table.
                if *wrote {
                    self.inner.missing.store(false, Ordering::Relaxed);
                }
            }
            Err(error) => {
                self.inner.failing.store(true, Ordering::Relaxed);
                self.note(error);
            }
        }
        result.map(|_| ())
    }

    /// The steps of a round; whether one ran a statement.
    async fn steps(&self, db: &DatabaseConnection, bus: &Bus, round: Round) -> Result<bool, DbErr> {
        let instance = self.inner.instance.to_string();
        let mut wrote = false;
        let (ttl, cap) = (self.inner.ttl, self.inner.cap);
        if round == Round::Full {
            self.retire();
        }

        // 1. The entries, with a notice on each channel.
        let entries = self.take_entries();
        if !entries.is_empty() {
            let txn = db.begin().await?;
            let rows: Vec<Row> = entries.iter().map(|taken| taken.row.clone()).collect();
            insert(&txn, &rows, &instance, self.now(), ttl, cap).await?;
            notify(&txn, bus, entries.iter().flat_map(|taken| &taken.channels)).await?;
            txn.commit().await?;
            self.written(entries);
            wrote = true;
        }

        // 2. The renewal of the rows of the set; a row another instance swept comes back.
        if round == Round::Full {
            let written = self.written_rows();
            if !written.is_empty() {
                let ids: Vec<String> = written.iter().map(|row| row.id.clone()).collect();
                let txn = db.begin().await?;
                let renewed: HashSet<String> = renew(&txn, &ids, self.now(), ttl)
                    .await?
                    .into_iter()
                    .collect();
                let back: Vec<Row> = written
                    .into_iter()
                    .filter(|row| !renewed.contains(&row.id))
                    .collect();
                if !back.is_empty() {
                    insert(&txn, &back, &instance, self.now(), ttl, cap).await?;
                    let channels: Vec<String> =
                        back.iter().flat_map(|row| names(&row.channels)).collect();
                    notify(&txn, bus, channels.iter()).await?;
                }
                txn.commit().await?;
            }
        }

        // 3. The channels that changed: the old ones and the new ones hear it.
        let changed = self.take_changed();
        if !changed.is_empty() {
            let txn = db.begin().await?;
            let rows: Vec<Row> = changed
                .iter()
                .map(|change| change.taken.row.clone())
                .collect();
            set_channels(&txn, &rows).await?;
            notify(
                &txn,
                bus,
                changed.iter().flat_map(|change| change.told.iter()),
            )
            .await?;
            txn.commit().await?;
            self.written(changed.into_iter().map(|change| change.taken).collect());
        }

        // 4. The departures: the row lives the grace more, with no notice.
        let departed: Vec<Uuid> = {
            let set = self.inner.set.lock().expect("presence set");
            set.departed.iter().copied().collect()
        };
        if !departed.is_empty() {
            let ids: Vec<String> = departed.iter().map(Uuid::to_string).collect();
            let txn = db.begin().await?;
            depart(&txn, &ids, self.now(), self.inner.grace).await?;
            txn.commit().await?;
            let mut set = self.inner.set.lock().expect("presence set");
            for id in &departed {
                set.departed.remove(id);
            }
        }

        // 5. The sweep.
        if round == Round::Full {
            self.sweep_step(db, bus).await?;
            wrote = true;
        }
        Ok(wrote)
    }

    async fn sweep_step(&self, db: &DatabaseConnection, bus: &Bus) -> Result<(), DbErr> {
        let txn = db.begin().await?;
        let gone = match txn.get_database_backend() {
            #[cfg(feature = "postgres")]
            DatabaseBackend::Postgres => postgres::sweep(&txn, self.now()).await?,
            _ => sqlite::sweep(&txn, self.now()).await?,
        };
        let mut told = BTreeSet::new();
        let mut offline = BTreeSet::new();
        for row in &gone {
            tracing::debug!(
                target: "rwfw::presence",
                key = %row.key,
                reason = if row.closing { "closing" } else { "expired" },
                age = row.age,
                "presence left"
            );
            if row.offline && offline.insert(row.key.as_str()) {
                told.extend(names(&row.channels));
            }
        }
        notify(&txn, bus, told.iter()).await?;
        txn.commit().await
    }

    /// Take out the entries older than the cap: a connection ends at `max_lifetime_secs`, so
    /// one still here is a guard that never dropped. Its row closes, and the sweep takes it.
    fn retire(&self) {
        let now = self.inner.clock.now();
        let cap = chrono::Duration::from_std(self.inner.cap).unwrap_or(chrono::TimeDelta::MAX);
        let mut set = self.inner.set.lock().expect("presence set");
        let old: Vec<Uuid> = set
            .live
            .iter()
            .filter(|(_, entry)| now - entry.joined > cap)
            .map(|(id, _)| *id)
            .collect();
        for id in old {
            if let Some(entry) = set.live.remove(&id) {
                tracing::warn!(
                    target: "rwfw::presence",
                    key = %entry.key,
                    "a presence entry outlived 1.2 × streams.max_lifetime_secs: taken out"
                );
                if entry.taken {
                    set.departed.insert(id);
                }
            }
        }
    }

    /// The entries no round wrote yet, taken.
    fn take_entries(&self) -> Vec<Taken> {
        let mut set = self.inner.set.lock().expect("presence set");
        set.live
            .iter_mut()
            .filter(|(_, entry)| entry.written.is_none())
            .map(|(id, entry)| {
                entry.taken = true;
                Taken::of(*id, entry)
            })
            .collect()
    }

    /// The rows the table has: what the renewal renews.
    fn written_rows(&self) -> Vec<Row> {
        let set = self.inner.set.lock().expect("presence set");
        set.live
            .iter()
            .filter(|(_, entry)| entry.written.is_some())
            .map(|(id, entry)| Taken::of(*id, entry).row)
            .collect()
    }

    fn take_changed(&self) -> Vec<Change> {
        let set = self.inner.set.lock().expect("presence set");
        set.live
            .iter()
            .filter_map(|(id, entry)| {
                let (version, old) = entry.written.as_ref()?;
                (*version != entry.version).then(|| {
                    let mut told: BTreeSet<String> = old.iter().cloned().collect();
                    told.extend(entry.channels.iter().cloned());
                    Change {
                        taken: Taken::of(*id, entry),
                        told,
                    }
                })
            })
            .collect()
    }

    /// The table has these versions now.
    fn written(&self, done: Vec<Taken>) {
        let mut set = self.inner.set.lock().expect("presence set");
        for taken in done {
            if let Some(entry) = set.live.get_mut(&taken.id) {
                entry.written = Some((taken.version, taken.channels));
            }
        }
    }
}

/// What a round took of an entry: its row, at a version.
struct Taken {
    id: Uuid,
    row: Row,
    version: u64,
    channels: Vec<String>,
}

impl Taken {
    fn of(id: Uuid, entry: &Entry) -> Self {
        Self {
            id,
            row: Row {
                id: id.to_string(),
                key: entry.key.to_string(),
                channels: serde_json::to_string(&entry.channels).expect("names are JSON"),
            },
            version: entry.version,
            channels: entry.channels.clone(),
        }
    }
}

struct Change {
    taken: Taken,
    told: BTreeSet<String>,
}

impl Clone for Row {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            key: self.key.clone(),
            channels: self.channels.clone(),
        }
    }
}

fn names(channels: &str) -> Vec<String> {
    serde_json::from_str(channels).unwrap_or_default()
}

/// One message on each channel, with no key: the page reads the table again.
async fn notify<'a>(
    txn: &DatabaseTransaction,
    bus: &Bus,
    channels: impl Iterator<Item = &'a String>,
) -> Result<(), DbErr> {
    let channels: BTreeSet<&String> = channels.collect();
    for channel in channels {
        if let Err(error) = bus
            .publish_in(txn, Message::new(channel.as_str(), ""))
            .await
        {
            return Err(DbErr::Custom(format!(
                "presence notice on {channel}: {error}"
            )));
        }
    }
    Ok(())
}

fn table(backend: DatabaseBackend) -> &'static str {
    match backend {
        DatabaseBackend::Postgres => "public.rwfw_presence",
        _ => "rwfw_presence",
    }
}

/// Postgres's `undefined_table`, SQLite's "no such table".
fn is_missing_table(error: &DbErr) -> bool {
    let text = error.to_string();
    text.contains("rwfw_presence")
        && (text.contains("does not exist") || text.contains("no such table"))
}

pub(super) fn get_bool(row: &QueryResult, column: &str) -> Result<bool, DbErr> {
    if let Ok(value) = row.try_get::<bool>("", column) {
        return Ok(value);
    }
    Ok(row.try_get::<i64>("", column)? != 0)
}

async fn insert(
    txn: &DatabaseTransaction,
    rows: &[Row],
    instance: &str,
    now: Option<DateTime<Utc>>,
    ttl: Duration,
    cap: Duration,
) -> Result<(), DbErr> {
    match txn.get_database_backend() {
        #[cfg(feature = "postgres")]
        DatabaseBackend::Postgres => postgres::insert(txn, rows, instance, now, ttl, cap).await,
        _ => sqlite::insert(txn, rows, instance, now, ttl, cap).await,
    }
}

async fn renew(
    txn: &DatabaseTransaction,
    ids: &[String],
    now: Option<DateTime<Utc>>,
    ttl: Duration,
) -> Result<Vec<String>, DbErr> {
    match txn.get_database_backend() {
        #[cfg(feature = "postgres")]
        DatabaseBackend::Postgres => postgres::renew(txn, ids, now, ttl).await,
        _ => sqlite::renew(txn, ids, now, ttl).await,
    }
}

async fn set_channels(txn: &DatabaseTransaction, rows: &[Row]) -> Result<(), DbErr> {
    match txn.get_database_backend() {
        #[cfg(feature = "postgres")]
        DatabaseBackend::Postgres => postgres::set_channels(txn, rows).await,
        _ => sqlite::set_channels(txn, rows).await,
    }
}

async fn depart(
    txn: &DatabaseTransaction,
    ids: &[String],
    now: Option<DateTime<Utc>>,
    grace: Duration,
) -> Result<(), DbErr> {
    match txn.get_database_backend() {
        #[cfg(feature = "postgres")]
        DatabaseBackend::Postgres => postgres::depart(txn, ids, now, grace).await,
        _ => sqlite::depart(txn, ids, now, grace).await,
    }
}

/// The read side: `online`, `connected` and `online_keys` of [`super::Streams`].
impl Presence {
    pub(crate) async fn has<C: ConnectionTrait + ?Sized>(
        &self,
        db: &C,
        key: &str,
        connected: bool,
    ) -> Result<bool, DbErr> {
        match db.get_database_backend() {
            #[cfg(feature = "postgres")]
            DatabaseBackend::Postgres => postgres::has(db, key, connected, self.now()).await,
            _ => sqlite::has(db, key, connected, self.now()).await,
        }
    }

    pub(crate) async fn online_keys<C: ConnectionTrait + ?Sized>(
        &self,
        db: &C,
        keys: &[String],
    ) -> Result<HashSet<String>, DbErr> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        let found = match db.get_database_backend() {
            #[cfg(feature = "postgres")]
            DatabaseBackend::Postgres => postgres::online_keys(db, keys, self.now()).await?,
            _ => sqlite::online_keys(db, keys, self.now()).await?,
        };
        Ok(found.into_iter().collect())
    }
}

/// A connection that will keep its key online once open.
pub(crate) struct Ticket {
    presence: Presence,
    id: Uuid,
    key: Arc<str>,
    channels: Vec<String>,
}

impl Ticket {
    /// The connection's id: its row.
    pub(crate) fn id(&self) -> Uuid {
        self.id
    }

    pub(crate) fn presence(&self) -> &Presence {
        &self.presence
    }

    /// The connection is open: it enters the set, and the actor starts if it was not running.
    pub(crate) fn join(self, db: &DatabaseConnection, bus: &Bus) -> Guard {
        {
            let mut set = self.presence.inner.set.lock().expect("presence set");
            set.live.insert(
                self.id,
                Entry {
                    key: self.key,
                    channels: self.channels,
                    version: 0,
                    taken: false,
                    written: None,
                    joined: self.presence.inner.clock.now(),
                },
            );
        }
        self.presence.start(db, bus);
        self.presence.inner.wake.notify_one();
        Guard {
            presence: self.presence,
            id: self.id,
        }
    }
}

/// The connection in the set: its `Drop` takes it out, with no `async` code after the loop.
pub(crate) struct Guard {
    presence: Presence,
    id: Uuid,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let Ok(mut set) = self.presence.inner.set.lock() else {
            return;
        };
        if let Some(entry) = set.live.remove(&self.id)
            && entry.taken
        {
            set.departed.insert(self.id);
        }
        drop(set);
        self.presence.inner.wake.notify_one();
    }
}

/// The actor of the instance: rounds every `ttl / 3`, and soon after the changes.
struct Actor {
    presence: Presence,
    db: DatabaseConnection,
    bus: Bus,
}

impl Actor {
    async fn run(self) {
        let inner = self.presence.inner.clone();
        let every = inner.ttl / 3;
        let mut next = tokio::time::Instant::now() + jitter(every);
        loop {
            let woke = tokio::select! {
                () = tokio::time::sleep_until(next) => false,
                () = inner.wake.notified() => true,
            };
            if woke {
                tokio::time::sleep(GATHER).await;
            }
            let due = tokio::time::Instant::now() >= next;
            let round = if due { Round::Full } else { Round::Changes };
            match self.presence.round(&self.db, &self.bus, round).await {
                Ok(()) => {
                    if due {
                        next = tokio::time::Instant::now() + jitter(every);
                    }
                }
                Err(error) => {
                    let wait = Duration::from_millis(super::random_ms(2_000, 5_000));
                    tracing::warn!(
                        target: "rwfw::presence",
                        %error,
                        "presence round failed; trying again in {}s",
                        wait.as_secs()
                    );
                    next = tokio::time::Instant::now() + wait;
                }
            }
        }
    }
}

/// `every`, give or take a tenth.
fn jitter(every: Duration) -> Duration {
    let ms = every.as_millis() as u64;
    let spread = ms / 10;
    Duration::from_millis(super::random_ms(ms - spread, ms + spread))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presence() -> Presence {
        let config = StreamsConfig::default();
        Presence::new(&config, Clock::current(), true)
    }

    fn join(presence: &Presence, key: &str) -> (Uuid, Guard) {
        let ticket = presence.ticket(Arc::from(key), vec!["a.b".into()]);
        let id = ticket.id();
        let guard = {
            let mut set = presence.inner.set.lock().unwrap();
            set.live.insert(
                id,
                Entry {
                    key: Arc::from(key),
                    channels: vec!["a.b".into()],
                    version: 0,
                    taken: false,
                    written: None,
                    joined: Utc::now(),
                },
            );
            Guard {
                presence: presence.clone(),
                id,
            }
        };
        (id, guard)
    }

    #[test]
    fn a_connection_no_round_took_leaves_no_row_to_close() {
        let presence = presence();
        let (_, guard) = join(&presence, "device:1");
        drop(guard);
        let set = presence.inner.set.lock().unwrap();
        assert!(set.live.is_empty());
        assert!(set.departed.is_empty());
    }

    #[test]
    fn a_connection_a_round_took_closes_its_row() {
        let presence = presence();
        let (id, guard) = join(&presence, "device:1");
        assert_eq!(presence.take_entries().len(), 1);
        drop(guard);
        let set = presence.inner.set.lock().unwrap();
        assert!(set.departed.contains(&id));
    }

    #[test]
    fn a_change_of_channels_tells_the_old_and_the_new() {
        let presence = presence();
        let (id, _guard) = join(&presence, "device:1");
        let taken = presence.take_entries();
        presence.written(taken);
        assert!(presence.take_changed().is_empty());
        assert!(presence.set_channels(id, vec!["c.d".into()]));
        let changed = presence.take_changed();
        assert_eq!(changed.len(), 1);
        assert_eq!(
            changed[0].told.iter().cloned().collect::<Vec<_>>(),
            ["a.b", "c.d"]
        );
        assert!(!presence.set_channels(Uuid::new_v4(), vec![]));
    }

    #[test]
    fn the_missing_table_is_known_by_its_error() {
        assert!(is_missing_table(&DbErr::Custom(
            "relation \"public.rwfw_presence\" does not exist".into()
        )));
        assert!(is_missing_table(&DbErr::Custom(
            "no such table: rwfw_presence".into()
        )));
        assert!(!is_missing_table(&DbErr::Custom(
            "connection refused".into()
        )));
    }
}
