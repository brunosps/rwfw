//! `PUT /__rwfw/storage/{disk}/{*key}`: the browser's upload of a ticket on the local and the
//! memory disks (section 9 of the spec). The URL's signature is the credential: the route is
//! outside the CSRF check (`csrf::is_static`).

use std::time::Duration;

use axum::Json;
use axum::body::Body as AxumBody;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::StreamExt;
use hmac::Mac;
use percent_encoding::percent_decode_str;

use super::direct::put_mac;
use super::driver::Write;
use super::error::field_text;
use super::pending::Table;
use super::read::ByteStream;
use super::{StorageError, TARGET, key, put, types};
use crate::app::AppState;

/// The text of a ticket whose URL or row is gone.
const GONE: &str = "the upload link expired; choose the file again";

/// The query of a local `PUT`.
#[derive(Debug, PartialEq, Eq)]
struct Signed {
    expires: i64,
    length: u64,
    content_type: String,
    signature: Vec<u8>,
}

/// `x`, `l`, `c` and `s`, each once; `None` for anything else.
fn parse_query(query: &str) -> Option<Signed> {
    let (mut expires, mut length, mut content_type, mut signature) = (None, None, None, None);
    for pair in query.split('&') {
        let (field, value) = pair.split_once('=')?;
        let slot = match field {
            "x" => &mut expires,
            "l" => &mut length,
            "c" => &mut content_type,
            "s" => &mut signature,
            _ => return None,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    Some(Signed {
        expires: expires?.parse().ok()?,
        length: length?.parse().ok()?,
        content_type: percent_decode_str(content_type?)
            .decode_utf8()
            .ok()?
            .into_owned(),
        signature: URL_SAFE_NO_PAD.decode(signature?).ok()?,
    })
}

/// [`GONE`] in the request's language.
fn gone() -> String {
    field_text(crate::i18n::key!("rwfw.storage.link_expired"), GONE)
}

fn ticket_mismatch() -> String {
    field_text(
        crate::i18n::key!("rwfw.storage.ticket_mismatch"),
        "the file does not match its upload ticket",
    )
}

/// An error the `<x-upload>` shows on its field.
fn field_error(status: StatusCode, message: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "errors": { "file": [message] } })),
    )
        .into_response()
}

/// The request's body as a stream: past `length` bytes it fails, and it fails when it ends
/// short of them, or when the ticket's row is gone by then (the check right before the disk
/// publishes the file).
fn checked_body(
    body: AxumBody,
    length: u64,
    idle: Duration,
    table: Table,
    disk: String,
    key: String,
) -> ByteStream {
    let raw: ByteStream = Box::pin(body.into_data_stream().map(|chunk| {
        chunk.map_err(|error| StorageError::Io(std::io::Error::other(error.to_string())))
    }));
    let (metered, meter) = put::metered(raw, length, Some(idle));
    let end = futures_util::stream::once(async move {
        let size = meter.lock().unwrap_or_else(|e| e.into_inner()).size;
        if size != length {
            return Some(Err(StorageError::UploadMismatch));
        }
        match table.live_ticket(&disk, &key).await {
            Ok(true) => None,
            Ok(false) => Some(Err(StorageError::NotPending)),
            Err(error) => Some(Err(error)),
        }
    })
    .filter_map(std::future::ready);
    Box::pin(metered.chain(end))
}

/// `PUT /__rwfw/storage/{disk}/{*key}?x=..&l=..&c=..&s=..`: the signature first, in constant
/// time (404), then the time (410), the headers (411, 400), the ticket's row (410) and the key
/// (409). 201 when the file is on the disk.
pub(crate) async fn route(
    State(state): State<AppState>,
    Path((disk, key)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    request: Request,
) -> Response {
    let not_found = || StatusCode::NOT_FOUND.into_response();
    let Ok(shared) = state.storage.shared() else {
        return not_found();
    };
    let Ok(driver) = shared.driver(&disk) else {
        return not_found();
    };
    // An S3 disk's tickets go to the bucket.
    #[cfg(feature = "s3")]
    if driver.as_s3().is_some() {
        return not_found();
    }
    if key::check_key(&key).is_err() {
        return not_found();
    }
    let Some(signed) = parse_query(query.as_deref().unwrap_or_default()) else {
        return not_found();
    };
    let valid = put_mac(
        &shared.key,
        &disk,
        &key,
        signed.expires,
        signed.length,
        &signed.content_type,
    )
    .verify_slice(&signed.signature)
    .is_ok();
    if !valid {
        return not_found();
    }
    if shared.table.clock().now().timestamp() >= signed.expires {
        return field_error(StatusCode::GONE, &gone());
    }
    let headers = request.headers();
    let Some(length) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
    else {
        return StatusCode::LENGTH_REQUIRED.into_response();
    };
    let sent_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(types::normalize);
    if length != signed.length
        || sent_type.as_deref() != types::normalize(&signed.content_type).as_deref()
    {
        return field_error(StatusCode::BAD_REQUEST, &ticket_mismatch());
    }
    match shared.table.live_ticket(&disk, &key).await {
        Ok(true) => {}
        Ok(false) => return field_error(StatusCode::GONE, &gone()),
        Err(error) => {
            tracing::warn!(target: TARGET, disk = %disk, "an upload was refused: {error}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    let idle = Duration::from_secs(shared.config.read_idle_secs.max(1));
    let body = checked_body(
        request.into_body(),
        signed.length,
        idle,
        shared.table.clone(),
        disk.clone(),
        key.clone(),
    );
    let write = Write {
        content_type: signed.content_type.clone(),
        attachment: !types::is_inline(&signed.content_type),
        exclusive: true,
        note: None,
    };
    match driver.create(&key, body, &write).await {
        Ok(()) => StatusCode::CREATED.into_response(),
        Err(StorageError::Exists(_) | StorageError::KeyConflict(_)) => {
            let message = field_text(
                crate::i18n::key!("rwfw.storage.already_sent"),
                "this upload was already sent",
            );
            field_error(StatusCode::CONFLICT, &message)
        }
        Err(StorageError::NotPending) => field_error(StatusCode::GONE, &gone()),
        Err(StorageError::TooLarge { .. } | StorageError::UploadMismatch) => {
            field_error(StatusCode::BAD_REQUEST, &ticket_mismatch())
        }
        Err(StorageError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut => {
            StatusCode::REQUEST_TIMEOUT.into_response()
        }
        Err(error) => {
            shared.note_error(&disk, &error.to_string());
            tracing::warn!(target: TARGET, disk = %disk, "an upload was not written: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_takes_each_field_once() {
        let signed = parse_query("x=10&l=5&c=text%2Fcsv&s=AAAA").unwrap();
        assert_eq!(
            signed,
            Signed {
                expires: 10,
                length: 5,
                content_type: "text/csv".to_string(),
                signature: vec![0, 0, 0],
            }
        );
        assert!(parse_query("x=10&l=5&c=text%2Fcsv").is_none());
        assert!(parse_query("x=10&l=5&c=a&s=AAAA&s=AAAA").is_none());
        assert!(parse_query("x=10&l=5&c=a&s=AAAA&y=1").is_none());
        assert!(parse_query("x=10&l=-5&c=a&s=AAAA").is_none());
        assert!(parse_query("").is_none());
    }
}
