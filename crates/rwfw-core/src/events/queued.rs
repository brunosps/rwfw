//! The queued listeners: `#[listener(queued, ..)]` makes a [`QueuedListener`], whose job is
//! [`ListenerJob<L>`], named `listener:<name>`. The dispatch enqueues it in its transaction; the
//! worker runs it after the commit, with retries.

use std::future::Future;
use std::marker::PhantomData;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::Event;
use crate::jobs::{Job, JobContext, JobError, JobOptions};

/// The prefix of a queued listener's job: only `#[listener(queued)]` registers it.
pub(crate) const LISTENER_PREFIX: &str = "listener:";

/// A queued listener. Not public API: `#[listener(queued, ..)]` writes it.
#[doc(hidden)]
pub trait QueuedListener: Send + Sync + 'static {
    type Event: Event + Serialize + DeserializeOwned;
    /// The listener's name: `shop.email_customer`.
    const NAME: &'static str;
    /// Its job's: `listener:shop.email_customer`.
    const JOB_NAME: &'static str;
    /// The `when` of `#[job]`: an off listener is skipped by the dispatch.
    const WHEN: Option<fn(&crate::config::AppConfig) -> bool> = None;

    fn options() -> JobOptions;

    fn run(
        event: Self::Event,
        ctx: JobContext,
    ) -> impl Future<Output = Result<(), JobError>> + Send;
}

/// The job of a queued listener: the event, and how deep it was dispatched, so a cycle through
/// the queue stops at [`MAX_DEPTH`](super::MAX_DEPTH) as one inside the transaction does.
#[doc(hidden)]
#[derive(Serialize, Deserialize)]
#[serde(bound(
    serialize = "L::Event: Serialize",
    deserialize = "L::Event: DeserializeOwned"
))]
pub struct ListenerJob<L: QueuedListener> {
    event: L::Event,
    #[serde(default)]
    depth: usize,
    #[serde(skip)]
    listener: PhantomData<fn() -> L>,
}

impl<L: QueuedListener> Job for ListenerJob<L> {
    const NAME: &'static str = L::JOB_NAME;
    const HAS_ON_DEAD: bool = false;
    const WHEN: Option<fn(&crate::config::AppConfig) -> bool> = L::WHEN;

    fn options() -> JobOptions {
        L::options()
    }

    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let from = Queued {
            depth: self.depth,
            event: <L::Event as Event>::NAME,
        };
        QUEUED.scope(from, L::run(self.event, ctx)).await
    }
}

/// Where a queued listener's run came from: an event dispatched `depth` deep.
#[derive(Clone, Copy)]
struct Queued {
    depth: usize,
    event: &'static str,
}

tokio::task_local! {
    static QUEUED: Queued;
}

/// The chain a dispatch with no outer dispatch starts from: empty, or, inside a queued
/// listener, as deep as the event it got. The events before it are not known by name.
pub(crate) fn chain_from_queue() -> Vec<&'static str> {
    QUEUED
        .try_with(|from| {
            let mut chain = vec!["…"; from.depth.saturating_sub(1)];
            chain.push(from.event);
            chain
        })
        .unwrap_or_default()
}
