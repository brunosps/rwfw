//! `streams::Data`: the protocol of the live pages for a route of the app, behind the app's own
//! authentication, for a client that is not a page (a desktop, a phone, a page without Turbo).
//! Each message goes out at once as an unnamed event; `rwfw-resync` says "fetch again by your
//! cursor" (docs/STREAMS.md, "Outside the browser").
//!
//! ```ignore
//! async fn events(data: streams::Data, device: DeviceAuth) -> Result<Response, AppError> {
//!     let name = channel!("sync.users.{user}", user = device.user_id)?;
//!     let device_id = device.id;
//!     Ok(data
//!         .channels([name])
//!         .user(device.user_id)
//!         .key(format!("device:{device_id}"))
//!         .recheck(move |state| async move {
//!             DeviceRepository::new(state.db.clone()).is_active(device_id).await
//!         })
//!         .response())
//! }
//! ```
//!
//! The check is not optional: `.response()` exists only after `.recheck(..)` or `.no_recheck()`.
//!
//! ```compile_fail
//! fn no_check(data: rwfw_core::streams::Data, name: rwfw_core::streams::ChannelName) {
//!     let _ = data.channels([name]).response();
//! }
//! ```

use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::response::Response;
use uuid::Uuid;

use super::ChannelName;
use super::endpoint::{check_origin, header, refuse};
use super::machine::{self, RecheckFn, Stop};
use super::registry::Bucket;
use crate::app::AppState;
use crate::client_ip::ClientIp;
use crate::error::AppError;

/// The extractor of a data stream: the `Last-Event-ID` or `?since=` of the request, its address,
/// and the origin check of the live pages (a client without a browser sends no `Origin` and
/// passes). Then [`channels`](Data::channels).
pub struct Data {
    state: AppState,
    origin: Result<(), String>,
    /// It came with an API token, which opens no stream.
    token: bool,
    since: Option<u64>,
    bucket: Bucket,
}

impl FromRequestParts<AppState> for Data {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let since = read_since(parts);
        let bucket = match parts.extensions.get::<ClientIp>().and_then(ClientIp::key) {
            Some(address) => Bucket::Ip(address.to_string()),
            None => Bucket::Unknown,
        };
        Ok(Self {
            state: state.clone(),
            origin: check_origin(state, parts),
            token: crate::api_tokens::door::has_token(&parts.extensions),
            since,
            bucket,
        })
    }
}

/// `Last-Event-ID` or `?since=`, the later one.
pub(crate) fn read_since(parts: &Parts) -> Option<u64> {
    let last_event_id = header(&parts.headers, "last-event-id").and_then(|id| id.parse().ok());
    let query_since = parts.uri.query().and_then(|query| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix("since="))
            .and_then(|since| since.parse().ok())
    });
    match (query_since, last_event_id) {
        (Some(a), Some(b)) => Some(u64::max(a, b)),
        (a, b) => a.or(b),
    }
}

impl Data {
    /// What the client says it knows up to: `Last-Event-ID` or `?since=`, the later one, in ms
    /// of the system clock. The stream owes a `rwfw-resync` at the opening when something
    /// changed after it, or when the instance cannot tell.
    pub fn since(&self) -> Option<u64> {
        self.since
    }

    /// The channels of the stream: names from [`channel!`](crate::channel), whose patterns are
    /// declared (`rules::nobody` will do: the route's own authentication decides).
    pub fn channels<I>(self, names: I) -> DataStream<RecheckMissing>
    where
        I: IntoIterator<Item = ChannelName>,
    {
        let mut channels: Vec<String> = Vec::new();
        for name in names {
            let name = String::from(name);
            if !channels.contains(&name) {
                channels.push(name);
            }
        }
        DataStream {
            data: self,
            channels,
            user: None,
            key: None,
            presence: None,
            recheck: RecheckMissing,
        }
    }
}

/// A data stream without its check yet: [`recheck`](DataStream::recheck) or
/// [`no_recheck`](DataStream::no_recheck).
pub struct RecheckMissing;

/// A data stream with its check: it can [`respond`](DataStream::response).
pub struct RecheckSet(pub(crate) Option<RecheckFn>);

/// A data stream about to open: [`Data::channels`].
#[must_use = "a data stream does nothing until .response()"]
pub struct DataStream<R> {
    data: Data,
    channels: Vec<String>,
    user: Option<Uuid>,
    key: Option<String>,
    presence: Option<Vec<String>>,
    recheck: R,
}

impl<R> DataStream<R> {
    /// The user of the stream: it counts in that user's slots, and the notices of the user
    /// (`auth.signed_out`, `auth.sessions_revoked`, [`recheck_user`](super::recheck_user)) run
    /// its check.
    pub fn user(mut self, user: Uuid) -> Self {
        self.user = Some(user);
        self
    }

    /// A key of the app, such as `device:7`: [`recheck_key`](super::recheck_key) with it runs
    /// the check.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Keep the [`key`](Self::key) online in `rwfw_presence` while the stream lives, and tell
    /// `channels` when it comes and goes (`docs/SOCKETS.md`, "Presence"). Without a key the
    /// stream answers 500.
    pub fn presence<N>(mut self, channels: N) -> Self
    where
        N: IntoIterator<Item = super::ChannelName>,
    {
        let mut names: Vec<String> = Vec::new();
        for name in channels {
            let name = String::from(name);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        self.presence = Some(names);
        self
    }
}

impl DataStream<RecheckMissing> {
    /// The check of the stream, every `streams.recheck_secs` and on the notices of its user and
    /// key: `Ok(true)` keeps it, `Ok(false)` or a 4xx error stops it with `denied`, another error
    /// keeps it and checks again in 30 s.
    pub fn recheck<F, Fut>(self, check: F) -> DataStream<RecheckSet>
    where
        F: Fn(AppState) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<bool, AppError>> + Send + 'static,
    {
        let check: RecheckFn = Arc::new(move |state| Box::pin(check(state)));
        DataStream {
            data: self.data,
            channels: self.channels,
            user: self.user,
            key: self.key,
            presence: self.presence,
            recheck: RecheckSet(Some(check)),
        }
    }

    /// No check: nothing the route authorized can change while the stream is open (it still
    /// ends at `streams.max_lifetime_secs`, and the client opens it again through the route).
    pub fn no_recheck(self) -> DataStream<RecheckSet> {
        DataStream {
            data: self.data,
            channels: self.channels,
            user: self.user,
            key: self.key,
            presence: self.presence,
            recheck: RecheckSet(None),
        }
    }
}

impl DataStream<RecheckSet> {
    /// The stream: a `200 text/event-stream`, whose refusals are events as a page's are.
    pub fn response(self) -> Response {
        let Self {
            data,
            channels,
            user,
            key,
            presence,
            recheck,
        } = self;
        if data.token {
            return super::endpoint::refuse_token();
        }
        let state = &data.state;
        let streams = &state.streams;
        let refuse = |stop, pattern: Option<&str>, detail: &str| {
            refuse(state, false, stop, pattern, None, user, detail)
        };
        if let Err(seen) = data.origin {
            return refuse(Stop::Invalid, None, &format!("data stream origin: {seen}"));
        }
        if let Some(channels) = &presence
            && let Some(problem) =
                super::presence::problem(streams, &state.db, key.as_deref(), channels)
        {
            return super::presence::refusal("a data stream", problem);
        }
        if channels.is_empty() {
            return refuse(Stop::Invalid, None, "a data stream without channels");
        }
        for channel in &channels {
            if streams.table().find(channel).is_none() {
                return refuse(
                    Stop::Invalid,
                    Some(channel),
                    "a data stream's channel no pattern matches",
                );
            }
        }
        let max_channels = streams.config().max_channels as usize;
        let mut channels = channels;
        if channels.len() > max_channels {
            channels.truncate(max_channels);
            streams.registry().refused(format!(
                "over streams.max_channels ({max_channels}): a data stream's channels left out"
            ));
        }

        let bucket = user.map_or(data.bucket, Bucket::User);
        let registry = streams.registry();
        if !registry.allow_open(&bucket) {
            return refuse(Stop::Full, None, "too many opens");
        }
        let presence_key: std::sync::Arc<str> = key.as_deref().unwrap_or_default().into();
        let Some(slot) = registry.reserve(bucket, user, None, key) else {
            return refuse(Stop::Full, None, "streams.max_total reached");
        };
        registry.hear_notices(&state.bus);
        let ticket = presence.map(|channels| streams.presence().ticket(presence_key, channels));
        let check = machine::DataCheck {
            user,
            recheck: recheck.0,
        };
        machine::start_data(state.clone(), slot, channels, data.since, check, ticket)
    }
}
