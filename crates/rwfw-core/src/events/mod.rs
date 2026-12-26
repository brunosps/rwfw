//! Events (R24): a struct with `#[derive(Event)]`, dispatched after a write with
//! `state.dispatch(&db, event)`. The dispatch runs the listeners of the transaction
//! (`#[listener]`) in a savepoint, then publishes one bus message a `broadcast`. The guide is
//! `docs/EVENTS.md`.
//!
//! ```ignore
//! #[derive(Event, Serialize, Deserialize)]
//! #[event(broadcast = "shop.orders.{order_id}", id = order_id)]
//! pub struct OrderShipped {
//!     pub order_id: i64,
//! }
//!
//! #[listener(name = "shop.record_shipment")]
//! async fn record_shipment(event: &OrderShipped, ctx: &EventContext<'_>) -> Result<(), AppError> {
//!     let order_id = event.order_id;
//!     sql!("INSERT INTO shop_audit (order_id) VALUES ({order_id})").execute(ctx.db()).await?;
//!     Ok(())
//! }
//!
//! state.dispatch(&db, OrderShipped { order_id }).await?;
//! ```

mod db;
mod queued;
mod recorder;
mod registry;

use std::any::{Any, TypeId};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, TransactionTrait};
use tracing::Instrument;

pub use db::EventDb;
pub(crate) use queued::LISTENER_PREFIX;
#[doc(hidden)]
pub use queued::{ListenerJob, QueuedListener};
#[cfg(feature = "testing")]
pub(crate) use recorder::Record;
pub(crate) use recorder::Recorder;
#[doc(hidden)]
pub use registry::{ListenerFn, ListenerRegistration};
pub(crate) use registry::{check, listeners_of};
/// `#[derive(Event)]`: the derive and the trait share a name, as in serde.
pub use rwfw_macros::Event;

use crate::app::AppState;
use crate::bus::{BusError, Message};
use crate::error::AppError;
use crate::jobs::{Enqueue, JobConnection, QueueError};
use crate::scope::Scope;
use crate::streams::ChannelError;
use registry::ListenerKind;

/// How deep events dispatched from listeners may go: the root's dispatch and seven inside it.
pub const MAX_DEPTH: usize = 8;

/// A listener of the transaction that runs longer than this gets a warning.
const SLOW: Duration = Duration::from_secs(1);

/// An event: what `#[derive(Event)]` implements. By hand it works the same, but the boot does not
/// check its channels.
pub trait Event: Send + Sync + 'static {
    /// The name in the logs and in the tests' failures.
    const NAME: &'static str;

    /// One message a `broadcast`, with this event's values.
    fn broadcasts(&self) -> Result<Vec<Message>, ChannelError>;
}

/// What a dispatch can fail with. `?` in a handler makes it an [`AppError`]: a listener's error
/// as the listener gave it, a database or bus error by their own `From`, the rest a 500.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EventError {
    /// A `broadcast`'s channel could not be named with the event's values.
    #[error("event {event}: {source}")]
    Channel {
        event: &'static str,
        #[source]
        source: ChannelError,
    },
    /// A `broadcast`'s message was refused, before any listener ran, or when it was published.
    #[error("event {event}: {source}")]
    Bus {
        event: &'static str,
        #[source]
        source: BusError,
    },
    /// The event does not serialize as a queued listener's job, or is over
    /// `jobs.max_args_bytes`: nothing ran.
    #[error("event {event}: {source}")]
    Payload {
        event: &'static str,
        #[source]
        source: QueueError,
    },
    /// The queue refused a queued listener's job.
    #[error("event {event}, listener {listener}: {source}")]
    Queue {
        event: &'static str,
        listener: &'static str,
        #[source]
        source: QueueError,
    },
    /// A listener of the transaction returned an error: the dispatch rolled back what the
    /// listeners before it did.
    #[error("listener {listener} of {event}: {error}")]
    Listener {
        event: &'static str,
        listener: &'static str,
        error: AppError,
    },
    /// A listener swallowed an SQL error on Postgres, which leaves the transaction aborted: the
    /// dispatch rolled back to the point before the listeners.
    #[error(
        "the listeners of {event} ({}) left the transaction aborted: one of them swallowed an SQL \
         error",
        listeners.join(", ")
    )]
    Aborted {
        event: &'static str,
        listeners: Vec<&'static str>,
    },
    /// The savepoint or the transaction of the listeners could not open or commit.
    #[error("event {event}: {source}")]
    Database {
        event: &'static str,
        #[source]
        source: DbErr,
    },
    /// Events dispatched from listeners went more than [`MAX_DEPTH`] deep.
    #[error(
        "events dispatched from listeners went more than {MAX_DEPTH} deep ({}): a listener \
         dispatches an event that leads back to it",
        chain.join(" → ")
    )]
    Depth { chain: Vec<&'static str> },
}

impl From<EventError> for AppError {
    fn from(error: EventError) -> Self {
        match error {
            EventError::Listener {
                event,
                listener,
                error: AppError::Internal(error),
            } => AppError::Internal(error.context(format!("listener {listener} of {event}"))),
            EventError::Listener { error, .. } => error,
            EventError::Bus { source, .. } => source.into(),
            EventError::Queue { source, .. } => source.into(),
            EventError::Database { source, .. } => source.into(),
            other => AppError::Internal(other.into()),
        }
    }
}

/// What a listener of the transaction gets besides the event.
pub struct EventContext<'a> {
    state: &'a AppState,
    db: &'a EventDb,
}

impl<'a> EventContext<'a> {
    /// The transaction of the dispatch: a savepoint of the caller's, or its own. `sql!`, the
    /// entities, `state.jobs.enqueue_in` and `state.mail.send_in` take it.
    pub fn db(&self) -> &'a EventDb {
        self.db
    }

    pub fn state(&self) -> &'a AppState {
        self.state
    }

    /// The scope of the dispatch's connection: none for a `DatabaseTransaction` or the pool.
    pub fn scope(&self) -> Option<&'a Scope> {
        self.db.scope()
    }

    /// Dispatch another event in this transaction: its messages go out with this one's.
    pub async fn dispatch<E: Event>(&self, event: E) -> Result<(), EventError> {
        dispatch(self.state, self.db, event).await
    }
}

impl AppState {
    /// Dispatch `event` on `db`: the `ScopedDb`, a `ScopedTransaction`, a `DatabaseTransaction`,
    /// the pool, or a listener's `ctx.db()`.
    ///
    /// 1. the listeners of the transaction run in a savepoint (in their own transaction on the
    ///    pool and on SQLite's `ScopedDb`), in the order of their names; an error rolls back
    ///    what they did;
    /// 2. the messages of the `broadcast`s are published on `db`: on Postgres they go out with
    ///    its commit.
    pub async fn dispatch<C, E>(&self, db: &C, event: E) -> Result<(), EventError>
    where
        C: JobConnection + ?Sized,
        E: Event,
    {
        dispatch(self, db, event).await
    }
}

async fn dispatch<C, E>(state: &AppState, db: &C, event: E) -> Result<(), EventError>
where
    C: JobConnection + ?Sized,
    E: Event,
{
    let parent = db.__event_db();
    let (result, inner) = run(state, db, parent, &event).await;
    // The test harness's record: the event, moved in once used, with its outcome.
    if state.events.is_on() {
        let mut records: Vec<usize> = state
            .events
            .record(event, result.is_ok())
            .into_iter()
            .collect();
        records.extend(inner);
        if result.is_err() {
            state.events.undo(&records);
        } else if let Some(parent) = parent {
            parent.push(Vec::new(), records);
        } else if let Some(undo) = state.events.undo_later(records) {
            db.__on_rollback(undo);
        }
    }
    result
}

/// The dispatch itself. Besides its result, the records of the events dispatched inside it.
async fn run<C, E>(
    state: &AppState,
    db: &C,
    parent: Option<&EventDb>,
    event: &E,
) -> (Result<(), EventError>, Vec<usize>)
where
    C: JobConnection + ?Sized,
    E: Event,
{
    let failed = |error| (Err(error), Vec::new());

    // 1. Everything that can be refused before anything happens.
    let messages = match event.broadcasts() {
        Ok(messages) => messages,
        Err(source) => {
            return failed(EventError::Channel {
                event: E::NAME,
                source,
            });
        }
    };
    for message in &messages {
        if let Err(source) = message.check() {
            return failed(EventError::Bus {
                event: E::NAME,
                source,
            });
        }
    }
    let mut chain = match parent {
        Some(parent) => parent.chain.clone(),
        None => queued::chain_from_queue(),
    };
    chain.push(E::NAME);
    if chain.len() > MAX_DEPTH {
        return failed(EventError::Depth { chain });
    }
    let listeners = registry::listeners_of(TypeId::of::<E>());
    let jobs = match prepare_jobs(state, db, event, listeners, chain.len()) {
        Ok(jobs) => jobs,
        Err(error) => return failed(error),
    };
    let in_transaction = listeners
        .iter()
        .filter(|listener| matches!(listener.kind, ListenerKind::InTransaction(_)))
        .count();

    // 2. The listeners and the jobs, in a savepoint or a transaction of their own.
    let mut messages = messages;
    let mut inner = Vec::new();
    if in_transaction > 0 || !jobs.is_empty() {
        let tx = match db.__connection().begin().await {
            Ok(tx) => tx,
            Err(source) => {
                return failed(EventError::Database {
                    event: E::NAME,
                    source,
                });
            }
        };
        let edb = EventDb::new(tx, db.__scope().cloned(), chain);
        if let Some((listener, error)) = run_listeners(state, &edb, event, listeners).await {
            let inner = edb.rollback().await;
            return (
                Err(EventError::Listener {
                    event: E::NAME,
                    listener,
                    error,
                }),
                inner,
            );
        }
        if in_transaction > 0
            && edb.get_database_backend() == DatabaseBackend::Postgres
            && let Err(error) = edb.execute_unprepared("SELECT 1").await
        {
            let inner = edb.rollback().await;
            let error = if error.to_string().contains("current transaction is aborted") {
                EventError::Aborted {
                    event: E::NAME,
                    listeners: listeners
                        .iter()
                        .filter(|listener| matches!(listener.kind, ListenerKind::InTransaction(_)))
                        .map(|listener| listener.name)
                        .collect(),
                }
            } else {
                EventError::Database {
                    event: E::NAME,
                    source: error,
                }
            };
            return (Err(error), inner);
        }
        for (listener, prepared) in &jobs {
            if let Err(source) = state.jobs.enqueue_prepared(&edb, prepared).await {
                let inner = edb.rollback().await;
                return (
                    Err(EventError::Queue {
                        event: E::NAME,
                        listener,
                        source,
                    }),
                    inner,
                );
            }
        }
        let (outbox, committed) = edb.commit().await;
        inner = outbox.records;
        if let Err(source) = committed {
            return (
                Err(EventError::Database {
                    event: E::NAME,
                    source,
                }),
                inner,
            );
        }
        messages.extend(outbox.messages);
    }

    // 3. The messages: into the outer dispatch's, or out on the caller's connection.
    match parent {
        Some(parent) => parent.push(messages, Vec::new()),
        None => {
            for message in messages {
                if let Err(source) = state.bus.publish_in(db.__connection(), message).await {
                    return (
                        Err(EventError::Bus {
                            event: E::NAME,
                            source,
                        }),
                        inner,
                    );
                }
            }
        }
    }
    (Ok(()), inner)
}

/// The jobs of the queued listeners, prepared before anything happens: the event is encoded
/// once, and its size and the queue are checked. A listener whose job is off is skipped.
fn prepare_jobs<C, E>(
    state: &AppState,
    db: &C,
    event: &E,
    listeners: &[&'static ListenerRegistration],
    depth: usize,
) -> Result<Vec<(&'static str, crate::jobs::Prepared)>, EventError>
where
    C: JobConnection + ?Sized,
    E: Event,
{
    let mut jobs = Vec::new();
    let mut encoded: Option<serde_json::Value> = None;
    for listener in listeners {
        let ListenerKind::Queued { job, encode } = listener.kind else {
            continue;
        };
        if state.jobs.registry().is_off(job) {
            tracing::debug!(
                event = E::NAME,
                listener = listener.name,
                "a queued listener is skipped: its job is off in this app (when)"
            );
            continue;
        }
        let value = match &encoded {
            Some(value) => value.clone(),
            None => {
                let value = encode(event as &dyn Any).map_err(|source| EventError::Payload {
                    event: E::NAME,
                    source: QueueError::Encode(source),
                })?;
                encoded = Some(value.clone());
                value
            }
        };
        let args = serde_json::json!({ "event": value, "depth": depth });
        let prepared = state
            .jobs
            .prepare_named(db.__scope(), job, args, &Enqueue::with(()))
            .map_err(|source| match source {
                QueueError::ArgsTooLarge { .. } | QueueError::Encode(_) => EventError::Payload {
                    event: E::NAME,
                    source,
                },
                source => EventError::Queue {
                    event: E::NAME,
                    listener: listener.name,
                    source,
                },
            })?;
        jobs.push((listener.name, prepared));
    }
    Ok(jobs)
}

/// Run each listener in turn; the first error stops them.
async fn run_listeners<E: Event>(
    state: &AppState,
    db: &EventDb,
    event: &E,
    listeners: &[&'static ListenerRegistration],
) -> Option<(&'static str, AppError)> {
    let ctx = EventContext { state, db };
    for listener in listeners {
        let ListenerKind::InTransaction(run) = listener.kind else {
            continue;
        };
        let started = Instant::now();
        let span = tracing::debug_span!("listener", event = E::NAME, listener = listener.name);
        let result = run(event as &dyn Any, &ctx).instrument(span).await;
        let took = started.elapsed();
        if took > SLOW {
            tracing::warn!(
                event = E::NAME,
                listener = listener.name,
                ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
                "a listener of the transaction ran for over a second: it holds the rows' locks and \
                 the connection meanwhile; HTTP and mail go in a queued listener (docs/EVENTS.md)"
            );
        }
        if let Err(error) = result {
            tracing::debug!(
                event = E::NAME,
                listener = listener.name,
                %error,
                "a listener failed: the dispatch rolls back what the listeners did"
            );
            return Some((listener.name, error));
        }
    }
    None
}

/// The future a listener of the transaction returns, boxed so a listener can dispatch.
#[doc(hidden)]
pub type ListenerFuture<'a> = Pin<Box<dyn Future<Output = Result<(), AppError>> + Send + 'a>>;
