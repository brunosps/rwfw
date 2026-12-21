//! One stream's life: the events it sends, the refresh it owes, its timers, its checks and its
//! end (`docs/STREAMS.md`, "The protocol").

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::channels::{Listen, Rule, Verdict};
use super::registry::{NOTICE_WAIT, Slot};
use super::{now_ms, random_ms};
use crate::app::AppState;
use crate::auth::CurrentUser;
use crate::bus::{Delivery, Freshness, Phase, Subscription};
use crate::error::AppError;

/// The protocol's version, in `rwfw-open`: a `stream.js` of another version reloads the page.
pub(crate) const PROTOCOL: u32 = 1;
/// The rules of an opening or a check have this long, together.
const RULES_DEADLINE: Duration = Duration::from_secs(5);
/// A check that could not decide is tried again after this.
const RETRY_CHECK: Duration = Duration::from_secs(30);
/// The comment that opens a stream: it goes through the small buffers of antivirus and proxies.
const PADDING: usize = 2048;

/// One SSE event.
pub(crate) fn sse(name: Option<&str>, id: Option<u64>, retry: Option<u64>, data: &str) -> String {
    let mut out = String::new();
    if let Some(name) = name {
        let _ = writeln!(out, "event: {name}");
    }
    if let Some(id) = id {
        let _ = writeln!(out, "id: {id}");
    }
    if let Some(retry) = retry {
        let _ = writeln!(out, "retry: {retry}");
    }
    for line in data.split('\n') {
        let _ = writeln!(out, "data: {line}");
    }
    out.push('\n');
    out
}

/// `rwfw-refresh`, with the instant it is sent: the GET it causes reads after it. `data: 1` is
/// a refresh of everything.
pub(crate) fn refresh_event() -> String {
    sse(Some("rwfw-refresh"), Some(now_ms()), None, "1")
}

/// A batch of more channels than this is a refresh of everything.
const MAX_BATCH: usize = 32;

/// What a page's owed refresh is for: the channels whose messages came while it waited, or
/// everything.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Batch {
    Channels(BTreeSet<String>),
    /// A gap, the opening's "changed since", or more than [`MAX_BATCH`] channels.
    All,
}

impl Batch {
    fn empty() -> Self {
        Batch::Channels(BTreeSet::new())
    }

    /// Add a message's channel; "everything" takes in the rest.
    fn add(&mut self, channel: &str) {
        let Batch::Channels(channels) = self else {
            return;
        };
        if channels.contains(channel) {
            return;
        }
        if channels.len() >= MAX_BATCH {
            *self = Batch::All;
        } else {
            channels.insert(channel.to_string());
        }
    }

    /// The `rwfw-refresh` of the batch: `data: {"c":[..]}`, or `data: 1` for everything.
    fn event(&self) -> String {
        match self {
            Batch::Channels(channels) if !channels.is_empty() => {
                let data = serde_json::json!({ "c": channels });
                sse(
                    Some("rwfw-refresh"),
                    Some(now_ms()),
                    None,
                    &data.to_string(),
                )
            }
            _ => refresh_event(),
        }
    }
}

/// Why a stream stops (`docs/STREAMS.md`, "Stops").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// A token out of shape, of an unknown version or pattern, or a refused origin.
    Invalid,
    /// A token signed with another key.
    Key,
    /// The session is not the page's any more.
    SignedOut,
    /// A rule says no.
    Denied,
    /// No slot, or too many opens.
    Full,
    /// The stream asks to be opened again after `retry` ms.
    Renew(u64),
}

impl Stop {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Stop::Invalid | Stop::Key => "invalid",
            Stop::SignedOut => "signed_out",
            Stop::Denied => "denied",
            Stop::Full => "full",
            Stop::Renew(_) => "renew",
        }
    }

    pub(crate) fn event(self) -> String {
        let data = match self {
            Stop::Key => serde_json::json!({ "reason": "invalid", "key": true }),
            Stop::Full => serde_json::json!({
                "reason": "full",
                "retry": random_ms(60_000, 300_000),
            }),
            Stop::Renew(retry) => serde_json::json!({ "reason": "renew", "retry": retry }),
            other => serde_json::json!({ "reason": other.reason() }),
        };
        sse(Some("rwfw-stop"), None, None, &data.to_string())
    }
}

/// A stream's response around `body`.
pub(crate) fn response(body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

/// A refusal: a 200 with the events of the stop, since any other status ends an `EventSource`
/// for good. With `refresh`, the page goes to its GET first.
pub(crate) fn refusal(refresh: bool, stop: Stop) -> Response {
    let mut text = String::new();
    if refresh {
        text.push_str(&refresh_event());
    }
    text.push_str(&stop.event());
    response(Body::from(text))
}

/// One channel of a stream and its rule.
#[derive(Clone)]
pub(crate) struct RuleCall {
    pub(crate) rule: Rule,
    pub(crate) pattern: String,
    pub(crate) module: String,
    pub(crate) channel: String,
    pub(crate) params: BTreeMap<String, String>,
}

/// What the rules of a stream say.
pub(crate) enum Decision {
    Allowed,
    Denied { pattern: String, module: String },
    Unknown { pattern: String, error: String },
}

/// Run the rules in turn, within 5 s together. With `cache` (the session's hash, or `-`), a
/// custom rule's answer of the last 30 s is reused and the new ones are kept.
pub(crate) async fn decide(
    state: &AppState,
    signed_in: Option<&CurrentUser>,
    user: Option<&CurrentUser>,
    calls: &[RuleCall],
    cache: Option<&str>,
) -> Decision {
    let registry = state.streams.registry();
    let deadline = Instant::now() + RULES_DEADLINE;
    for call in calls {
        let cacheable = cache.filter(|_| !call.rule.is_ready_made());
        let cached = cacheable.and_then(|session| registry.cached_rule(session, &call.channel));
        let allowed = match cached {
            Some(allowed) => allowed,
            None => {
                let listen = Listen::new(
                    state.clone(),
                    signed_in.cloned(),
                    user.cloned(),
                    call.channel.clone(),
                    call.params.clone(),
                );
                let verdict = tokio::time::timeout_at(deadline, call.rule.decide(listen)).await;
                let allowed = match verdict {
                    Ok(Verdict::Yes) => true,
                    Ok(Verdict::No) => false,
                    Ok(Verdict::Unknown(error)) => {
                        return Decision::Unknown {
                            pattern: call.pattern.clone(),
                            error: format!("{error:#}"),
                        };
                    }
                    Err(_) => {
                        return Decision::Unknown {
                            pattern: call.pattern.clone(),
                            error: format!("the rules took over {}s", RULES_DEADLINE.as_secs()),
                        };
                    }
                };
                if let Some(session) = cacheable {
                    registry.cache_rule(session, &call.channel, allowed);
                }
                allowed
            }
        };
        if !allowed {
            return Decision::Denied {
                pattern: call.pattern.clone(),
                module: call.module.clone(),
            };
        }
    }
    Decision::Allowed
}

/// The user of a session (`None` without one, or when it is gone), with `remembered` the one
/// another stream of the session loaded a moment ago.
pub(crate) async fn session_user(
    state: &AppState,
    session: Option<&str>,
    remembered: bool,
) -> anyhow::Result<Option<CurrentUser>> {
    let Some(hash) = session else {
        return Ok(None);
    };
    let registry = state.streams.registry();
    if remembered && let Some(user) = registry.remembered_user(hash) {
        return Ok(user);
    }
    let user = crate::auth::find_current_user_by_hash(&state.db, hash).await?;
    registry.remember_user(hash, user.clone());
    Ok(user)
}

/// The session's user as the rules see it: `(signed_in, user)`, the second one only when
/// admitted (a pending user is signed in, not a user).
pub(crate) fn admitted(
    state: &AppState,
    user: Option<CurrentUser>,
) -> (Option<CurrentUser>, Option<CurrentUser>) {
    match user {
        None => (None, None),
        Some(user) => match crate::auth::admit(user.clone(), state) {
            Ok(admitted) => (Some(user), Some(admitted)),
            Err(_) => (Some(user), None),
        },
    }
}

/// What a page stream checks again: its session and its rules.
pub(crate) struct PageCheck {
    /// The hash of the session's cookie.
    pub(crate) session: Option<String>,
    /// The `u` of the page's tokens.
    pub(crate) tag: String,
    pub(crate) calls: Vec<RuleCall>,
}

/// The check of a data stream (`streams::Data::recheck`): yes, no, or "cannot say now".
pub(crate) type RecheckFn = Arc<
    dyn Fn(AppState) -> Pin<Box<dyn Future<Output = Result<bool, AppError>> + Send>> + Send + Sync,
>;

/// What a stream checks again: a page's session and rules, or a data stream's closure (none
/// with `no_recheck`).
pub(crate) enum Check {
    Page(PageCheck),
    Data(Option<RecheckFn>),
}

/// A stream that passed the opening.
pub(crate) struct Live {
    pub(crate) state: AppState,
    pub(crate) subscription: Subscription,
    pub(crate) slot: Slot,
    /// The refresh (a page) or resync (data) the opening owes, and after how long.
    pub(crate) due: Option<Duration>,
    pub(crate) check: Check,
    pub(crate) channels: usize,
}

enum Checked {
    Fine,
    Retry,
    Stop(Stop),
}

/// The stream's response: the task that runs it writes into its body.
pub(crate) fn start(live: Live) -> Response {
    let (sender, receiver) = mpsc::channel::<Result<Bytes, Infallible>>(16);
    let clock = live.state.clock.clone();
    tokio::spawn(clock.scope(run(live, sender)));
    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receiver));
    response(body)
}

/// A data stream's response (`streams::Data`): its task subscribes, owes a resync when the
/// client's `since` is behind what changed or what the instance knows, and runs.
pub(crate) fn start_data(
    state: AppState,
    slot: Slot,
    channels: Vec<String>,
    since: Option<u64>,
    recheck: Option<RecheckFn>,
) -> Response {
    let (sender, receiver) = mpsc::channel::<Result<Bytes, Infallible>>(16);
    let clock = state.clock.clone();
    tokio::spawn(clock.scope(async move {
        let subscription = match state.bus.subscribe(channels.clone()).await {
            Ok(subscription) => subscription,
            Err(error) => {
                tracing::debug!(
                    target: "rwfw::streams",
                    reason = "renew", error = %error,
                    "data stream refused"
                );
                let stop = Stop::Renew(random_ms(1_000, 10_000)).event();
                let _ = sender.send(Ok(Bytes::from(stop))).await;
                return;
            }
        };
        let now = now_ms();
        let due = since.map(|since| since.min(now)).and_then(|since| {
            match state
                .bus
                .freshness(channels.iter().map(String::as_str), since, now)
            {
                Freshness::Fresh => None,
                Freshness::Changed | Freshness::Unknown { .. } => Some(Duration::ZERO),
            }
        });
        state.streams.registry().opened();
        let live = Live {
            state,
            subscription,
            slot,
            due,
            check: Check::Data(recheck),
            channels: channels.len(),
        };
        run(live, sender).await;
    }));
    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receiver));
    response(body)
}

/// "Fetch again by your cursor": a data stream's refresh.
fn resync_event(id: Option<u64>) -> String {
    sse(Some("rwfw-resync"), id, None, "1")
}

struct Writer {
    sender: mpsc::Sender<Result<Bytes, Infallible>>,
    next_tick: Instant,
    tick: Duration,
}

impl Writer {
    /// Send `text`; false when the client went.
    async fn send(&mut self, text: String) -> bool {
        self.next_tick = Instant::now() + self.tick;
        self.sender.send(Ok(Bytes::from(text))).await.is_ok()
    }
}

async fn run(live: Live, sender: mpsc::Sender<Result<Bytes, Infallible>>) {
    let Live {
        state,
        mut subscription,
        slot,
        due,
        check,
        channels,
    } = live;
    let config = state.streams.config().clone();
    let registry = state.streams.registry().clone();
    let tick = Duration::from_secs(config.tick_secs);
    let recheck_every = Duration::from_secs(config.recheck_secs);
    let refresh_min = Duration::from_millis(config.refresh_min_ms);
    let mut phase = state.bus.watch_phase();
    let opened = Instant::now();
    let end_at = opened + spread(Duration::from_secs(config.max_lifetime_secs));
    let mut next_check = opened + Duration::from_millis(random_ms(0, ms(recheck_every)));
    let mut notice_at: Option<Instant> = None;
    let mut last_check: Option<Instant> = None;
    let mut due_at = due.map(|wait| opened + wait);
    // The opening's "changed since" does not know which channels changed.
    let mut batch = if due.is_some() {
        Batch::All
    } else {
        Batch::empty()
    };
    let mut last_refresh: Option<Instant> = None;
    let mut out = Writer {
        sender,
        next_tick: opened + tick,
        tick,
    };
    let in_sync =
        |due_at: Option<Instant>, phase: Phase| due_at.is_none() && phase == Phase::Listening;
    // A data stream sends each message and its resyncs at once, without the page's window.
    let data_mode = matches!(check, Check::Data(_));
    let kind = if data_mode { "data" } else { "page" };
    if matches!(check, Check::Data(None)) {
        next_check = end_at;
    }
    tracing::debug!(target: "rwfw::streams", channels, kind, "stream opened");

    let open = if data_mode {
        serde_json::json!({ "v": PROTOCOL })
    } else {
        let hide = config.hidden_close(state.config.is_development());
        serde_json::json!({ "v": PROTOCOL, "hide": hide })
    };
    let id = in_sync(due_at, *phase.borrow()).then(now_ms);
    let mut first = format!(":{}\n", " ".repeat(PADDING));
    first.push_str(&sse(
        Some("rwfw-open"),
        id,
        Some(random_ms(1_000, 10_000)),
        &open.to_string(),
    ));
    if data_mode && due_at.take().is_some() {
        registry.refreshed();
        first.push_str(&resync_event(in_sync(None, *phase.borrow()).then(now_ms)));
    }
    if !out.send(first).await {
        return;
    }

    let reason = loop {
        let wake = [
            Some(out.next_tick),
            Some(next_check),
            notice_at,
            due_at,
            Some(end_at),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(end_at);
        tokio::select! {
            biased;
            () = out.sender.closed() => break "client left",
            changed = phase.changed() => {
                if changed.is_err() || *phase.borrow() == Phase::Closed {
                    finish(&mut out, due_at.is_some(), Stop::Renew(random_ms(1_000, 10_000))).await;
                    break "the bus closed";
                }
            }
            () = slot.signal.notified() => {
                if slot.signal.is_evicted() {
                    out.send(Stop::Full.event()).await;
                    break "a newer stream took the slot";
                }
                if let Some(within) = slot.signal.take_recheck() {
                    let mut at = Instant::now() + Duration::from_millis(random_ms(0, ms(within)));
                    if let Some(last) = last_check {
                        at = at.max(last + NOTICE_WAIT);
                    }
                    notice_at = Some(notice_at.map_or(at, |old| old.min(at)));
                }
            }
            delivery = subscription.recv() => match delivery {
                None => {
                    finish(&mut out, due_at.is_some(), Stop::Renew(random_ms(1_000, 10_000))).await;
                    break "the bus closed";
                }
                Some(Delivery::Message(message)) if data_mode => {
                    let event = serde_json::json!({
                        "channel": message.channel(),
                        "id": message.id(),
                    });
                    let id = in_sync(None, *phase.borrow()).then(now_ms);
                    if !out.send(sse(None, id, None, &event.to_string())).await {
                        break "client left";
                    }
                }
                Some(Delivery::Gap(_)) if data_mode => {
                    registry.refreshed();
                    let id = in_sync(None, *phase.borrow()).then(now_ms);
                    if !out.send(resync_event(id)).await {
                        break "client left";
                    }
                }
                Some(Delivery::Message(message)) => {
                    if due_at.is_none() {
                        let subscribers = state.bus.subscribers(message.channel()) as u64;
                        let fan_out = random_ms(0, (2 * subscribers).min(5_000));
                        let at = Instant::now() + Duration::from_millis(fan_out);
                        due_at = Some(not_before(at, last_refresh, refresh_min));
                    }
                    batch.add(message.channel());
                }
                Some(Delivery::Gap(_)) => {
                    let wait = unknown_wait(&state);
                    let at = not_before(Instant::now() + wait, last_refresh, refresh_min);
                    due_at = Some(due_at.map_or(at, |old| old.min(at)));
                    batch = Batch::All;
                }
            },
            () = tokio::time::sleep_until(wake) => {
                let now = Instant::now();
                if due_at.is_some_and(|at| at <= now) {
                    due_at = None;
                    last_refresh = Some(now);
                    registry.refreshed();
                    let event = std::mem::replace(&mut batch, Batch::empty()).event();
                    if !out.send(event).await {
                        break "client left";
                    }
                }
                if now >= end_at {
                    finish(&mut out, due_at.is_some(), Stop::Renew(random_ms(0, 2_000))).await;
                    break "lifetime";
                }
                if notice_at.is_some_and(|at| at <= now) || now >= next_check {
                    notice_at = None;
                    last_check = Some(now);
                    let checked = match &check {
                        Check::Page(page) => recheck(&state, page).await,
                        Check::Data(Some(recheck)) => recheck_data(&state, recheck).await,
                        Check::Data(None) => Checked::Fine,
                    };
                    match checked {
                        Checked::Fine if matches!(check, Check::Data(None)) => next_check = end_at,
                        Checked::Fine => next_check = Instant::now() + spread(recheck_every),
                        Checked::Retry => next_check = Instant::now() + RETRY_CHECK,
                        Checked::Stop(stop) => {
                            finish(&mut out, true, stop).await;
                            break stop.reason();
                        }
                    }
                }
                if Instant::now() >= out.next_tick {
                    let id = in_sync(due_at, *phase.borrow()).then(now_ms);
                    if !out.send(sse(Some("rwfw-tick"), id, None, "0")).await {
                        break "client left";
                    }
                }
            }
        }
    };
    tracing::debug!(
        target: "rwfw::streams",
        channels,
        kind,
        secs = opened.elapsed().as_secs(),
        reason,
        "stream ended"
    );
}

/// A data stream's check: its closure, within the rules' deadline.
async fn recheck_data(state: &AppState, recheck: &RecheckFn) -> Checked {
    match tokio::time::timeout(RULES_DEADLINE, recheck(state.clone())).await {
        Err(_) => {
            tracing::warn!(
                target: "rwfw::streams",
                "a data stream's recheck took over 5s; it checks again in 30s"
            );
            Checked::Retry
        }
        Ok(answer) => match Verdict::of(answer) {
            Verdict::Yes => Checked::Fine,
            Verdict::No => {
                tracing::debug!(target: "rwfw::streams", reason = "denied", "data stream stopped");
                Checked::Stop(Stop::Denied)
            }
            Verdict::Unknown(error) => {
                tracing::warn!(
                    target: "rwfw::streams",
                    error = %error,
                    "a data stream's recheck failed; it checks again in 30s"
                );
                Checked::Retry
            }
        },
    }
}

/// The last events of a stream: the refresh it owes, then the stop.
async fn finish(out: &mut Writer, refresh: bool, stop: Stop) {
    if refresh && !out.send(refresh_event()).await {
        return;
    }
    out.send(stop.event()).await;
}

/// Check the session and the rules again.
async fn recheck(state: &AppState, check: &PageCheck) -> Checked {
    let user = match session_user(state, check.session.as_deref(), true).await {
        Ok(user) => user,
        Err(error) => {
            tracing::warn!(
                target: "rwfw::streams",
                error = %format!("{error:#}"),
                "a live page could not load its session's user; it checks again in 30s"
            );
            return Checked::Retry;
        }
    };
    let Some(key) = state.streams.key() else {
        return Checked::Stop(Stop::Renew(random_ms(1_000, 10_000)));
    };
    if super::token::user_tag(key, user.as_ref().map(|user| user.id)) != check.tag {
        tracing::debug!(target: "rwfw::streams", reason = "signed_out", "live page stopped");
        return Checked::Stop(Stop::SignedOut);
    }
    let (signed_in, user) = admitted(state, user);
    match decide(state, signed_in.as_ref(), user.as_ref(), &check.calls, None).await {
        Decision::Allowed => Checked::Fine,
        Decision::Denied { pattern, module } => {
            tracing::debug!(
                target: "rwfw::streams",
                reason = "denied", %pattern, %module,
                user = ?signed_in.as_ref().map(|user| user.id),
                "live page stopped"
            );
            state
                .streams
                .registry()
                .refused(format!("{pattern} (module `{module}`): denied"));
            Checked::Stop(Stop::Denied)
        }
        Decision::Unknown { pattern, error } => {
            tracing::warn!(
                target: "rwfw::streams",
                %pattern, error,
                "a channel's rule failed; the stream checks again in 30s"
            );
            Checked::Retry
        }
    }
}

/// The wait of a refresh that "may have changed": up to `max(bus.refresh_jitter_ms, opens of
/// the last minute ÷ 200 a second)`, so the pages of a whole deploy do not GET at once.
pub(crate) fn unknown_wait(state: &AppState) -> Duration {
    let by_opens = state.streams.registry().opens_last_minute() * 5;
    let max = ms(state.bus.refresh_jitter()).max(by_opens);
    Duration::from_millis(random_ms(0, max))
}

/// `at`, or later when a refresh went out less than `min` ago.
fn not_before(at: Instant, last: Option<Instant>, min: Duration) -> Instant {
    match last {
        Some(last) => at.max(last + min),
        None => at,
    }
}

/// `base` ±10%.
fn spread(base: Duration) -> Duration {
    let base = ms(base);
    let tenth = base / 10;
    Duration::from_millis(random_ms(base - tenth, base + tenth))
}

fn ms(duration: Duration) -> u64 {
    duration.as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_written_as_sse() {
        assert_eq!(
            sse(Some("rwfw-tick"), Some(42), None, "0"),
            "event: rwfw-tick\nid: 42\ndata: 0\n\n"
        );
        assert_eq!(
            sse(None, None, Some(1500), "a\nb"),
            "retry: 1500\ndata: a\ndata: b\n\n"
        );
        assert_eq!(
            Stop::Denied.event(),
            "event: rwfw-stop\ndata: {\"reason\":\"denied\"}\n\n"
        );
        let key = Stop::Key.event();
        let data: serde_json::Value =
            serde_json::from_str(key.lines().nth(1).unwrap().strip_prefix("data: ").unwrap())
                .unwrap();
        assert_eq!(
            data,
            serde_json::json!({ "reason": "invalid", "key": true })
        );
        let full = Stop::Full.event();
        let data: serde_json::Value =
            serde_json::from_str(full.lines().nth(1).unwrap().strip_prefix("data: ").unwrap())
                .unwrap();
        let retry = data["retry"].as_u64().unwrap();
        assert!((60_000..=300_000).contains(&retry), "{retry}");
    }

    #[test]
    fn a_batch_names_its_channels_up_to_32() {
        let mut batch = Batch::empty();
        assert!(batch.event().contains("data: 1\n"));
        batch.add("shop.orders.42");
        batch.add("shop.board");
        batch.add("shop.board");
        assert!(
            batch
                .event()
                .contains("data: {\"c\":[\"shop.board\",\"shop.orders.42\"]}\n"),
            "{}",
            batch.event()
        );
        let mut batch = Batch::empty();
        for n in 0..MAX_BATCH {
            batch.add(&format!("c.{n}"));
        }
        assert!(matches!(&batch, Batch::Channels(channels) if channels.len() == MAX_BATCH));
        batch.add("c.0");
        assert_ne!(batch, Batch::All);
        batch.add("c.extra");
        assert_eq!(batch, Batch::All);
        assert!(batch.event().contains("data: 1\n"));
        batch.add("c.more");
        assert_eq!(batch, Batch::All);
    }

    #[test]
    fn a_refresh_waits_for_the_window() {
        let now = Instant::now();
        let min = Duration::from_secs(1);
        assert_eq!(not_before(now, None, min), now);
        assert_eq!(not_before(now, Some(now), min), now + min);
        let spread = spread(Duration::from_secs(100));
        assert!(spread >= Duration::from_secs(90) && spread <= Duration::from_secs(110));
    }
}
