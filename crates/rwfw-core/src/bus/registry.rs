//! The bus's map of channels to subscriptions, its phase, and the gap.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

#[cfg(feature = "testing")]
use tokio::sync::oneshot;
use tokio::sync::watch;

#[cfg(feature = "testing")]
use super::SETTLE_CHANNEL;
use super::{BusError, Delivery, Gap, GapReason, Message, RESERVED_PREFIX};

/// Where the bus is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "postgres"), allow(dead_code))]
pub(crate) enum Phase {
    /// The listener is being opened, or it listens but has not heard its own ping yet.
    Starting,
    /// It hears what the app publishes.
    Listening,
    /// It lost its connection, or its ping did not come back, and it is being rebuilt.
    Out,
    /// `close()`.
    Closed,
}

pub(crate) struct Registry {
    buffer: usize,
    state: Mutex<State>,
    phase: watch::Sender<Phase>,
    /// The warning of a subscribe that did not find the bus listening went out in this outage.
    warned_not_listening: AtomicBool,
    /// When the bus last began to listen (ms of the system clock): its start, or the end of
    /// the last outage. Before that, nothing is known.
    listening_since: AtomicU64,
}

#[derive(Default)]
struct State {
    next_id: u64,
    subscriptions: HashMap<u64, Entry>,
    by_channel: HashMap<String, Vec<u64>>,
    history: History,
    #[cfg(feature = "testing")]
    taps: Vec<Weak<Tap>>,
    #[cfg(feature = "testing")]
    settle: HashMap<String, oneshot::Sender<()>>,
}

struct Entry {
    channels: Vec<String>,
    queue: Arc<Queue>,
}

/// The slack of "changed since": the clocks of two instances and the delivery may differ by
/// this much.
pub(crate) const SLACK_MS: u64 = 2_000;

/// The bus's memory (R23): when this instance last received a message on each channel, for
/// `bus.history_secs`, at most `bus.history_max` channels.
#[derive(Default)]
struct History {
    window_ms: u64,
    max: usize,
    /// Channel → (instant, sequence).
    last: HashMap<String, (u64, u64)>,
    /// (instant, sequence) → channel, oldest first.
    by_age: BTreeMap<(u64, u64), String>,
    sequence: u64,
    /// The newest instant dropped because the memory was full.
    evicted: u64,
}

impl History {
    fn new(window_secs: u64, max: usize) -> Self {
        Self {
            window_ms: window_secs.saturating_mul(1000),
            max: max.max(1),
            ..Self::default()
        }
    }

    fn record(&mut self, channel: &str, now: u64) {
        self.sequence += 1;
        let at = (now, self.sequence);
        if let Some(old) = self.last.insert(channel.to_string(), at) {
            self.by_age.remove(&old);
        }
        self.by_age.insert(at, channel.to_string());
        while self.last.len() > self.max {
            let Some((at, channel)) = self.by_age.pop_first() else {
                break;
            };
            self.last.remove(&channel);
            self.evicted = self.evicted.max(at.0);
        }
        self.forget_before(now);
    }

    /// Drop what is older than the window.
    fn forget_before(&mut self, now: u64) {
        let edge = now.saturating_sub(self.window_ms);
        while let Some(entry) = self.by_age.first_entry() {
            if entry.key().0 >= edge {
                break;
            }
            let channel = entry.remove();
            self.last.remove(&channel);
        }
    }

    fn last(&self, channel: &str) -> Option<u64> {
        self.last.get(channel).map(|(at, _)| *at)
    }
}

/// What the memory says of a page that knows everything up to `since`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Freshness {
    /// A channel received a message at `since` or after.
    Changed,
    /// The memory does not reach `since`: `old` when `since` is older than the window (a person
    /// coming back), else the edge is this instance's (its start, an outage, a full memory).
    Unknown { old: bool },
    /// Nothing changed.
    Fresh,
}

/// What one subscription has not read yet.
struct Queue {
    inner: Mutex<QueueState>,
}

#[derive(Default)]
struct QueueState {
    items: VecDeque<Delivery>,
    /// Messages in `items` (the gaps do not count against the buffer).
    messages: usize,
    waker: Option<Waker>,
    closed: bool,
    /// `subscribe` returned: from then on, the bus's return to listening is a gap for it.
    returned: bool,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queue a message, or the gap of a full subscription; returns the waker to wake.
    fn push_message(&self, message: Message, buffer: usize) -> Option<Waker> {
        let mut queue = self.lock();
        if queue.closed {
            return None;
        }
        if queue.messages >= buffer {
            if matches!(queue.items.back(), Some(Delivery::Gap(_))) {
                return None;
            }
            queue.items.push_back(Delivery::Gap(Gap {
                reason: GapReason::Overflow,
            }));
        } else {
            queue.items.push_back(Delivery::Message(message));
            queue.messages += 1;
        }
        queue.waker.take()
    }

    /// Queue a gap, unless the last thing queued is one; with `only_returned`, only when
    /// `subscribe` has returned the subscription.
    fn push_gap(&self, reason: GapReason, only_returned: bool) -> Option<Waker> {
        let mut queue = self.lock();
        if queue.closed
            || (only_returned && !queue.returned)
            || matches!(queue.items.back(), Some(Delivery::Gap(_)))
        {
            return None;
        }
        queue.items.push_back(Delivery::Gap(Gap { reason }));
        queue.waker.take()
    }

    fn close(&self) -> Option<Waker> {
        let mut queue = self.lock();
        queue.closed = true;
        queue.waker.take()
    }
}

impl Registry {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(buffer: usize, phase: Phase) -> Arc<Self> {
        Self::with_history(buffer, phase, 600, 100_000)
    }

    /// With the memory of `bus.history_secs` and `bus.history_max`.
    pub(crate) fn with_history(
        buffer: usize,
        phase: Phase,
        history_secs: u64,
        history_max: usize,
    ) -> Arc<Self> {
        let now = crate::streams::now_ms();
        Arc::new(Self {
            buffer: buffer.max(1),
            state: Mutex::new(State {
                history: History::new(history_secs, history_max),
                ..State::default()
            }),
            phase: watch::Sender::new(phase),
            warned_not_listening: AtomicBool::new(false),
            listening_since: AtomicU64::new(if phase == Phase::Listening { now } else { 0 }),
        })
    }

    /// Watch the phase: the streams end when it is `Closed`.
    pub(crate) fn watch_phase(&self) -> watch::Receiver<Phase> {
        self.phase.subscribe()
    }

    /// Since when this instance knows of every message (ms): now, when the bus does not listen.
    pub(crate) fn known_since(&self, now: u64) -> u64 {
        let state = self.lock();
        self.known_since_in(&state, now)
    }

    fn known_since_in(&self, state: &State, now: u64) -> u64 {
        if self.phase() != Phase::Listening {
            return now;
        }
        self.listening_since
            .load(Ordering::Relaxed)
            .max(now.saturating_sub(state.history.window_ms))
            .max(state.history.evicted)
            .min(now)
    }

    /// Whether a page that knows everything up to `since` (ms) missed something on `channels`
    /// (`docs/STREAMS.md`, "Changed since").
    pub(crate) fn freshness<'a>(
        &self,
        channels: impl IntoIterator<Item = &'a str>,
        since: u64,
        now: u64,
    ) -> Freshness {
        let mut state = self.lock();
        state.history.forget_before(now);
        let edge = since.saturating_sub(SLACK_MS);
        if channels
            .into_iter()
            .any(|channel| state.history.last(channel).is_some_and(|at| at >= edge))
        {
            return Freshness::Changed;
        }
        let known = self.known_since_in(&state, now);
        if since < known.saturating_add(SLACK_MS) {
            return Freshness::Unknown {
                old: since < now.saturating_sub(state.history.window_ms),
            };
        }
        Freshness::Fresh
    }

    /// The subscriptions of this instance to `channel`.
    pub(crate) fn subscribers(&self, channel: &str) -> usize {
        self.lock().by_channel.get(channel).map_or(0, Vec::len)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn phase(&self) -> Phase {
        *self.phase.borrow()
    }

    /// Move to `phase`. Entering [`Phase::Listening`] sends a gap to every subscription whose
    /// `subscribe` returned, under the lock of the map, so no message slips between the two.
    #[cfg_attr(not(feature = "postgres"), allow(dead_code))]
    pub(crate) fn set_phase(&self, phase: Phase) {
        let mut wake = Vec::new();
        {
            let state = self.lock();
            let old = *self.phase.borrow();
            if old == phase || old == Phase::Closed {
                return;
            }
            if phase == Phase::Listening {
                self.listening_since
                    .store(crate::streams::now_ms(), Ordering::Relaxed);
                wake.extend(
                    state
                        .subscriptions
                        .values()
                        .filter_map(|entry| entry.queue.push_gap(GapReason::Resumed, true)),
                );
                self.warned_not_listening.store(false, Ordering::Relaxed);
            }
            self.phase.send_replace(phase);
        }
        wake.into_iter().for_each(Waker::wake);
    }

    /// Wait until the bus listens or closes, up to `timeout`, and return the phase then.
    pub(crate) async fn wait_listening(&self, timeout: Duration) -> Phase {
        let mut phase = self.phase.subscribe();
        let _ = tokio::time::timeout(
            timeout,
            phase.wait_for(|p| matches!(p, Phase::Listening | Phase::Closed)),
        )
        .await;
        self.phase()
    }

    /// The warning of a subscribe that waited in vain: once per outage.
    pub(crate) fn warn_not_listening(&self, waited: Duration) {
        if !self.warned_not_listening.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                target: "rwfw::bus",
                "the bus is not listening after {}s; subscriptions get a gap when it is",
                waited.as_secs()
            );
        }
    }

    /// A subscription to `channels` (checked, without repeats).
    pub(crate) fn register(
        self: &Arc<Self>,
        channels: Vec<String>,
    ) -> Result<Subscription, BusError> {
        let queue = Arc::new(Queue {
            inner: Mutex::default(),
        });
        let mut state = self.lock();
        if self.phase() == Phase::Closed {
            return Err(BusError::Closed);
        }
        let id = state.next_id;
        state.next_id += 1;
        for channel in &channels {
            state
                .by_channel
                .entry(channel.clone())
                .or_default()
                .push(id);
        }
        state.subscriptions.insert(
            id,
            Entry {
                channels,
                queue: queue.clone(),
            },
        );
        Ok(Subscription {
            id,
            queue,
            registry: Arc::downgrade(self),
        })
    }

    fn unregister(&self, id: u64) {
        let mut state = self.lock();
        let Some(entry) = state.subscriptions.remove(&id) else {
            return;
        };
        for channel in entry.channels {
            if let Some(ids) = state.by_channel.get_mut(&channel) {
                ids.retain(|other| *other != id);
                if ids.is_empty() {
                    state.by_channel.remove(&channel);
                }
            }
        }
    }

    /// Hand a message to the subscriptions of its channel, in the order the bus received it.
    /// The bus's own channels stop here: the marker of a `settle` wakes its waiter, and the
    /// rest (another instance's marker, a ping that reached the map) is dropped.
    pub(crate) fn dispatch(&self, message: Message) {
        let mut wake = Vec::new();
        {
            let mut state = self.lock();
            if self.phase() == Phase::Closed {
                return;
            }
            if message.channel.starts_with(RESERVED_PREFIX) {
                #[cfg(feature = "testing")]
                if message.channel == SETTLE_CHANNEL
                    && let Some(waiter) = state.settle.remove(&message.id)
                {
                    let _ = waiter.send(());
                }
                return;
            }
            state
                .history
                .record(&message.channel, crate::streams::now_ms());
            #[cfg(feature = "testing")]
            state.taps.retain(|tap| match tap.upgrade() {
                Some(tap) => {
                    tap.record(&message);
                    true
                }
                None => false,
            });
            if let Some(ids) = state.by_channel.get(&message.channel) {
                for id in ids {
                    if let Some(entry) = state.subscriptions.get(id)
                        && let Some(waker) = entry.queue.push_message(message.clone(), self.buffer)
                    {
                        wake.push(waker);
                    }
                }
            }
        }
        wake.into_iter().for_each(Waker::wake);
    }

    /// A gap to every subscription.
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub(crate) fn gap_all(&self, reason: GapReason) {
        let wake: Vec<Waker> = {
            let state = self.lock();
            // A gap is something lost: the memory knows nothing before it.
            self.listening_since
                .store(crate::streams::now_ms(), Ordering::Relaxed);
            state
                .subscriptions
                .values()
                .filter_map(|entry| entry.queue.push_gap(reason, false))
                .collect()
        };
        wake.into_iter().for_each(Waker::wake);
    }

    /// End every subscription; `subscribe` gives [`BusError::Closed`] from now on.
    pub(crate) fn close(&self) {
        let wake: Vec<Waker> = {
            let mut state = self.lock();
            if self.phase() == Phase::Closed {
                return;
            }
            self.phase.send_replace(Phase::Closed);
            let wake = state
                .subscriptions
                .drain()
                .filter_map(|(_, entry)| entry.queue.close())
                .collect();
            state.by_channel.clear();
            #[cfg(feature = "testing")]
            state.settle.clear();
            wake
        };
        wake.into_iter().for_each(Waker::wake);
    }

    /// Subscriptions in the map, and channels with one.
    #[cfg(test)]
    pub(crate) fn sizes(&self) -> (usize, usize) {
        let state = self.lock();
        (state.subscriptions.len(), state.by_channel.len())
    }

    #[cfg(feature = "testing")]
    pub(crate) fn add_tap(&self) -> Arc<Tap> {
        let tap = Arc::new(Tap::default());
        self.lock().taps.push(Arc::downgrade(&tap));
        tap
    }

    /// Wait for the marker `nonce` of a `settle`.
    #[cfg(feature = "testing")]
    pub(crate) fn settle_wait(&self, nonce: &str) -> oneshot::Receiver<()> {
        let (sender, receiver) = oneshot::channel();
        let mut state = self.lock();
        if self.phase() != Phase::Closed {
            state.settle.insert(nonce.to_string(), sender);
        }
        receiver
    }
}

/// A subscription: a `Stream` of [`Delivery`], or [`recv`](Self::recv) in a loop. It leaves
/// the bus when it is dropped, and ends (`None`) when the bus closes.
pub struct Subscription {
    id: u64,
    queue: Arc<Queue>,
    registry: Weak<Registry>,
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Subscription {
    /// The next delivery, or `None` once the bus is closed.
    pub async fn recv(&mut self) -> Option<Delivery> {
        std::future::poll_fn(|cx| self.poll_delivery(cx)).await
    }

    fn poll_delivery(&self, cx: &mut Context<'_>) -> Poll<Option<Delivery>> {
        let mut queue = self.queue.lock();
        if let Some(delivery) = queue.items.pop_front() {
            if matches!(delivery, Delivery::Message(_)) {
                queue.messages -= 1;
            }
            return Poll::Ready(Some(delivery));
        }
        if queue.closed {
            return Poll::Ready(None);
        }
        queue.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    /// `subscribe` is about to return it.
    pub(crate) fn mark_returned(&self) {
        // Under the map's lock, so a return to listening sees it either before or after.
        let registry = self.registry.upgrade();
        let _state = registry.as_ref().map(|registry| registry.lock());
        self.queue.lock().returned = true;
    }
}

impl tokio_stream::Stream for Subscription {
    type Item = Delivery;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Delivery>> {
        self.poll_delivery(cx)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.unregister(self.id);
        }
    }
}

/// Everything the bus delivers from the moment a test asked for it (`app.bus()`), unbounded.
#[cfg(feature = "testing")]
pub(crate) struct Tap {
    messages: Mutex<Vec<Message>>,
    count: watch::Sender<usize>,
}

#[cfg(feature = "testing")]
impl Default for Tap {
    fn default() -> Self {
        Self {
            messages: Mutex::default(),
            count: watch::Sender::new(0),
        }
    }
}

#[cfg(feature = "testing")]
impl Tap {
    fn record(&self, message: &Message) {
        let mut messages = self.messages.lock().unwrap_or_else(|e| e.into_inner());
        messages.push(message.clone());
        self.count.send_replace(messages.len());
    }

    pub(crate) fn messages(&self) -> Vec<Message> {
        self.messages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Wait until a message on `channel` was recorded, up to `timeout`.
    pub(crate) async fn wait_for(&self, channel: &str, timeout: Duration) -> bool {
        let mut count = self.count.subscribe();
        let found = |tap: &Self| tap.messages().iter().any(|m| m.channel == channel);
        tokio::time::timeout(timeout, async {
            loop {
                if found(self) {
                    return;
                }
                if count.changed().await.is_err() {
                    return;
                }
            }
        })
        .await
        .is_ok()
            && found(self)
    }
}
