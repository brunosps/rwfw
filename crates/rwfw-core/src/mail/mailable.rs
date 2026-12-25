//! The [`Mailable`] trait and what its methods get and return.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::{Envelope, MailId, Value};
use crate::app::AppState;
use crate::jobs::MissingService;
use crate::scope::{Scope, ScopedDb};

/// One kind of e-mail: a type with the mail's data, which go in the job, and an
/// `impl Mailable` marked with `#[mailable(name = "..")]`. The guide is `docs/MAIL.md`.
///
/// ```ignore
/// #[derive(Serialize, Deserialize)]
/// pub struct Receipt {
///     pub to: Address,
///     pub order_id: Uuid,
/// }
///
/// #[mailable(name = "billing.receipt")]
/// impl Mailable for Receipt {
///     fn envelope(&self) -> Envelope {
///         Envelope::to(self.to.clone()).subject("Your receipt")
///     }
///
///     async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
///         let order = orders::find(ctx.db(), self.order_id).await?;
///         Ok(context! { order })
///     }
///
///     fn preview() -> Self {
///         Receipt { to: Address::parse("ana@example.com").unwrap(), order_id: Uuid::nil() }
///     }
/// }
/// ```
///
/// `#[mailable]` writes `NAME`, `JOB_NAME`, `HAS_FAILED` and `options`, and registers the job
/// `mail:<name>` that sends it.
pub trait Mailable: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The stable name: segments of `[a-z0-9_-]` joined by `.`, `<module>.<mail>`.
    const NAME: &'static str;
    /// `mail:` and the name: the job that sends it.
    const JOB_NAME: &'static str;
    /// Whether the block has a `failed`: the job's death then runs it.
    const HAS_FAILED: bool;
    /// Whether the mail is on in an app, from its config (`#[mailable(when = path::to::fn)]`):
    /// an off mail registers no job and asks for no transport, `app.url`, template or worker,
    /// and `send_in` refuses it (`MailSendError::Off`). `None`: always on.
    const WHEN: Option<fn(&crate::config::AppConfig) -> bool> = None;

    fn options() -> MailOptions;

    /// Recipients, subject, sender and headers, from the value alone: it runs at the enqueue,
    /// to check and to write the ledger, and again in the worker.
    fn envelope(&self) -> Envelope;

    /// The template's context, in the worker, at each attempt: where the mail reads the
    /// database and makes its attachments. The worker commits `ctx.db()` before the transport.
    fn context(
        &self,
        ctx: &mut MailContext,
    ) -> impl Future<Output = Result<Value, MailError>> + Send;

    /// A value to show the mail with: `/__rwfw/mail` and the tests.
    fn preview() -> Self;

    /// The name the ledger keeps: the Mailable's. The framework's notification mail keeps the
    /// notification's.
    #[doc(hidden)]
    fn __ledger_name(&self) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(Self::NAME)
    }

    /// The language of the templates (`pt-BR` finds `receipt.pt-BR.html.j2`, then
    /// `receipt.pt.html.j2`, then `receipt.html.j2`). `None` takes the locale of the request
    /// that enqueued the mail, then `app.locale` (`docs/I18N.md`).
    fn locale(&self) -> Option<String> {
        None
    }

    /// Runs when the mail dies: no attempts left, its `expire`, refused, or
    /// `MailError::fatal`. `failure.maybe_delivered()` says it may have arrived anyway.
    fn failed(
        self,
        ctx: &MailContext,
        failure: MailFailure,
    ) -> impl Future<Output = Result<(), MailError>> + Send {
        async move {
            let _ = (self, ctx, failure);
            Ok(())
        }
    }
}

/// What to do when the mail may have arrived and the transport did not say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnUncertain {
    /// Send again: the recipient may get two copies.
    Resend,
    /// Do not send again: the mail is `uncertain`, and `failed` runs with `maybe_delivered()`.
    Skip,
}

/// The options of a Mailable, as `#[mailable(..)]` sets them.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct MailOptions {
    /// The templates' path without the extension: `billing/mail/receipt`.
    pub template: &'static str,
    pub queue: &'static str,
    /// The data leave the log, the CLI and the job's row when the mail ends.
    pub sensitive: bool,
    /// With `sensitive`, whether the subject goes to the ledger.
    pub ledger_subject: bool,
    pub attempts: u32,
    /// Each attempt's deadline: the `context`, the rendering and the transports.
    pub timeout: Duration,
    /// A mail not sent this long after its `run_at` dies with `expired`.
    pub expire: Duration,
    pub on_uncertain: OnUncertain,
    /// The mail runs with `Scope::unscoped(reason)`.
    pub unscoped: Option<&'static str>,
}

impl MailOptions {
    /// The defaults, with the templates at `template`.
    pub const fn new(template: &'static str) -> Self {
        Self {
            template,
            queue: "mail",
            sensitive: true,
            ledger_subject: false,
            attempts: 10,
            timeout: Duration::from_secs(300),
            expire: Duration::from_secs(24 * 3600),
            on_uncertain: OnUncertain::Resend,
            unscoped: None,
        }
    }

    pub fn queue(mut self, queue: &'static str) -> Self {
        self.queue = queue;
        self
    }

    pub fn sensitive(mut self, sensitive: bool) -> Self {
        self.sensitive = sensitive;
        self
    }

    pub fn ledger_subject(mut self, ledger_subject: bool) -> Self {
        self.ledger_subject = ledger_subject;
        self
    }

    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts.max(1);
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn expire(mut self, expire: Duration) -> Self {
        self.expire = expire;
        self
    }

    pub fn on_uncertain(mut self, on_uncertain: OnUncertain) -> Self {
        self.on_uncertain = on_uncertain;
        self
    }

    pub fn unscoped(mut self, reason: &'static str) -> Self {
        self.unscoped = Some(reason);
        self
    }
}

/// The template path a Mailable's name gives: the first segment is the module, the rest, with
/// `.` as `/`, the file under `mail/`. `billing.invoice.overdue` → `billing/mail/invoice/overdue`.
pub fn template_of(name: &str) -> String {
    match name.split_once('.') {
        Some((module, rest)) => format!("{module}/mail/{}", rest.replace('.', "/")),
        None => format!("mail/{name}"),
    }
}

/// A file attached in `context`.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub(crate) name: String,
    pub(crate) mime: String,
    pub(crate) bytes: Vec<u8>,
}

impl Attachment {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn mime(&self) -> &str {
        &self.mime
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// What `context` and `failed` get: the job's database and scope, the app's services, and the
/// mail's attachments.
pub struct MailContext {
    pub(crate) state: AppState,
    pub(crate) db: ScopedDb,
    pub(crate) mail_id: MailId,
    pub(crate) attempt: u32,
    pub(crate) locale: Option<String>,
    pub(crate) attachments: Vec<Attachment>,
    pub(crate) preview: bool,
}

impl MailContext {
    /// The mail is only shown (`/__rwfw/mail`, a test of its preview): its value is an example, and
    /// what `context` writes rolls back.
    pub fn is_preview(&self) -> bool {
        self.preview
    }

    /// The app's state: config, views, clock, `state.mail`.
    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// The job's database, with the scope of whoever sent the mail. The worker commits it
    /// after `context` returns, before the transport: a write here stays even when the send
    /// fails, and runs again at each attempt.
    pub fn db(&self) -> &ScopedDb {
        &self.db
    }

    pub fn scope(&self) -> &Scope {
        self.db.scope()
    }

    pub fn mail_id(&self) -> MailId {
        self.mail_id
    }

    /// This attempt, from 1.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    /// The language the templates are rendered in, normalized (`pt-BR`).
    pub fn locale(&self) -> Option<&str> {
        self.locale.as_deref()
    }

    /// A service the app gave with `RwfwApp::provide`.
    pub fn get<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, MissingService> {
        self.state.get::<T>()
    }

    /// Attach a file: `ctx.attach("receipt.pdf", "application/pdf", bytes)`. Past
    /// `mail.max_attachments_mb` in all, the mail dies with `too_large`.
    pub fn attach(
        &mut self,
        name: impl Into<String>,
        mime: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) {
        let name: String = name
            .into()
            .chars()
            .map(|c| match c {
                '\r' | '\n' | '/' | '\\' | '"' => '_',
                c => c,
            })
            .collect();
        self.attachments.push(Attachment {
            name,
            mime: mime.into(),
            bytes: bytes.into(),
        });
    }

    /// The attachments so far.
    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
}

impl fmt::Debug for MailContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailContext")
            .field("mail_id", &self.mail_id)
            .field("attempt", &self.attempt)
            .field("locale", &self.locale)
            .field("attachments", &self.attachments.len())
            .finish_non_exhaustive()
    }
}

/// What `context` and `failed` return when they do not succeed. Any error converts with `?`:
/// the attempt fails and the mail is tried again. It does not implement `std::error::Error`, so
/// that `?` takes any error.
pub struct MailError {
    pub(crate) kind: MailErrorKind,
}

pub(crate) enum MailErrorKind {
    /// Give the mail up: `skipped`, no `failed`.
    Skip(String),
    /// The mail dies now, with `failed`.
    Fatal(String),
    Error(anyhow::Error),
}

impl MailError {
    /// Give the mail up: the ledger says `skipped` with `reason`, the job completes, and
    /// `failed` does not run. The order was cancelled before its receipt went out.
    pub fn skip(reason: impl Into<String>) -> Self {
        Self {
            kind: MailErrorKind::Skip(reason.into()),
        }
    }

    /// The mail dies now, with the reason `fatal`, and `failed` runs.
    pub fn fatal(reason: impl fmt::Display) -> Self {
        Self {
            kind: MailErrorKind::Fatal(reason.to_string()),
        }
    }

    /// An error with this text: the attempt fails and the mail is tried again.
    pub fn msg(message: impl fmt::Display + fmt::Debug + Send + Sync + 'static) -> Self {
        Self {
            kind: MailErrorKind::Error(anyhow::Error::msg(message)),
        }
    }
}

impl<E: Into<anyhow::Error>> From<E> for MailError {
    fn from(error: E) -> Self {
        Self {
            kind: MailErrorKind::Error(error.into()),
        }
    }
}

impl fmt::Display for MailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            MailErrorKind::Skip(reason) => write!(f, "skipped: {reason}"),
            MailErrorKind::Fatal(reason) => f.write_str(reason),
            MailErrorKind::Error(error) => write!(f, "{error:#}"),
        }
    }
}

impl fmt::Debug for MailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            MailErrorKind::Skip(reason) => write!(f, "MailError::skip({reason:?})"),
            MailErrorKind::Fatal(reason) => write!(f, "MailError::fatal({reason:?})"),
            MailErrorKind::Error(error) => write!(f, "MailError({error:?})"),
        }
    }
}

/// Why a mail died.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailReason {
    /// No attempts left.
    Attempts,
    /// Every recipient refused, or the message refused by every transport.
    Rejected,
    /// The attachments or the message are larger than the transports take.
    TooLarge,
    /// `MailError::fatal` in `context`.
    Fatal,
    /// Not sent within its `expire`.
    Expired,
    /// It may have been sent, and `on_uncertain = "skip"` did not send it again.
    Uncertain,
    /// Its job lost its lease too many times.
    Lost,
}

impl FailReason {
    /// As the ledger's `reason` keeps it.
    pub fn as_str(&self) -> &'static str {
        match self {
            FailReason::Attempts => "attempts",
            FailReason::Rejected => "rejected",
            FailReason::TooLarge => "too_large",
            FailReason::Fatal => "fatal",
            FailReason::Expired => "expired",
            FailReason::Uncertain => "uncertain",
            FailReason::Lost => "lost",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "attempts" => FailReason::Attempts,
            "rejected" => FailReason::Rejected,
            "too_large" => FailReason::TooLarge,
            "fatal" => FailReason::Fatal,
            "expired" => FailReason::Expired,
            "uncertain" => FailReason::Uncertain,
            "lost" => FailReason::Lost,
            _ => return None,
        })
    }
}

impl fmt::Display for FailReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What `failed` learns of the death.
#[derive(Debug, Clone)]
pub struct MailFailure {
    pub(crate) reason: FailReason,
    pub(crate) maybe_delivered: bool,
    pub(crate) error: Option<String>,
    pub(crate) attempt: u32,
}

impl MailFailure {
    pub fn reason(&self) -> FailReason {
        self.reason
    }

    /// The mail may have arrived: a transport went silent after the end of the message. Mark
    /// what the mail was for instead of undoing it.
    pub fn maybe_delivered(&self) -> bool {
        self.maybe_delivered
    }

    /// The last error, without the addresses.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The attempts made.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_comes_from_the_name() {
        assert_eq!(template_of("billing.receipt"), "billing/mail/receipt");
        assert_eq!(
            template_of("billing.invoice.overdue"),
            "billing/mail/invoice/overdue"
        );
        assert_eq!(
            template_of("user-billing.receipt"),
            "user-billing/mail/receipt"
        );
        assert_eq!(template_of("app.welcome"), "app/mail/welcome");
    }
}
