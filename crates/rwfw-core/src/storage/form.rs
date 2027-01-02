//! `storage::Form` (section 11 of the spec): a `multipart/form-data` body read part by part, the
//! files in stream to the storage as a `put`, the text fields in memory.
//!
//! ```ignore
//! #[post("/tickets")]
//! async fn create(State(state): State<AppState>, db: ScopedDb, form: storage::Form) -> AppResult<Redirect> {
//!     let storage = state.storage.for_tenant(db.scope());
//!     let rules = Rules::new().file("attachment", FileRule::new("tickets").max_mb(10).optional());
//!     let mut form = form.read(&storage, rules).await?;
//!     let input: TicketInput = form.parse()?;
//!     let tx = db.begin().await?;
//!     if let Some(file) = form.take("attachment") {
//!         let file = file.claim_in(&tx).await?;
//!         // keep file.locator()
//!     }
//!     tx.commit().await?;
//!     Ok(Redirect::to("/tickets"))
//! }
//! ```

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Bytes, HttpBody};
use axum::extract::{FromRequest, Request};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{Stream, StreamExt};
use serde::de::DeserializeOwned;
use validator::Validate;

use super::error::field_text;
use super::read::ByteStream;
use super::{Body, Pending, Put, Storage, StorageError, TARGET, direct, key};
use crate::error::AppError;

const MIB: u64 = 1024 * 1024;
/// The most bytes of one text field.
pub(crate) const TEXT_MAX: usize = 64 * 1024;
/// The most bytes of the text fields together.
pub(crate) const TEXT_TOTAL_MAX: usize = 1024 * 1024;
/// The most parts of a form.
pub(crate) const PARTS_MAX: usize = 100;
/// The most bytes read while looking for a part's boundary and headers, past what was in hand:
/// more than two frames of hyper's (about 400 KiB each) and any header a client sends.
pub(crate) const PART_HEAD_MAX: u64 = 1024 * 1024;

const REQUIRED: &str = "choose a file";
const NO_RULE: &str = "this field does not take a file";
const TEXT_TOO_LONG: &str = "the text is longer than 64 KiB";
const TEXT_TOTAL: &str = "the form's text is longer than 1 MiB";
const NOT_UTF8: &str = "the text is not UTF-8";

/// The text fields a [`Form`] read, for `old`: the shared-props layer puts this slot in the
/// request of a multipart form posted from a page, and reads it when the answer is a validation
/// error.
#[derive(Clone, Debug, Default)]
pub(crate) struct FormFields(pub(crate) Arc<Mutex<Vec<(String, String)>>>);

/// The body of a form posted with `enctype="multipart/form-data"`, read with
/// [`read`](Self::read). As every extractor of the body, it comes last in the handler.
///
/// The `DefaultBodyLimit` does not apply: `read` keeps `storage.form_max_mb`.
pub struct Form {
    headers: HeaderMap,
    body: axum::body::Body,
    boundary: String,
    fields: Option<FormFields>,
}

impl std::fmt::Debug for Form {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Form")
            .field("boundary", &self.boundary)
            .finish_non_exhaustive()
    }
}

/// Another body is a 415; a multipart one without exactly one valid `boundary`, a 400.
impl<S: Send + Sync> FromRequest<S> for Form {
    type Rejection = Response;

    async fn from_request(request: Request, _state: &S) -> Result<Self, Response> {
        let boundary = match crate::csrf::multipart_boundary(request.headers()) {
            Some(Some(boundary)) => boundary,
            Some(None) => {
                return Err(AppError::BadRequest(
                    "a multipart body needs one valid boundary".into(),
                )
                .into_response());
            }
            None => {
                return Err((
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    axum::Json(
                        serde_json::json!({ "error": "Expected a multipart/form-data body" }),
                    ),
                )
                    .into_response());
            }
        };
        let (parts, body) = request.into_parts();
        Ok(Form {
            fields: parts.extensions.get::<FormFields>().cloned(),
            headers: parts.headers,
            body,
            boundary,
        })
    }
}

/// The files a form takes, by field name. A file in a field without a rule is an error of that
/// field.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    files: Vec<(String, FileRule)>,
}

impl Rules {
    pub fn new() -> Self {
        Self::default()
    }

    /// The rule of the file field `name`; a second call for the same name replaces the first.
    pub fn file(mut self, name: &str, rule: FileRule) -> Self {
        self.files.retain(|(seen, _)| seen != name);
        self.files.push((name.to_string(), rule));
        self
    }

    fn get(&self, name: &str) -> Option<&FileRule> {
        self.files
            .iter()
            .find_map(|(seen, rule)| (seen == name).then_some(rule))
    }
}

/// Where a file field's files go and what they may be.
#[derive(Clone, Debug)]
pub struct FileRule {
    folder: String,
    max_bytes: Option<u64>,
    types: Vec<String>,
    optional: bool,
    max_count: usize,
}

impl FileRule {
    /// Files written under `folder`, as [`Put::new`].
    pub fn new(folder: &str) -> Self {
        Self {
            folder: folder.to_string(),
            max_bytes: None,
            types: Vec::new(),
            optional: false,
            max_count: 1,
        }
    }

    /// The most megabytes (MiB) of each file; `storage.max_file_mb` by default.
    pub fn max_mb(self, max: u64) -> Self {
        self.max_bytes(max.saturating_mul(MIB))
    }

    /// The most bytes of each file.
    pub fn max_bytes(mut self, max: u64) -> Self {
        self.max_bytes = Some(max);
        self
    }

    /// The types allowed, as [`DirectUpload::content_types`](super::DirectUpload::content_types):
    /// `image/*` covers the image types served inline, SVG goes only when listed by name, and
    /// without a list any type but SVG.
    pub fn types<I, S>(mut self, allowed: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.types = direct::allowed_types(allowed);
        self
    }

    /// The form may come without the file. A required one missing is an error of the field.
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    /// The most files of the field (1 by default): take them with [`FormData::take_all`].
    pub fn max_count(mut self, max: usize) -> Self {
        self.max_count = max.max(1);
        self
    }
}

/// What [`Form::read`] read: the text fields, in their order, and the files, each a
/// [`Pending`] the app claims in its transaction. A file not taken is deleted when this drops.
#[derive(Debug, Default)]
pub struct FormData {
    text: Vec<(String, String)>,
    files: Vec<(String, Pending)>,
}

impl FormData {
    /// The first value of the text field `name`.
    pub fn text(&self, name: &str) -> Option<&str> {
        self.text
            .iter()
            .find_map(|(seen, value)| (seen == name).then_some(value.as_str()))
    }

    /// The text fields, in the order they came.
    pub fn fields(&self) -> &[(String, String)] {
        &self.text
    }

    /// The text fields read into `T` as `#[input]` reads a form (repeated names into a `Vec`),
    /// then checked by `validator`: the errors are an [`AppError::Validation`]. The `check` of
    /// `#[input]` does not run, since the request's parts are gone.
    pub fn parse<T: DeserializeOwned + Validate>(&self) -> Result<T, AppError> {
        let encoded = serde_urlencoded::to_string(&self.text)
            .map_err(|error| AppError::Internal(error.into()))?;
        let input: T = crate::input::from_form(encoded.as_bytes())?;
        input
            .validate()
            .map_err(crate::validation::into_app_error)?;
        Ok(input)
    }

    /// The first file of the field `name`.
    pub fn take(&mut self, name: &str) -> Option<Pending> {
        let at = self.files.iter().position(|(seen, _)| seen == name)?;
        Some(self.files.remove(at).1)
    }

    /// Every file of the field `name`, in their order: a rule with `max_count` above 1.
    pub fn take_all(&mut self, name: &str) -> Vec<Pending> {
        let mut taken = Vec::new();
        let mut kept = Vec::with_capacity(self.files.len());
        for (seen, pending) in std::mem::take(&mut self.files) {
            if seen == name {
                taken.push(pending);
            } else {
                kept.push((seen, pending));
            }
        }
        self.files = kept;
        taken
    }

    /// Delete the files not taken now, for a form the app refuses after `read`. Without it they
    /// are deleted in the background when this drops. The first error is returned; the rows of
    /// what failed stay for the maintenance.
    pub async fn discard(self) -> Result<(), StorageError> {
        let mut outcome = Ok(());
        for (_, pending) in self.files {
            if let Err(error) = pending.discard().await
                && outcome.is_ok()
            {
                outcome = Err(error);
            }
        }
        outcome
    }
}

impl Form {
    /// Read the body: each text field into memory (64 KiB each, 1 MiB together), each file in
    /// stream to `storage` under its rule, as a `put`. At most 100 parts, and the body up to
    /// `storage.form_max_mb`: past it, or with a `Content-Length` above it, a 413.
    ///
    /// An error of a field (the size, the type, a file without a rule, too many files, a required
    /// file missing) deletes what the form wrote and reads the rest of the body, up to the limit,
    /// before answering, so the browser gets the page back with the error instead of a reset
    /// connection. On SQLite, read before `db.begin()`, as a `put`.
    pub async fn read(self, storage: &Storage, rules: Rules) -> Result<FormData, AppError> {
        let shared = storage.shared()?.clone();
        for (_, rule) in &rules.files {
            key::check_folder(&rule.folder)?;
        }
        let config = &shared.config;
        let form_max = config.form_max_mb.saturating_mul(MIB);
        let declared = self
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0)
            .max(self.body.size_hint().lower());
        if declared > form_max {
            return Err(too_large(config.form_max_mb));
        }

        let flags = Arc::new(Flags::default());
        let intake = Intake {
            inner: self.body.into_data_stream(),
            flags: flags.clone(),
            read: 0,
            max: form_max,
            idle: Duration::from_secs(config.read_idle_secs.max(1)),
            wait: None,
            yielded: false,
            done: false,
        };
        let mut reader = Reader {
            storage,
            rules,
            multipart: multer::Multipart::new(intake, self.boundary),
            flags,
            file_max: config.max_file_mb.saturating_mul(MIB),
            form_max_mb: config.form_max_mb,
            idle_secs: config.read_idle_secs.max(1),
            text: Vec::new(),
            text_bytes: 0,
            files: Vec::new(),
            parts: 0,
        };
        let outcome = reader.run().await;
        if let Some(fields) = &self.fields {
            *fields.0.lock().unwrap_or_else(|e| e.into_inner()) = reader.text.clone();
        }
        match outcome {
            Ok(()) => Ok(FormData {
                text: reader.text,
                files: reader.files,
            }),
            Err(error) => {
                for (_, pending) in reader.files {
                    if let Err(cleanup) = pending.discard().await {
                        tracing::debug!(
                            target: TARGET,
                            "a form's file was not deleted now ({cleanup}); the maintenance \
                             deletes it when its row expires"
                        );
                    }
                }
                Err(error)
            }
        }
    }
}

fn too_large(form_max_mb: u64) -> AppError {
    AppError::PayloadTooLarge(format!("the form is larger than {form_max_mb} MB"))
}

/// The sentence of a file past the field's `max_count`.
fn too_many_files(most: usize) -> String {
    match crate::i18n::current() {
        Some(locale) => locale.t_n(
            crate::i18n::key!("rwfw.storage.too_many_files"),
            i64::try_from(most).unwrap_or(i64::MAX),
            &[],
        ),
        None if most == 1 => "send one file".to_string(),
        None => format!("send at most {most} files"),
    }
}

/// How a part went wrong: on its field (the rest of the body is read before the answer), or for
/// the whole request (answered at once).
enum Failure {
    Field(String, String),
    Stop(AppError),
}

struct Reader<'a> {
    storage: &'a Storage,
    rules: Rules,
    multipart: multer::Multipart<'static>,
    flags: Arc<Flags>,
    file_max: u64,
    form_max_mb: u64,
    idle_secs: u64,
    text: Vec<(String, String)>,
    text_bytes: usize,
    files: Vec<(String, Pending)>,
    parts: usize,
}

/// A field's [`multer::Field`], lent to the `put`'s stream and taken back after it, so the
/// reader reads what the `put` left of it.
type FieldSlot = Arc<Mutex<Option<multer::Field<'static>>>>;

impl Reader<'_> {
    async fn run(&mut self) -> Result<(), AppError> {
        loop {
            let mut field = match self.next_field().await {
                Ok(Some(field)) => field,
                Ok(None) => break,
                Err(error) => return Err(error),
            };
            self.parts += 1;
            if self.parts > PARTS_MAX {
                if self.skip(&mut field).await {
                    drop(field);
                    self.drain().await;
                }
                return Err(AppError::PayloadTooLarge(format!(
                    "the form has more than {PARTS_MAX} parts"
                )));
            }
            let part = part_of(field.headers())?;
            let outcome = match part.filename {
                None => self.text_part(part.name, field).await,
                Some(filename) => self.file_part(part.name, filename, field).await,
            };
            match outcome {
                Ok(()) => {}
                Err(Failure::Field(name, message)) => {
                    self.drain().await;
                    return Err(AppError::Validation(HashMap::from([(name, vec![message])])));
                }
                Err(Failure::Stop(error)) => return Err(error),
            }
        }
        let missing: HashMap<String, Vec<String>> = self
            .rules
            .files
            .iter()
            .filter(|(name, rule)| {
                !rule.optional && !self.files.iter().any(|(seen, _)| seen == name)
            })
            .map(|(name, _)| {
                (
                    name.clone(),
                    vec![field_text(
                        crate::i18n::key!("rwfw.storage.required"),
                        REQUIRED,
                    )],
                )
            })
            .collect();
        if !missing.is_empty() {
            return Err(AppError::Validation(missing));
        }
        Ok(())
    }

    /// The next part. It starts where the last one ended (the reader reads every field to its
    /// end), so the boundary and the headers come within [`PART_HEAD_MAX`] more bytes: past
    /// them, `multer` would keep buffering a part's headers, or a preamble, up to the limit.
    async fn next_field(&mut self) -> Result<Option<multer::Field<'static>>, AppError> {
        let read = self.flags.read.load(Ordering::SeqCst);
        self.flags
            .budget
            .store(read.saturating_add(PART_HEAD_MAX), Ordering::SeqCst);
        let field = self.multipart.next_field().await;
        self.flags.budget.store(u64::MAX, Ordering::SeqCst);
        field.map_err(|error| self.body_error(&error))
    }

    /// The error of a body that stopped: over the limit, idle, cut or malformed.
    fn body_error(&self, error: &dyn std::fmt::Display) -> AppError {
        if self.flags.over.load(Ordering::SeqCst) {
            return too_large(self.form_max_mb);
        }
        if self.flags.stalled.load(Ordering::SeqCst) {
            return AppError::BadRequest(format!(
                "the form stopped arriving for {} s",
                self.idle_secs
            ));
        }
        if self.flags.headers_over.load(Ordering::SeqCst) {
            return AppError::BadRequest(
                "a part of the form has headers longer than 1 MiB".to_string(),
            );
        }
        AppError::BadRequest(format!("the form's body could not be read: {error}"))
    }

    /// The next piece of a field; `Stop` when the body failed.
    async fn chunk(&self, field: &mut multer::Field<'static>) -> Result<Option<Bytes>, Failure> {
        match field.chunk().await {
            Ok(chunk) => {
                self.flags.progress.fetch_add(1, Ordering::SeqCst);
                Ok(chunk)
            }
            Err(error) => Err(Failure::Stop(self.body_error(&error))),
        }
    }

    /// Read the rest of a field and throw it away; `false` when the body failed.
    async fn skip(&self, field: &mut multer::Field<'static>) -> bool {
        loop {
            match self.chunk(field).await {
                Ok(Some(_)) => {}
                Ok(None) => return true,
                Err(_) => return false,
            }
        }
    }

    /// An error of the field, once the rest of it is read.
    async fn refuse(
        &self,
        field: &mut multer::Field<'static>,
        name: String,
        message: String,
    ) -> Result<(), Failure> {
        self.skip(field).await;
        Err(Failure::Field(name, message))
    }

    /// A text field's value, within the limits: `Ok(Err(message))` past one of them (the rest
    /// of the field read and thrown away), or for bytes that are not UTF-8.
    async fn text_value(
        &mut self,
        field: &mut multer::Field<'static>,
    ) -> Result<Result<String, &'static str>, Failure> {
        let mut value = Vec::new();
        while let Some(chunk) = self.chunk(field).await? {
            value.extend_from_slice(&chunk);
            let over = if value.len() > TEXT_MAX {
                Some(TEXT_TOO_LONG)
            } else if self.text_bytes + value.len() > TEXT_TOTAL_MAX {
                Some(TEXT_TOTAL)
            } else {
                None
            };
            if let Some(message) = over {
                drop(value);
                self.skip(field).await;
                return Ok(Err(message));
            }
        }
        let Ok(value) = String::from_utf8(value) else {
            return Ok(Err(NOT_UTF8));
        };
        self.text_bytes += value.len();
        Ok(Ok(value))
    }

    async fn text_part(
        &mut self,
        name: String,
        mut field: multer::Field<'static>,
    ) -> Result<(), Failure> {
        match self.text_value(&mut field).await? {
            Ok(value) => {
                self.text.push((name, value));
                Ok(())
            }
            Err(message) => {
                let key = match message {
                    TEXT_TOO_LONG => crate::i18n::key!("rwfw.storage.text_too_long"),
                    TEXT_TOTAL => crate::i18n::key!("rwfw.storage.text_total"),
                    _ => crate::i18n::key!("rwfw.storage.not_utf8"),
                };
                Err(Failure::Field(name, field_text(key, message)))
            }
        }
    }

    async fn file_part(
        &mut self,
        name: String,
        filename: String,
        mut field: multer::Field<'static>,
    ) -> Result<(), Failure> {
        // A file input left empty sends a part with an empty name and no byte (`multer` may
        // hand an empty piece first).
        let first = if filename.is_empty() {
            loop {
                match self.chunk(&mut field).await? {
                    None => return Ok(()),
                    Some(chunk) if chunk.is_empty() => continue,
                    Some(chunk) => break Some(chunk),
                }
            }
        } else {
            None
        };
        let Some(rule) = self.rules.get(&name).cloned() else {
            let message = field_text(crate::i18n::key!("rwfw.storage.no_rule"), NO_RULE);
            return self.refuse(&mut field, name, message).await;
        };
        let count = self.files.iter().filter(|(seen, _)| *seen == name).count();
        if count >= rule.max_count {
            let message = too_many_files(rule.max_count);
            return self.refuse(&mut field, name, message).await;
        }
        let given = field
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let mime = match direct::declared_type(&given, &filename) {
            Ok(mime) => mime,
            Err(error) => return self.refuse(&mut field, name, error.field_message()).await,
        };
        if !direct::allows(&rule.types, &mime) {
            let message = StorageError::TypeNotAllowed(mime).field_message();
            return self.refuse(&mut field, name, message).await;
        }

        let slot: FieldSlot = Arc::new(Mutex::new(Some(field)));
        let stream = field_stream(first, slot.clone(), self.flags.clone());
        let mut put = Put::new(&rule.folder, Body::from_byte_stream(stream))
            .content_type(&mime)
            .max_bytes(rule.max_bytes.unwrap_or(self.file_max));
        if !filename.is_empty() {
            put = put.filename(&filename);
        }
        let stored = self.storage.put(put).await;
        // What the `put` did not read of the field (all of it past the limit), before the next.
        let left = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        match stored {
            Ok(pending) if pending.size() == 0 => {
                let _ = pending.discard().await;
                Err(Failure::Field(name, StorageError::Empty.field_message()))
            }
            Ok(pending) => {
                self.files.push((name, pending));
                Ok(())
            }
            Err(error) => {
                let body_failed = self.flags.over.load(Ordering::SeqCst)
                    || self.flags.stalled.load(Ordering::SeqCst)
                    || self.flags.failed.load(Ordering::SeqCst);
                if body_failed {
                    Err(Failure::Stop(self.body_error(&error)))
                } else if error.is_field_error() {
                    if let Some(mut field) = left {
                        self.skip(&mut field).await;
                    }
                    Err(Failure::Field(name, error.field_message()))
                } else {
                    Err(Failure::Stop(AppError::from(error)))
                }
            }
        }
    }

    /// Read the rest of the body and throw it away, up to the limit, keeping the text fields
    /// that fit for `old`. A body that fails, stops or passes the limit ends it.
    async fn drain(&mut self) {
        loop {
            let mut field = match self.next_field().await {
                Ok(Some(field)) => field,
                _ => return,
            };
            self.parts += 1;
            let text = self.parts <= PARTS_MAX
                && part_of(field.headers()).is_ok_and(|part| part.filename.is_none());
            if !text {
                if !self.skip(&mut field).await {
                    return;
                }
                continue;
            }
            let name = part_of(field.headers())
                .map(|part| part.name)
                .unwrap_or_default();
            match self.text_value(&mut field).await {
                Ok(Ok(value)) => self.text.push((name, value)),
                Ok(Err(_)) => {}
                Err(_) => return,
            }
        }
    }
}

/// A part's `Content-Disposition`: its name, and the file's name when it is a file (a
/// `filename` or `filename*` parameter, even empty).
pub(crate) struct Part {
    pub(crate) name: String,
    pub(crate) filename: Option<String>,
}

/// One `Content-Disposition: form-data` with a `name`, read as the CSRF check reads the first
/// part, a `\` of a quoted value kept (browsers leave it in a file's name). The `%22`, `%0D` and
/// `%0A` browsers write for `"`, CR and LF come back; `filename*` (RFC 5987, UTF-8) wins over
/// `filename`. Anything else is a 400.
pub(crate) fn part_of(headers: &HeaderMap) -> Result<Part, AppError> {
    let refused =
        || AppError::BadRequest("a part of the form has no valid Content-Disposition".into());
    let mut values = headers.get_all(CONTENT_DISPOSITION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return Err(refused());
    };
    let value = std::str::from_utf8(value.as_bytes()).map_err(|_| refused())?;
    let params = crate::csrf::disposition_params(value, true).ok_or_else(refused)?;
    let param = |key: &str| {
        params
            .iter()
            .find_map(|(seen, value)| (seen == key).then_some(value.as_str()))
    };
    let name = param("name")
        .filter(|name| !name.is_empty())
        .ok_or_else(refused)?;
    let extended = param("filename*");
    let plain = param("filename");
    let filename = match (extended, plain) {
        (None, None) => None,
        (Some(extended), plain) => Some(
            ext_value(extended)
                .or_else(|| plain.map(unescape))
                .unwrap_or_default(),
        ),
        (None, Some(plain)) => Some(unescape(plain)),
    };
    Ok(Part {
        name: unescape(name),
        filename,
    })
}

/// What browsers escape in a part's name and file name.
fn unescape(value: &str) -> String {
    value
        .replace("%22", "\"")
        .replace("%0D", "\r")
        .replace("%0A", "\n")
}

/// RFC 5987 `UTF-8'<language>'<percent-encoded>`; another charset is `None`.
fn ext_value(value: &str) -> Option<String> {
    let (charset, rest) = value.split_once('\'')?;
    let (_, encoded) = rest.split_once('\'')?;
    if !charset.eq_ignore_ascii_case("utf-8") {
        return None;
    }
    percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .ok()
        .map(|value| value.into_owned())
}

/// A file part's bytes for the `put`: `first`, if read already, then the rest of the field,
/// which stays in `slot` for the reader after the `put`.
fn field_stream(first: Option<Bytes>, slot: FieldSlot, flags: Arc<Flags>) -> ByteStream {
    let head = futures_util::stream::iter(first.map(Ok));
    let rest = futures_util::stream::poll_fn(move |cx| {
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        let Some(field) = slot.as_mut() else {
            return Poll::Ready(None);
        };
        match Pin::new(field).poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                flags.progress.fetch_add(1, Ordering::SeqCst);
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(error))) => {
                flags.failed.store(true, Ordering::SeqCst);
                Poll::Ready(Some(Err(StorageError::Io(std::io::Error::other(
                    error.to_string(),
                )))))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    });
    Box::pin(head.chain(rest))
}

/// What the body's reading saw, for the error a failed part answers.
#[derive(Debug)]
struct Flags {
    /// The body passed `form_max_mb`.
    over: AtomicBool,
    /// The client sent nothing for `read_idle_secs` while the form waited.
    stalled: AtomicBool,
    /// A part's boundary and headers did not come within [`PART_HEAD_MAX`] bytes.
    headers_over: AtomicBool,
    /// A file's bytes failed (the body cut or malformed).
    failed: AtomicBool,
    /// Pieces handed to the form's reader: a wait starts again after one.
    progress: AtomicU64,
    /// The bytes of the body read so far.
    read: AtomicU64,
    /// While `multer` looks for a part's headers, how far it may read.
    budget: AtomicU64,
}

impl Default for Flags {
    fn default() -> Self {
        Self {
            over: AtomicBool::new(false),
            stalled: AtomicBool::new(false),
            headers_over: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            progress: AtomicU64::new(0),
            read: AtomicU64::new(0),
            budget: AtomicU64::new(u64::MAX),
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum IntakeError {
    #[error("the form is over its limit")]
    TooLarge,
    #[error("the form stopped arriving")]
    Stalled,
    #[error("a part's headers are too long")]
    HeadersTooLong,
    #[error(transparent)]
    Body(axum::Error),
}

/// The request body as `multer` reads it: counted against `form_max_mb`, one frame at a time,
/// and idle for at most `read_idle_secs` while the reader waits.
///
/// `multer` pulls every frame that is ready into its buffer: without the pause after each one,
/// a client faster than the disk (or S3) would fill the memory up to the limit. The pause is a
/// `Pending` that wakes the task at once, so `multer` serves what it has and asks again.
///
/// The idle clock runs only while the reader waits with nothing in hand: it starts again after
/// each frame and after each piece the reader takes, so a slow disk or provider, which stops
/// reading, never counts as a silent client.
struct Intake {
    inner: axum::body::BodyDataStream,
    flags: Arc<Flags>,
    read: u64,
    max: u64,
    idle: Duration,
    /// The idle clock, and the reader's progress when it started.
    wait: Option<(Pin<Box<tokio::time::Sleep>>, u64)>,
    yielded: bool,
    done: bool,
}

impl Stream for Intake {
    type Item = Result<Bytes, IntakeError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        if this.yielded {
            this.yielded = false;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        // More than a frame may be in hand already (`TestRequest` sends the body in one): the
        // budget refuses only to read further.
        if this.read >= this.flags.budget.load(Ordering::SeqCst) {
            this.flags.headers_over.store(true, Ordering::SeqCst);
            this.done = true;
            return Poll::Ready(Some(Err(IntakeError::HeadersTooLong)));
        }
        match Pin::new(&mut this.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                this.wait = None;
                this.read += chunk.len() as u64;
                this.flags.read.store(this.read, Ordering::SeqCst);
                if this.read > this.max {
                    this.flags.over.store(true, Ordering::SeqCst);
                    this.done = true;
                    return Poll::Ready(Some(Err(IntakeError::TooLarge)));
                }
                this.yielded = true;
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(error))) => {
                this.done = true;
                Poll::Ready(Some(Err(IntakeError::Body(error))))
            }
            Poll::Ready(None) => {
                this.done = true;
                Poll::Ready(None)
            }
            Poll::Pending => {
                let progress = this.flags.progress.load(Ordering::SeqCst);
                let fresh = match &this.wait {
                    Some((_, since)) => *since != progress,
                    None => true,
                };
                if fresh {
                    this.wait = Some((Box::pin(tokio::time::sleep(this.idle)), progress));
                }
                let Some((sleep, _)) = this.wait.as_mut() else {
                    return Poll::Pending;
                };
                if sleep.as_mut().poll(cx).is_ready() {
                    this.flags.stalled.store(true, Ordering::SeqCst);
                    this.done = true;
                    return Poll::Ready(Some(Err(IntakeError::Stalled)));
                }
                Poll::Pending
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disposition(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_DISPOSITION,
            axum::http::HeaderValue::from_bytes(value.as_bytes()).unwrap(),
        );
        headers
    }

    fn part(value: &str) -> Option<(String, Option<String>)> {
        part_of(&disposition(value))
            .ok()
            .map(|part| (part.name, part.filename))
    }

    #[test]
    fn a_part_is_a_file_with_a_filename_or_a_filename_star() {
        assert_eq!(
            part(r#"form-data; name="title""#),
            Some(("title".into(), None))
        );
        assert_eq!(part("form-data; name=title"), Some(("title".into(), None)));
        assert_eq!(
            part(r#"form-data; name="cover"; filename="capa.png""#),
            Some(("cover".into(), Some("capa.png".into())))
        );
        assert_eq!(
            part(r#"form-data; name="cover"; filename="""#),
            Some(("cover".into(), Some(String::new())))
        );
        assert_eq!(
            part("form-data; name=cover; filename*=UTF-8''relat%C3%B3rio.pdf"),
            Some(("cover".into(), Some("relatório.pdf".into())))
        );
        // `filename*` wins; a charset other than UTF-8 falls back to `filename`.
        assert_eq!(
            part(r#"form-data; name=a; filename="b.txt"; filename*=UTF-8''c.txt"#),
            Some(("a".into(), Some("c.txt".into())))
        );
        assert_eq!(
            part(r#"form-data; name=a; filename="b.txt"; filename*=ISO-8859-1''c.txt"#),
            Some(("a".into(), Some("b.txt".into())))
        );
    }

    #[test]
    fn a_file_name_keeps_what_browsers_send() {
        // A raw UTF-8 name, a backslash, and the escapes of `"`, CR and LF.
        assert_eq!(
            part("form-data; name=\"f\"; filename=\"relatório a\\b %22x%22.pdf\""),
            Some(("f".into(), Some("relatório a\\b \"x\".pdf".into())))
        );
    }

    #[test]
    fn a_part_without_a_valid_disposition_is_refused() {
        assert_eq!(part(r#"attachment; name="a""#), None);
        assert_eq!(part(r#"form-data; filename="a.png""#), None);
        assert_eq!(part(r#"form-data; name="""#), None);
        assert_eq!(part(r#"form-data; name="a"; name="b""#), None);
        assert_eq!(part(r#"form-data; name="a"#), None);
        assert!(part_of(&HeaderMap::new()).is_err());
        let mut twice = disposition(r#"form-data; name="a""#);
        twice.append(
            CONTENT_DISPOSITION,
            axum::http::HeaderValue::from_static(r#"form-data; name="b""#),
        );
        assert!(part_of(&twice).is_err());
    }

    #[tokio::test]
    async fn the_intake_hands_one_frame_at_a_time_and_counts_them() {
        let frames = futures_util::stream::iter(vec![
            Ok::<_, std::io::Error>(Bytes::from_static(b"abc")),
            Ok(Bytes::from_static(b"def")),
        ]);
        let body = axum::body::Body::from_stream(frames);
        let flags = Arc::new(Flags::default());
        let mut intake = Intake {
            inner: body.into_data_stream(),
            flags: flags.clone(),
            read: 0,
            max: 5,
            idle: Duration::from_secs(30),
            wait: None,
            yielded: false,
            done: false,
        };
        let waker = futures_util::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        let mut poll = || Pin::new(&mut intake).poll_next(&mut cx);
        assert!(matches!(poll(), Poll::Ready(Some(Ok(chunk))) if chunk == "abc"));
        // The pause after a frame, so `multer` serves what it has.
        assert!(poll().is_pending());
        assert!(matches!(
            poll(),
            Poll::Ready(Some(Err(IntakeError::TooLarge)))
        ));
        assert!(flags.over.load(Ordering::SeqCst));
        assert!(matches!(poll(), Poll::Ready(None)));
    }

    /// On a clock that only the waits move, so a machine that stops the process for a while does
    /// not show as an idle client.
    #[tokio::test(start_paused = true)]
    async fn the_idle_clock_counts_only_the_wait() {
        let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
        let body = axum::body::Body::from_stream(tokio_stream_of(receiver));
        let flags = Arc::new(Flags::default());
        let idle = Duration::from_millis(1000);
        let mut intake = Intake {
            inner: body.into_data_stream(),
            flags: flags.clone(),
            read: 0,
            max: 1024,
            idle,
            wait: None,
            yielded: false,
            done: false,
        };
        sender.send(Ok(Bytes::from_static(b"a"))).await.unwrap();
        assert!(matches!(intake.next().await, Some(Ok(_))));
        // A wait of 0.4 s, then the reader takes a piece (as after a slow disk), then 0.4 s
        // more: more than the idle time in all, and not idle.
        let short = Duration::from_millis(400);
        assert!(tokio::time::timeout(short, intake.next()).await.is_err());
        flags.progress.fetch_add(1, Ordering::SeqCst);
        assert!(tokio::time::timeout(short, intake.next()).await.is_err());
        assert!(!flags.stalled.load(Ordering::SeqCst));
        // The idle time without anything: stalled.
        let started = tokio::time::Instant::now();
        assert!(matches!(
            intake.next().await,
            Some(Err(IntakeError::Stalled))
        ));
        assert!(started.elapsed() >= Duration::from_millis(500));
        assert!(flags.stalled.load(Ordering::SeqCst));
        drop(sender);
    }

    fn tokio_stream_of(
        mut receiver: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
    ) -> impl Stream<Item = Result<Bytes, std::io::Error>> {
        futures_util::stream::poll_fn(move |cx| receiver.poll_recv(cx))
    }
}
