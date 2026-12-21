//! The SSE transport of the live pages and of `streams::Data`: how each [`Out`] is written
//! (`docs/STREAMS.md`, "The protocol").

use std::fmt::Write as _;

use axum::body::Body;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;

use super::machine::{Out, PROTOCOL, Stop};
use super::{now_ms, random_ms};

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

/// "Fetch again by your cursor": a data stream's refresh.
fn resync_event(id: Option<u64>) -> String {
    sse(Some("rwfw-resync"), id, None, "1")
}

/// The text of `out`. The opening goes in one write: the padding, `rwfw-open` and the resync
/// the opening owes.
pub(crate) fn encode(out: Out) -> String {
    match out {
        Out::Open { at, hide, resync } => {
            let open = match hide {
                Some(hide) => serde_json::json!({ "v": PROTOCOL, "hide": hide }),
                None => serde_json::json!({ "v": PROTOCOL }),
            };
            let mut first = format!(":{}\n", " ".repeat(PADDING));
            first.push_str(&sse(
                Some("rwfw-open"),
                at,
                Some(random_ms(1_000, 10_000)),
                &open.to_string(),
            ));
            if let Some(id) = resync {
                first.push_str(&resync_event(id));
            }
            first
        }
        Out::Message { channel, id, at } => {
            let event = serde_json::json!({ "channel": channel, "id": id });
            sse(None, at, None, &event.to_string())
        }
        Out::Resync { at } => resync_event(at),
        Out::Refresh(batch) => batch.event(),
        Out::Tick { at } => sse(Some("rwfw-tick"), at, None, "0"),
        Out::Stop(stop) => stop.event(),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The data of the event of `name` in `text`.
    fn data_of<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
        let mut found = Vec::new();
        let mut current = None;
        for line in text.lines() {
            if let Some(event) = line.strip_prefix("event: ") {
                current = Some(event);
            } else if let Some(data) = line.strip_prefix("data: ")
                && current == Some(name)
            {
                found.push(data);
            } else if line.is_empty() {
                current = None;
            }
        }
        found
    }

    #[test]
    fn the_opening_is_one_write_as_before() {
        let page = encode(Out::Open {
            at: Some(7),
            hide: Some(30),
            resync: None,
        });
        assert!(page.starts_with(&format!(":{}\n", " ".repeat(PADDING))));
        let rest = &page[PADDING + 2..];
        assert!(
            rest.starts_with("event: rwfw-open\nid: 7\nretry: "),
            "{rest}"
        );
        assert!(rest.ends_with("data: {\"hide\":30,\"v\":1}\n\n"), "{rest}");
        let data = encode(Out::Open {
            at: None,
            hide: None,
            resync: Some(Some(9)),
        });
        let rest = &data[PADDING + 2..];
        assert!(rest.starts_with("event: rwfw-open\nretry: "), "{rest}");
        assert!(
            rest.ends_with("data: {\"v\":1}\n\nevent: rwfw-resync\nid: 9\ndata: 1\n\n"),
            "{rest}"
        );
        assert_eq!(data_of(&data, "rwfw-resync"), ["1"]);
    }

    #[test]
    fn each_out_is_the_event_of_before() {
        assert_eq!(
            encode(Out::Message {
                channel: "live.devices.7".into(),
                id: "981".into(),
                at: Some(5),
            }),
            "id: 5\ndata: {\"channel\":\"live.devices.7\",\"id\":\"981\"}\n\n"
        );
        assert_eq!(
            encode(Out::Resync { at: None }),
            "event: rwfw-resync\ndata: 1\n\n"
        );
        assert_eq!(
            encode(Out::Tick { at: Some(3) }),
            "event: rwfw-tick\nid: 3\ndata: 0\n\n"
        );
        assert_eq!(
            encode(Out::Stop(Stop::Denied)),
            "event: rwfw-stop\ndata: {\"reason\":\"denied\"}\n\n"
        );
        assert_eq!(
            encode(Out::Stop(Stop::Renew(1500))),
            "event: rwfw-stop\ndata: {\"reason\":\"renew\",\"retry\":1500}\n\n"
        );
    }
}
