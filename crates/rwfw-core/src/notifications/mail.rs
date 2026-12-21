//! The mail of a notification: [`MailOut`], what `to_mail` gives, and [`MailTo`], where it
//! goes.

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::mail::{
    Address, Delivery, Envelope, Mail, MailContext, MailError, MailId, MailSendError, Mailable,
    Value, context, mailable,
};
use crate::scope::{Scope, ScopedDb};

/// Where the mail of a notification goes: found by the worker.
#[derive(Debug, Clone)]
pub struct MailTo {
    pub(crate) address: Address,
    pub(crate) user: Option<Uuid>,
    pub(crate) locale: Option<String>,
}

impl MailTo {
    /// The address, with the user's name when it has one.
    pub fn address(&self) -> &Address {
        &self.address
    }

    /// The name of the address, when it has one.
    pub fn name(&self) -> Option<&str> {
        self.address.name()
    }

    /// The user, when the recipient is one.
    pub fn user_id(&self) -> Option<Uuid> {
        self.user
    }

    /// The language the sender gave the recipient.
    pub fn locale(&self) -> Option<&str> {
        self.locale.as_deref()
    }
}

/// The mail of a notification.
pub struct MailOut {
    pub(crate) kind: MailKind,
}

pub(crate) enum MailKind {
    Message(MailMessage),
    Mailable(Box<dyn ErasedMail>),
}

impl MailOut {
    /// The framework's plain mail (`rwfw.notification`): a subject, lines and a button.
    pub fn message(message: MailMessage) -> Self {
        Self {
            kind: MailKind::Message(message),
        }
    }

    /// A Mailable of the app, made with `to.address()`: its envelope goes to that address and
    /// no other, or the job ends `fatal: recipient_mismatch`. A `sensitive` notification needs a
    /// `sensitive` Mailable.
    pub fn mailable<M: Mailable>(mail: M) -> Self {
        Self {
            kind: MailKind::Mailable(Box::new(mail)),
        }
    }
}

type SendFuture<'a> = Pin<Box<dyn Future<Output = Result<MailId, MailSendError>> + Send + 'a>>;

/// A Mailable of any type, as the job sends it.
pub(crate) trait ErasedMail: Send + Sync {
    /// The addresses of the envelope, in lower case.
    fn recipients(&self) -> Vec<String>;
    fn sensitive(&self) -> bool;
    fn send<'a>(self: Box<Self>, mail: &'a Mail, db: &'a ScopedDb, scope: Scope) -> SendFuture<'a>;
    /// The mail rendered as the worker would, without sending: `app.notifications().render`.
    #[cfg(feature = "testing")]
    fn render(self: Box<Self>, state: crate::app::AppState) -> RenderFuture;
}

#[cfg(feature = "testing")]
pub(crate) type RenderFuture = crate::mail::transport::BoxFuture<
    'static,
    anyhow::Result<crate::mail::transport::OutgoingMessage>,
>;

/// The action of a plain mail, as the mail keeps it: a path of the app.
pub(crate) fn check_action(message: &mut MailMessage) -> Result<(), &'static str> {
    if let Some((label, path)) = message.action.take() {
        let Some(path) = crate::flash::local_path(&path) else {
            return Err("invalid_url: the action of the mail is not a path of the app");
        };
        message.action = Some((label, path));
    }
    Ok(())
}

/// A notification's own Mailable: its envelope goes to `address` alone, and a sensitive
/// notification needs a sensitive Mailable.
pub(crate) fn check_mailable(
    mail: &dyn ErasedMail,
    address: &Address,
    sensitive: bool,
) -> Result<(), &'static str> {
    let mut recipients = mail.recipients();
    recipients.sort();
    recipients.dedup();
    if recipients != [address.email().to_ascii_lowercase()] {
        return Err("recipient_mismatch: the Mailable's envelope must go to to.address() alone");
    }
    if sensitive && !mail.sensitive() {
        return Err("not_sensitive: a sensitive notification needs a sensitive Mailable");
    }
    Ok(())
}

impl<M: Mailable> ErasedMail for M {
    fn recipients(&self) -> Vec<String> {
        self.envelope()
            .recipients()
            .map(|address| address.email().to_ascii_lowercase())
            .collect()
    }

    fn sensitive(&self) -> bool {
        M::options().sensitive
    }

    fn send<'a>(self: Box<Self>, mail: &'a Mail, db: &'a ScopedDb, scope: Scope) -> SendFuture<'a> {
        Box::pin(async move { mail.send_in(db, Delivery::new(*self).scope(scope)).await })
    }

    #[cfg(feature = "testing")]
    fn render(self: Box<Self>, state: crate::app::AppState) -> RenderFuture {
        Box::pin(crate::mail::preview::render_value(state, *self, None))
    }
}

/// The framework's Mailable of a notification's plain mail. Always `sensitive`: the text ready
/// for one person is almost always about that person. The ledger keeps the notification's name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationMail {
    pub(crate) to: Address,
    pub(crate) notification: String,
    pub(crate) message: MailMessage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) locale: Option<String>,
}

/// The mail of the notifications is on when a notification that is on has `to_mail`: an app
/// without one boots without `mail.transports` and `app.url`.
pub(crate) fn any_mail(config: &crate::config::AppConfig) -> bool {
    super::registrations().any(|registration| registration.mail && registration.is_on(config))
}

#[mailable(
    name = "rwfw.notification",
    template = "rwfw/mail/notification",
    sensitive,
    when = crate::notifications::mail::any_mail
)]
impl Mailable for NotificationMail {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject(self.message.subject.clone())
    }

    async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {
        let message = &self.message;
        let action = message
            .action
            .as_ref()
            .map(|(label, path)| context! { label => label, path => path });
        Ok(context! {
            greeting => message.greeting,
            lines => message.lines,
            action => action,
            closing => message.closing,
            notification => self.notification,
        })
    }

    fn preview() -> Self {
        Self {
            to: Address::new("ana@example.com").expect("a valid address"),
            notification: "shop.order_shipped".into(),
            message: MailMessage::new("Your order 1042 was shipped")
                .greeting("Hello Ana,")
                .line("It arrives in up to 5 business days.")
                .action("See the order", "/shop/orders/1042")
                .closing("Thanks, the shop"),
            locale: None,
        }
    }

    fn locale(&self) -> Option<String> {
        self.locale.clone()
    }

    fn __ledger_name(&self) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(&self.notification)
    }
}

/// The framework's plain mail: subject, greeting, lines, one button and a closing. The
/// templates `rwfw/mail/notification.{html,txt}.j2` render it; the app may override them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MailMessage {
    pub(crate) subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) greeting: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) action: Option<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) closing: Option<String>,
}

impl MailMessage {
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            ..Self::default()
        }
    }

    /// The first line, "Hello Ana,".
    pub fn greeting(mut self, greeting: impl Into<String>) -> Self {
        self.greeting = Some(greeting.into());
        self
    }

    /// A paragraph.
    pub fn line(mut self, line: impl Into<String>) -> Self {
        self.lines.push(line.into());
        self
    }

    /// The button: a path of the app, which the framework makes absolute with `app.url`.
    pub fn action(mut self, label: impl Into<String>, path: impl Into<String>) -> Self {
        self.action = Some((label.into(), path.into()));
        self
    }

    /// The last line, "Thanks, the team".
    pub fn closing(mut self, closing: impl Into<String>) -> Self {
        self.closing = Some(closing.into());
        self
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }
}
