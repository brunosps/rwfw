//! Notifications (R26): a type with `#[notification]` says through which channels it goes to
//! each recipient (the bell, the mail, a channel of the app) and what each one shows.
//! `state.notify.send_in(&db, to, notification)` writes the bell's rows and enqueues the other
//! channels in the sender's transaction, and tells the user's open tabs at the commit. The
//! guide is `docs/NOTIFICATIONS.md` (`rwfw docs notifications`).

mod api;
pub(crate) mod bell;
pub(crate) mod channel;
mod config;
pub(crate) mod database;
mod job;
pub(crate) mod mail;
pub(crate) mod maintain;
pub(crate) mod prefs;
pub(crate) mod recorder;
mod send;

use std::marker::PhantomData;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use channel::{Channel, NotifyContext, NotifyFailure, To};
pub use config::NotificationsConfig;
pub use database::{BadMark, DatabaseMessage, Feed, FeedPage, Mark, Read, StoredNotification};
pub use job::NotificationJob;
pub use mail::{MailMessage, MailOut, MailTo, NotificationMail};
pub use prefs::{CatalogEntry, Origin, Preference};
pub use send::{Notifications, OptedOut, Sent};

/// `#[notification(name = "module.notification", ..)]` on an `impl Notification for T` block.
pub use rwfw_macros::notification;

use crate::config::AppConfig;
use crate::error::AppError;
use crate::mail::Address;
use crate::scope::Scope;

/// The channel of the bell: a row in `rwfw_notifications`.
pub const DATABASE: &str = "database";
/// The channel of the mail, through `state.mail` (R22).
pub const MAIL: &str = "mail";

/// A notification: the facts it carries, the channels it goes through for each recipient, and
/// what each channel shows. Write the `impl` with `#[notification(name = "..")]`, which sets
/// `NAME`, `JOB_NAME`, `MANDATORY`, `WHEN` and `options`, and registers the type.
///
/// The value travels in a job to the channels outside the database: keep ids in it, not
/// personal data, and give a new field `#[serde(default)]` for the jobs already queued.
pub trait Notification: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The stable name, `<module>.<notification>`: in each row, preference and job.
    const NAME: &'static str;
    /// `notification:<name>`.
    const JOB_NAME: &'static str;
    /// It goes out whatever the recipient's preferences say: security, a failed payment.
    const MANDATORY: bool = false;
    /// Whether the notification is on in an app, from its config: off, `send_in` does nothing.
    const WHEN: Option<fn(&AppConfig) -> bool> = None;

    fn options() -> NotifyOptions;

    /// The channels for this recipient, from the value and the recipient alone: no database,
    /// no clock. What changes before the worker runs goes in [`should_send`](Self::should_send).
    fn via(&self, to: &Recipient) -> Via<Self>;

    /// The bell's row. Called only when `via` has `database` and the recipient is a user, in
    /// the recipient's language: `i18n::current()` is the locale to translate with.
    fn to_database(&self, to: &Recipient) -> DatabaseMessage {
        let _ = to;
        unreachable!(
            "notification {}: #[notification] writes to_database's marker only when the impl \
             has it",
            Self::NAME
        )
    }

    /// The mail, in the worker, with the address found, in the recipient's language too.
    fn to_mail(&self, to: &MailTo) -> MailOut {
        let _ = to;
        unreachable!(
            "notification {}: #[notification] writes to_mail's marker only when the impl has it",
            Self::NAME
        )
    }

    /// The last check in the worker, before each channel outside the database: is the order
    /// still shipped? It reads through `ctx.db()`; `false` skips the channel.
    fn should_send(
        &self,
        to: &Recipient,
        ctx: &NotifyContext<'_>,
    ) -> impl Future<Output = Result<bool, AppError>> + Send {
        async move {
            let _ = (self, to, ctx);
            Ok(true)
        }
    }
}

/// Why a job of a notification sent nothing: it ends without an error, logged at `info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Skip {
    /// The recipient turned the channel off after the send.
    OptedOut,
    /// `should_send` said no.
    ShouldSend,
    /// The user is not in `auth_users`, or the app has no such table.
    NoUser,
    /// `auth.email_confirmation: required`, and the user's address is not confirmed.
    Unconfirmed,
    /// The user's account is blocked. An address fixed with [`Recipient::mail_to`] still gets it.
    Blocked,
    /// A deploy took the channel out of `via`.
    ViaChanged,
    /// `To<C>::to` gave nothing for this recipient.
    NoMessage,
}

impl Skip {
    pub fn as_str(&self) -> &'static str {
        match self {
            Skip::OptedOut => "opted_out",
            Skip::ShouldSend => "should_send",
            Skip::NoUser => "no_user",
            Skip::Unconfirmed => "unconfirmed",
            Skip::Blocked => "blocked",
            Skip::ViaChanged => "via_changed",
            Skip::NoMessage => "no_message",
        }
    }
}

/// What one run of a job of a notification did: `app.notifications().outcomes()`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// The mail went to the queue of the mail (R22), with its id in the ledger.
    Queued(crate::mail::MailId),
    /// A channel of the app sent it.
    Sent,
    Skipped(Skip),
    /// The run failed with this error: another attempt follows, or the job died.
    Failed(String),
}

/// The marker `#[notification]` writes when the `impl` has `to_database`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no `to_database`: write it in its `impl Notification`",
    label = "`.database()` needs `fn to_database`"
)]
pub trait HasToDatabase {}

/// The marker `#[notification]` writes when the `impl` has `to_mail`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no `to_mail`: write it in its `impl Notification`",
    label = "`.mail()` needs `fn to_mail`"
)]
pub trait HasToMail {}

/// The options `#[notification(..)]` sets.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct NotifyOptions {
    /// The queue of the jobs of the channels outside the database: `notifications`.
    pub queue: &'static str,
    /// Runs of each job in all: 5.
    pub attempts: u32,
    pub backoff: Option<Duration>,
    pub timeout: Option<Duration>,
    /// The job's args are cleared when it ends: they hold the recipient, an address for one
    /// without an account. On by default.
    pub sensitive: bool,
    /// Sent with no scope, and why.
    pub unscoped: Option<&'static str>,
    /// The name it had: its queued jobs run, and its preferences count.
    pub renamed_from: Option<&'static str>,
}

impl Default for NotifyOptions {
    fn default() -> Self {
        Self {
            queue: "notifications",
            attempts: 5,
            backoff: None,
            timeout: None,
            sensitive: true,
            unscoped: None,
            renamed_from: None,
        }
    }
}

impl NotifyOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn queue(mut self, queue: &'static str) -> Self {
        self.queue = queue;
        self
    }

    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts;
        self
    }

    pub fn backoff(mut self, backoff: Duration) -> Self {
        self.backoff = Some(backoff);
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn sensitive(mut self, sensitive: bool) -> Self {
        self.sensitive = sensitive;
        self
    }

    pub fn unscoped(mut self, reason: &'static str) -> Self {
        self.unscoped = Some(reason);
        self
    }

    pub fn renamed_from(mut self, name: &'static str) -> Self {
        self.renamed_from = Some(name);
        self
    }
}

/// Who gets a notification: a user of the core, or an address without an account, which only
/// the channels outside the database reach.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipient {
    to: Who,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    locale: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Who {
    User {
        id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mail_to: Option<Address>,
    },
    Email(Address),
}

impl Recipient {
    /// A user of the core: `CurrentUser.id`. The worker reads the address from `auth_users`.
    pub fn user(id: Uuid) -> Self {
        Self {
            to: Who::User { id, mail_to: None },
            locale: None,
        }
    }

    /// An address without an account: the bell skips it.
    pub fn email(address: Address) -> Self {
        Self {
            to: Who::Email(address),
            locale: None,
        }
    }

    /// The language of this recipient: the core keeps none per user. Without it the notification
    /// speaks the sender's (its request, or its `Locale::scope`), or else `app.locale`.
    pub fn locale(mut self, locale: impl Into<String>) -> Self {
        self.locale = Some(locale.into());
        self
    }

    /// The address of the user fixed now, read neither again nor checked for confirmation:
    /// "your password was changed" goes where the account pointed at the time. Nothing on an
    /// address without an account.
    pub fn mail_to(mut self, address: Address) -> Self {
        if let Who::User { mail_to, .. } = &mut self.to {
            *mail_to = Some(address);
        }
        self
    }

    /// The user, when it is one.
    pub fn user_id(&self) -> Option<Uuid> {
        match &self.to {
            Who::User { id, .. } => Some(*id),
            Who::Email(_) => None,
        }
    }

    /// The address without an account, or the one fixed with [`mail_to`](Self::mail_to).
    pub fn address(&self) -> Option<&Address> {
        match &self.to {
            Who::User { mail_to, .. } => mail_to.as_ref(),
            Who::Email(address) => Some(address),
        }
    }

    /// Whether it is an address without an account.
    pub fn is_email(&self) -> bool {
        matches!(self.to, Who::Email(_))
    }

    /// The language set with [`locale`](Self::locale).
    pub fn language(&self) -> Option<&str> {
        self.locale.as_deref()
    }

    /// What makes two recipients one: the user, or the address in lower case.
    pub(crate) fn identity(&self) -> Identity {
        match &self.to {
            Who::User { id, .. } => Identity::User(*id),
            Who::Email(address) => Identity::Email(address.email().to_ascii_lowercase()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Identity {
    User(Uuid),
    Email(String),
}

/// One recipient or many: what `send_in` takes.
pub trait IntoRecipients {
    fn into_recipients(self) -> Vec<Recipient>;
}

impl IntoRecipients for Recipient {
    fn into_recipients(self) -> Vec<Recipient> {
        vec![self]
    }
}

impl<I: IntoIterator<Item = Recipient>> IntoRecipients for I {
    fn into_recipients(self) -> Vec<Recipient> {
        self.into_iter().collect()
    }
}

/// The channels of one recipient: [`database`](Self::database) (the bell),
/// [`mail`](Self::mail) and the app's ([`to`](Self::to)).
pub struct Via<N: ?Sized> {
    pub(crate) database: bool,
    pub(crate) mail: bool,
    pub(crate) channels: Vec<channel::Route<N>>,
    _notification: PhantomData<fn() -> Box<N>>,
}

impl<N: Notification> Default for Via<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<N: Notification> Via<N> {
    /// No channel: nothing for this recipient.
    pub fn new() -> Self {
        Self {
            database: false,
            mail: false,
            channels: Vec::new(),
            _notification: PhantomData,
        }
    }

    /// The bell: a row in `rwfw_notifications`, for a user.
    pub fn database(mut self) -> Self
    where
        N: HasToDatabase,
    {
        self.database = true;
        self
    }

    /// The mail, through the worker and `state.mail`.
    pub fn mail(mut self) -> Self
    where
        N: HasToMail,
    {
        self.mail = true;
        self
    }

    /// A channel of the app, registered with `RwfwApp::notification_channel`.
    pub fn to<C: Channel>(mut self) -> Self
    where
        N: To<C>,
    {
        if !self.channels.iter().any(|route| route.name == C::NAME) {
            self.channels.push(channel::Route::of::<C>());
        }
        self
    }

    /// The names of the channels outside the database: `mail` first, then the app's.
    pub(crate) fn outside(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.mail
            .then_some(MAIL)
            .into_iter()
            .chain(self.channels.iter().map(|route| route.name))
    }
}

/// A notification with how to send it: [`scope`](Self::scope).
pub struct Notify<N> {
    pub(crate) notification: N,
    pub(crate) scope: Option<Scope>,
}

impl<N: Notification> Notify<N> {
    pub fn new(notification: N) -> Self {
        Self {
            notification,
            scope: None,
        }
    }

    /// The scope of the rows and the jobs, where the connection has none (a route outside the
    /// tenant, an `unscoped` job): as `Delivery::scope` of the mail.
    pub fn scope(mut self, scope: Scope) -> Self {
        self.scope = Some(scope);
        self
    }
}

impl<N: Notification> From<N> for Notify<N> {
    fn from(notification: N) -> Self {
        Self::new(notification)
    }
}

/// Why `send_in` or a call of the API refused. Nothing was written: every check runs before
/// the first statement, and the writes go in one block.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NotifyError {
    #[error("notification {0} is not registered: write its impl with #[notification]")]
    NotRegistered(&'static str),
    #[error("notification {name}: {count} recipients, over notifications.max_recipients ({max})")]
    TooManyRecipients {
        name: &'static str,
        count: usize,
        max: usize,
    },
    #[error(
        "notification {name}: the channel {channel} is not registered \
         (RwfwApp::notification_channel)"
    )]
    UnknownChannel {
        name: &'static str,
        channel: &'static str,
    },
    #[error("notification {name}: {reason}")]
    InvalidMessage { name: &'static str, reason: String },
    #[error("notification {name}: its value is {size} bytes as JSON, over 8192")]
    TooLarge { name: &'static str, size: usize },
    #[error("could not encode notification {name}: {source}")]
    Encode {
        name: &'static str,
        source: serde_json::Error,
    },
    #[error("the rwfw_notifications table is missing: run the app's migrate command")]
    NotMigrated,
    #[error("notification {0} is mandatory: it has no preference")]
    Mandatory(String),
    #[error("{0} is not a notification of this app")]
    UnknownNotification(String),
    #[error("{0} is not a channel of this app's notifications")]
    UnknownPreferenceChannel(String),
    #[error(transparent)]
    Queue(#[from] crate::jobs::QueueError),
    #[error(transparent)]
    Bus(#[from] crate::bus::BusError),
    #[error(transparent)]
    Database(#[from] sea_orm::DbErr),
}

/// One notification type in the binary: `#[notification]` makes it; not for other use.
#[doc(hidden)]
pub struct NotificationRegistration {
    pub(crate) name: &'static str,
    pub(crate) mandatory: bool,
    pub(crate) database: bool,
    pub(crate) mail: bool,
    pub(crate) options: fn() -> NotifyOptions,
    pub(crate) when: Option<fn(&AppConfig) -> bool>,
    pub(crate) type_id: fn() -> std::any::TypeId,
}

impl NotificationRegistration {
    pub const fn new<N: Notification>(database: bool, mail: bool) -> Self {
        Self {
            name: N::NAME,
            mandatory: N::MANDATORY,
            database,
            mail,
            options: N::options,
            when: N::WHEN,
            type_id: std::any::TypeId::of::<N>,
        }
    }

    pub(crate) fn renamed_from(&self) -> Option<&'static str> {
        (self.options)().renamed_from
    }

    pub(crate) fn is_on(&self, config: &AppConfig) -> bool {
        self.when.is_none_or(|when| when(config))
    }
}

inventory::collect!(NotificationRegistration);

/// Every notification type the binary links.
pub(crate) fn registrations() -> impl Iterator<Item = &'static NotificationRegistration> {
    inventory::iter::<NotificationRegistration>.into_iter()
}

/// The counter of [`new_id`]: two ids of one millisecond, or of a test's frozen clock, still
/// sort in the order they were made.
static ID_CONTEXT: std::sync::Mutex<uuid::ContextV7> =
    std::sync::Mutex::new(uuid::ContextV7::new());

/// A new id at `now`, the app clock's time: UUIDv7, so the newest sorts last.
pub(crate) fn new_id(now: chrono::DateTime<chrono::Utc>) -> Uuid {
    let context = ID_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let timestamp = uuid::Timestamp::from_unix(
        &*context,
        now.timestamp().max(0) as u64,
        now.timestamp_subsec_nanos(),
    );
    Uuid::new_v7(timestamp)
}

/// The pattern of the framework's channel of a user's bell.
pub(crate) const BELL_CHANNEL: &str = "rwfw.notifications.{user}";

/// Whether a notification that is on has a row in the bell: the channel and the routes exist
/// only then, so an app without a bell serves no live page for it.
pub(crate) fn any_database(config: &crate::config::AppConfig) -> bool {
    registrations().any(|registration| registration.database && registration.is_on(config))
}

/// The framework's channel of a user's bell.
pub(crate) fn user_channel(user: Uuid) -> String {
    format!("rwfw.notifications.{user}")
}
