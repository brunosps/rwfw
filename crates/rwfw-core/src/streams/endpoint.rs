//! `GET /__rwfw/stream`: the checks of an opening, from the cheapest to the dearest, then the
//! stream (`docs/STREAMS.md`, "The endpoint").

use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::header::{HOST, ORIGIN};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use super::machine::{self, Check, Decision, Live, PageCheck, RuleCall, Stop};
use super::registry::Bucket;
use super::sse::refusal;
use super::token::{self, TokenError};
use super::{now_ms, random_ms};
use crate::app::AppState;
use crate::bus::Freshness;
use crate::client_ip::ClientIp;

/// Tokens past this many in one URL are not even read.
const MAX_TOKENS_READ: usize = 400;

/// Why a stream opens: absent on the first opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reopen {
    First,
    Back,
    Retry,
}

struct Query {
    tokens: Vec<String>,
    since: Option<u64>,
    reopen: Reopen,
}

fn read_query(query: &str) -> Result<Query, &'static str> {
    let mut tokens = Vec::new();
    let mut since = None;
    let mut reopen = Reopen::First;
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        match name.as_ref() {
            "c" => {
                if tokens.len() < MAX_TOKENS_READ {
                    tokens.push(value.into_owned());
                }
            }
            "since" => since = Some(value.parse::<u64>().map_err(|_| "since is not a number")?),
            "r" => {
                reopen = match value.as_ref() {
                    "back" => Reopen::Back,
                    "retry" => Reopen::Retry,
                    _ => return Err("r is not back or retry"),
                }
            }
            _ => {}
        }
    }
    if tokens.is_empty() {
        return Err("no channel");
    }
    Ok(Query {
        tokens,
        since,
        reopen,
    })
}

/// A host and its port, as two `Origin`-like values are compared: the scheme does not count,
/// because behind a proxy with TLS the app sees `http`.
#[derive(Debug, PartialEq, Eq)]
struct Authority {
    host: String,
    port: Option<u16>,
}

impl Authority {
    /// `host[:port]`, the port `None` when not written.
    fn of_host(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let (host, port) = match text.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => (host, Some(port.parse().ok()?)),
            _ => (text, None),
        };
        Some(Self {
            host: host.to_ascii_lowercase(),
            port,
        })
    }

    /// `scheme://host[:port][/…]`, the port the scheme's when not written.
    fn of_url(text: &str) -> Option<Self> {
        let (scheme, rest) = text.split_once("://")?;
        let authority = rest.split(['/', '?', '#']).next()?;
        let mut found = Self::of_host(authority)?;
        if found.port.is_none() {
            found.port = match scheme.to_ascii_lowercase().as_str() {
                "https" => Some(443),
                "http" => Some(80),
                _ => None,
            };
        }
        Some(found)
    }

    /// Whether `origin` (with its port) is this one; a Host without a port matches the
    /// default ports.
    fn admits(&self, origin: &Authority) -> bool {
        self.host == origin.host
            && match self.port {
                Some(port) => origin.port == Some(port),
                None => matches!(origin.port, Some(80 | 443) | None),
            }
    }
}

pub(crate) fn header(
    headers: &HeaderMap,
    name: impl axum::http::header::AsHeaderName,
) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The 403 of a stream or a socket asked with an API token: nothing would close it once
/// the token is revoked.
pub(crate) fn refuse_token() -> Response {
    crate::api_tokens::answers::insufficient_scope().into_response()
}

/// The origin rule. `Err` holds what was seen and what was expected, for the warning.
pub(crate) fn check_origin(state: &AppState, parts: &Parts) -> Result<(), String> {
    let headers = &parts.headers;
    if let Some(site) = headers.get("sec-fetch-site") {
        return if site == "same-origin" {
            Ok(())
        } else {
            Err(format!("Sec-Fetch-Site {site:?}, expected \"same-origin\""))
        };
    }
    let Some(origin) = headers.get(ORIGIN) else {
        // A browser of old, or a client without one.
        return Ok(());
    };
    let origin = origin.to_str().unwrap_or("");
    let seen = Authority::of_url(origin).ok_or_else(|| format!("Origin {origin:?}"))?;
    let mut expected: Vec<Authority> = Vec::new();
    if let Some(host) = header(headers, HOST).and_then(Authority::of_host) {
        expected.push(host);
    }
    if state
        .client_ip
        .came_through_trusted_proxy(&parts.extensions)
        && let Some(forwarded) = header(headers, "x-forwarded-host")
            .and_then(|hosts| hosts.split(',').next())
            .and_then(Authority::of_host)
    {
        expected.push(forwarded);
    }
    if let Some(url) = state
        .config
        .app_url()
        .as_deref()
        .and_then(Authority::of_url)
    {
        expected.push(url);
    }
    if expected.iter().any(|authority| authority.admits(&seen)) {
        return Ok(());
    }
    let shown: Vec<String> = expected
        .iter()
        .map(|authority| match authority.port {
            Some(port) => format!("{}:{port}", authority.host),
            None => authority.host.clone(),
        })
        .collect();
    Err(format!(
        "Origin {origin:?}, expected {}",
        shown.join(" or ")
    ))
}

/// `GET /__rwfw/stream`.
pub(crate) async fn endpoint(State(state): State<AppState>, request: Request) -> Response {
    if crate::api_tokens::door::has_token(request.extensions()) {
        return refuse_token();
    }
    if !state.streams.serves_pages() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (parts, _) = request.into_parts();
    if header(&parts.headers, "sec-fetch-mode") == Some("navigate") {
        return (
            StatusCode::FORBIDDEN,
            "this is the stream of the live pages, for an EventSource",
        )
            .into_response();
    }
    open(&state, &parts).await
}

/// A refusal, logged in `debug` and counted for the warning of once a minute.
pub(crate) fn refuse(
    state: &AppState,
    refresh: bool,
    stop: Stop,
    pattern: Option<&str>,
    module: Option<&str>,
    user: Option<uuid::Uuid>,
    detail: &str,
) -> Response {
    tracing::debug!(
        target: "rwfw::streams",
        reason = stop.reason(),
        pattern = pattern.unwrap_or("-"),
        module = module.unwrap_or("-"),
        ?user,
        detail,
        "live page refused"
    );
    if !matches!(stop, Stop::Renew(_)) {
        let what = match (pattern, module) {
            (Some(pattern), Some(module)) => {
                format!("{pattern} (module `{module}`): {}", stop.reason())
            }
            _ => format!("{}: {detail}", stop.reason()),
        };
        state.streams.registry().refused(what);
    }
    refusal(refresh, stop)
}

async fn open(state: &AppState, parts: &Parts) -> Response {
    let streams = &state.streams;
    let refuse = |refresh, stop, pattern, module, user, detail: &str| {
        refuse(state, refresh, stop, pattern, module, user, detail)
    };

    // 1. The origin.
    if let Err(seen) = check_origin(state, parts) {
        return refuse(
            false,
            Stop::Invalid,
            None,
            None,
            None,
            &format!("origin: {seen}"),
        );
    }

    // 2. The form: the query and each token.
    let query = match read_query(parts.uri.query().unwrap_or("")) {
        Ok(query) => query,
        Err(problem) => return refuse(false, Stop::Invalid, None, None, None, problem),
    };
    let reopening = query.reopen != Reopen::First;
    let Some(key) = streams.key() else {
        return refuse(
            false,
            Stop::Renew(random_ms(1_000, 10_000)),
            None,
            None,
            None,
            "no key",
        );
    };
    let max_channels = streams.config().max_channels as usize;
    let mut tags: Vec<String> = Vec::new();
    let mut calls: Vec<RuleCall> = Vec::new();
    let mut dropped = 0usize;
    for text in &query.tokens {
        let token = match token::verify(key, text) {
            Ok(token) => token,
            Err(TokenError::Form) => {
                return refuse(
                    false,
                    Stop::Invalid,
                    None,
                    None,
                    None,
                    "a token out of shape",
                );
            }
            Err(TokenError::Key) => {
                return refuse(false, Stop::Key, None, None, None, "a token of another key");
            }
        };
        let Some((entry, params)) = streams.table().find(&token.channel) else {
            return refuse(
                false,
                Stop::Invalid,
                None,
                None,
                None,
                "a channel no pattern matches",
            );
        };
        if entry.rule.is_nobody() {
            return refuse(
                false,
                Stop::Invalid,
                Some(entry.pattern.as_str()),
                Some(&entry.module),
                None,
                "the rule is nobody",
            );
        }
        if !tags.contains(&token.u) {
            tags.push(token.u.clone());
        }
        if calls.iter().any(|call| call.channel == token.channel) {
            continue;
        }
        if calls.len() >= max_channels {
            dropped += 1;
            continue;
        }
        calls.push(RuleCall {
            rule: entry.rule.clone(),
            pattern: entry.pattern.as_str().to_string(),
            module: entry.module.clone(),
            channel: token.channel,
            params,
        });
    }
    if dropped > 0 {
        streams.registry().refused(format!(
            "over streams.max_channels ({max_channels}): channels left out"
        ));
    }

    // 3. The session: its user, pending included, against the `u` of every token.
    let session = crate::auth::extract_session_token(&parts.headers)
        .map(|token| crate::auth::session_token_hash(&token));
    let user = match machine::session_user(state, session.as_deref(), false).await {
        Ok(user) => user,
        Err(error) => {
            tracing::warn!(
                target: "rwfw::streams",
                error = %format!("{error:#}"),
                "a live page could not load its session's user"
            );
            return refuse(
                false,
                Stop::Renew(random_ms(1_000, 10_000)),
                None,
                None,
                None,
                "the session could not be read",
            );
        }
    };
    let user_id = user.as_ref().map(|user| user.id);
    let tag = token::user_tag(key, user_id);
    if tags.iter().any(|seen| *seen != tag) {
        return refuse(
            reopening,
            Stop::SignedOut,
            None,
            None,
            user_id,
            "the tokens are of another session",
        );
    }

    // 4. The rate of opens, per user or per address.
    let client = parts.extensions.get::<ClientIp>();
    let bucket = match (user_id, client.and_then(ClientIp::key)) {
        (Some(id), _) => Bucket::User(id),
        (None, Some(address)) => Bucket::Ip(address.to_string()),
        (None, None) => Bucket::Unknown,
    };
    let registry = streams.registry();
    if !registry.allow_open(&bucket) {
        return refuse(false, Stop::Full, None, None, user_id, "too many opens");
    }

    // 5. A slot: a full bucket gives its oldest stream's away.
    let Some(slot) = registry.reserve(bucket, user_id, session.clone(), None) else {
        return refuse(
            false,
            Stop::Full,
            None,
            None,
            user_id,
            "streams.max_total reached",
        );
    };
    registry.hear_notices(&state.bus);

    // 6. The rules.
    let (signed_in, admitted) = machine::admitted(state, user);
    let cache = session.clone().unwrap_or_else(|| "-".to_string());
    match machine::decide(
        state,
        signed_in.as_ref(),
        admitted.as_ref(),
        &calls,
        Some(&cache),
    )
    .await
    {
        Decision::Allowed => {}
        Decision::Denied { pattern, module } => {
            return refuse(
                reopening,
                Stop::Denied,
                Some(&pattern),
                Some(&module),
                user_id,
                "the rule says no",
            );
        }
        Decision::Unknown { pattern, error } => {
            tracing::warn!(
                target: "rwfw::streams",
                %pattern, error,
                "a channel's rule failed; the page tries again"
            );
            return refuse(
                false,
                Stop::Renew(random_ms(1_000, 10_000)),
                Some(&pattern),
                None,
                user_id,
                "a rule failed",
            );
        }
    }

    // 7. The subscription, one for every channel.
    let channels: Vec<String> = calls.iter().map(|call| call.channel.clone()).collect();
    let subscription = match state.bus.subscribe(channels.clone()).await {
        Ok(subscription) => subscription,
        Err(error) => {
            return refuse(
                false,
                Stop::Renew(random_ms(1_000, 10_000)),
                None,
                None,
                user_id,
                &format!("the bus: {error}"),
            );
        }
    };

    // 8. The refresh the opening owes (docs/STREAMS.md, "Changed since").
    let last_event_id = header(&parts.headers, "last-event-id").and_then(|id| id.parse().ok());
    let now = now_ms();
    let since = match (query.since, last_event_id) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
    .map(|since: u64| since.min(now));
    let due = since.and_then(|since| {
        match state
            .bus
            .freshness(channels.iter().map(String::as_str), since, now)
        {
            Freshness::Changed => Some(Duration::ZERO),
            Freshness::Unknown { old } if old || query.reopen == Reopen::Back => {
                Some(Duration::ZERO)
            }
            Freshness::Unknown { .. } => Some(machine::unknown_wait(state)),
            Freshness::Fresh => None,
        }
    });
    registry.opened();

    machine::start(Live {
        state: state.clone(),
        subscription: Some(subscription),
        slot,
        due,
        check: Check::Page(PageCheck {
            session,
            tag,
            calls,
        }),
        channels: channels.len(),
        presence: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_reads_tokens_since_and_reason() {
        let query = read_query("c=a&c=b&since=12&r=back").unwrap();
        assert_eq!(query.tokens, ["a", "b"]);
        assert_eq!(query.since, Some(12));
        assert_eq!(query.reopen, Reopen::Back);
        assert_eq!(read_query("c=a").unwrap().reopen, Reopen::First);
        assert!(read_query("since=1").is_err());
        assert!(read_query("c=a&since=x").is_err());
        assert!(read_query("c=a&r=again").is_err());
    }

    #[test]
    fn authorities_compare_host_and_port() {
        let origin = |text: &str| Authority::of_url(text).unwrap();
        let host = |text: &str| Authority::of_host(text).unwrap();
        assert!(host("app.com").admits(&origin("https://app.com")));
        assert!(host("App.com").admits(&origin("http://app.com")));
        assert!(host("localhost:3000").admits(&origin("http://localhost:3000")));
        assert!(!host("localhost:3000").admits(&origin("http://localhost:4000")));
        assert!(!host("app.com").admits(&origin("https://evil.com")));
        assert!(!host("app.com").admits(&origin("https://app.com:8443")));
        assert!(origin("https://app.com").admits(&origin("http://app.com:443")));
        assert!(host("[::1]:3000").admits(&origin("http://[::1]:3000")));
        assert!(Authority::of_url("null").is_none());
    }
}
