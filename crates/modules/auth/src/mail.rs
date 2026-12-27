//! The mails of mod-auth (R22a, R34): twelve Mailables, each on when its feature is on in the app's
//! config. All are sensitive and run unscoped: the sign-in tables belong to no tenant.
//!
//! - A mail with a link carries the token in its data, which leave the job's row when it ends;
//!   its `failed` takes the token out, and it dies at half the token's life
//!   (`Delivery::expire_after`). Its text says how long the link still works when the mail is
//!   made, from `expires_at`.
//! - No text typed by someone else goes to an address nobody proved: the confirmation, the link
//!   to a new address and "an account exists" carry no name.
//! - The templates are `auth/mail/<name>.html.j2`, `.txt.j2` and `.subject.txt.j2`, in the
//!   binary, and their texts are the `auth.mail.*` keys of the module's catalogs: an app changes
//!   a text in its `web/locales`, or a whole part with a file of the same name under its
//!   `web/templates/auth/mail/`. The envelope's subject stands in where there is no template.

use chrono::{DateTime, Utc};
use rwfw_core::i18n::{self, Locale};
use rwfw_core::mail::{
    Address, Envelope, MailContext, MailError, MailFailure, Mailable, Value, context, mailable,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::{AuthConfig, LinkKind};
use crate::links::plain;

/// "60 minutes", "23 hours", "3 days": how long a link still works, rounded up, never below a
/// minute.
pub fn works_for(seconds: i64) -> String {
    let (n, unit) = amount(seconds);
    let plural = if n == 1 { "" } else { "s" };
    format!("{n} {unit}{plural}")
}

/// [`works_for`]'s number and unit: `minute`, `hour` or `day`.
fn amount(seconds: i64) -> (i64, &'static str) {
    let seconds = seconds.max(60);
    if seconds <= 2 * 3_600 {
        ((seconds + 59) / 60, "minute")
    } else if seconds <= 2 * 86_400 {
        ((seconds + 3_599) / 3_600, "hour")
    } else {
        ((seconds + 86_399) / 86_400, "day")
    }
}

/// How long a link still works: the text in a locale, and its parts for a template that writes
/// its own sentence.
pub(crate) struct Left {
    pub(crate) text: String,
    count: i64,
    unit: &'static str,
}

/// [`works_for`] in `locale`.
pub(crate) fn works_for_in(locale: &Locale, seconds: i64) -> Left {
    let (count, unit) = amount(seconds);
    let key = match unit {
        "minute" => i18n::key!("auth.duration.minute"),
        "hour" => i18n::key!("auth.duration.hour"),
        _ => i18n::key!("auth.duration.day"),
    };
    Left {
        text: locale.t_n(key, count, &[]),
        count,
        unit,
    }
}

fn left(ctx: &MailContext, expires_at: DateTime<Utc>) -> Left {
    works_for_in(
        &crate::locale_of(ctx.state()),
        (expires_at - rwfw_core::clock::now()).num_seconds(),
    )
}

/// The display names of the providers, as one text: "Google or GitHub".
fn either(ctx: &MailContext, providers: &[String]) -> String {
    providers.join(&crate::locale_of(ctx.state()).t(i18n::key!("auth.mail.providers_or")))
}

fn example() -> Address {
    Address::parse("ana@example.com").expect("a valid address")
}

pub(crate) fn example_token() -> String {
    "preview-token-not-a-real-one".to_string()
}

fn example_expiry(seconds: i64) -> DateTime<Utc> {
    rwfw_core::clock::now() + chrono::Duration::seconds(seconds)
}

/// The token of a link that did not arrive goes.
async fn forget(ctx: &MailContext, token: &str) -> Result<(), MailError> {
    crate::tokens::forget(ctx.db(), token)
        .await
        .map_err(MailError::msg)
}

/// "Reset your password": the link of "Forgot your password?", of `rwfw auth send-reset` and
/// of `links::send_password_reset`. `set` says the account has no password yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordReset {
    pub to: Address,
    pub token: String,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub set: bool,
}

#[mailable(
    name = "auth.password_reset",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::password_reset_on
)]
impl Mailable for PasswordReset {
    fn envelope(&self) -> Envelope {
        let subject = if self.set {
            "Set your password"
        } else {
            "Reset your password"
        };
        Envelope::to(self.to.clone()).subject(subject)
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let link = AuthConfig::from_state(ctx.state()).link(LinkKind::PasswordReset, &self.token);
        let left = left(ctx, self.expires_at);
        Ok(context! {
            link,
            works_for => left.text,
            works_for_count => left.count,
            works_for_unit => left.unit,
            set => self.set,
        })
    }

    fn preview() -> Self {
        PasswordReset {
            to: example(),
            token: example_token(),
            expires_at: example_expiry(3_600),
            set: false,
        }
    }

    async fn failed(self, ctx: &MailContext, _failure: MailFailure) -> Result<(), MailError> {
        forget(ctx, &self.token).await
    }
}

/// "Sign in": the link of "Send me a link to sign in" (`auth.login_link`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginLink {
    pub to: Address,
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

#[mailable(
    name = "auth.login_link",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::login_link_on
)]
impl Mailable for LoginLink {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Your link to sign in")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let link = AuthConfig::from_state(ctx.state()).link(LinkKind::Login, &self.token);
        let left = left(ctx, self.expires_at);
        Ok(context! {
            link,
            works_for => left.text,
            works_for_count => left.count,
            works_for_unit => left.unit,
        })
    }

    fn preview() -> Self {
        LoginLink {
            to: example(),
            token: example_token(),
            expires_at: example_expiry(900),
        }
    }

    async fn failed(self, ctx: &MailContext, _failure: MailFailure) -> Result<(), MailError> {
        forget(ctx, &self.token).await
    }
}

/// To an account that signs in only by SSO and asked to reset a password it does not have, or for
/// a link to sign in (`link`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SsoOnly {
    pub to: Address,
    /// The display names of its providers.
    pub providers: Vec<String>,
    /// Asked for a link to sign in, not for a reset.
    #[serde(default)]
    pub link: bool,
}

#[mailable(
    name = "auth.sso_only",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::sso_only_on
)]
impl Mailable for SsoOnly {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("How you sign in")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        Ok(context! { providers => either(ctx, &self.providers), link => self.link })
    }

    fn preview() -> Self {
        SsoOnly {
            to: example(),
            providers: vec!["Google".to_string()],
            link: false,
        }
    }
}

/// "Your password was changed", after a reset of an account that had one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordChanged {
    pub to: Address,
    pub at: DateTime<Utc>,
}

#[mailable(
    name = "auth.password_changed",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::password_page_on
)]
impl Mailable for PasswordChanged {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Your password was changed")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let reset = AuthConfig::from_state(ctx.state()).password_reset;
        Ok(context! { at => self.at.format("%Y-%m-%d %H:%M UTC").to_string(), reset })
    }

    fn preview() -> Self {
        PasswordChanged {
            to: example(),
            at: rwfw_core::clock::now(),
        }
    }
}

/// The link the app sends to an account it made (`links::send_invite`), with the name it gave: to
/// set a password, or to sign in (`signs_in`) in an app without `password_login`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invite {
    pub to: Address,
    pub name: String,
    pub token: String,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub signs_in: bool,
    /// Who invites, as the app says it (`links::send_invite_from`).
    #[serde(default)]
    pub from: Option<String>,
}

#[mailable(
    name = "auth.invite",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::invites_on
)]
impl Mailable for Invite {
    fn envelope(&self) -> Envelope {
        let subject = if self.signs_in {
            "Your invite"
        } else {
            "Set your password"
        };
        Envelope::to(self.to.clone()).subject(subject)
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let kind = if self.signs_in {
            LinkKind::Invite
        } else {
            LinkKind::PasswordReset
        };
        let link = AuthConfig::from_state(ctx.state()).link(kind, &self.token);
        let left = left(ctx, self.expires_at);
        Ok(context! {
            name => self.name,
            signs_in => self.signs_in,
            from => self.from,
            link,
            works_for => left.text,
            works_for_count => left.count,
            works_for_unit => left.unit,
        })
    }

    fn preview() -> Self {
        Invite {
            to: example(),
            name: "Ana".to_string(),
            token: example_token(),
            expires_at: example_expiry(259_200),
            signs_in: false,
            from: None,
        }
    }

    async fn failed(self, ctx: &MailContext, _failure: MailFailure) -> Result<(), MailError> {
        forget(ctx, &self.token).await
    }
}

/// What happened to the second factor of an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Notice {
    On,
    Off,
    /// The person made new recovery codes.
    Codes,
    /// A recovery code let the person in, or confirmed; so many are left.
    RecoveryUsed {
        left: i64,
    },
    /// Five wrong codes in a row: whoever typed them passed the first step.
    Failures,
    /// The support took it out.
    Released,
}

impl Notice {
    fn name(self) -> &'static str {
        match self {
            Notice::On => "on",
            Notice::Off => "off",
            Notice::Codes => "codes",
            Notice::RecoveryUsed { .. } => "recovery_used",
            Notice::Failures => "failures",
            Notice::Released => "released",
        }
    }

    /// The title, which is the subject too, and what happened.
    fn text(self, locale: &Locale) -> (String, String) {
        let (title, body) = match self {
            Notice::On => (
                i18n::key!("auth.mail.second_factor.on.title"),
                i18n::key!("auth.mail.second_factor.on.body"),
            ),
            Notice::Off => (
                i18n::key!("auth.mail.second_factor.off.title"),
                i18n::key!("auth.mail.second_factor.off.body"),
            ),
            Notice::Codes => (
                i18n::key!("auth.mail.second_factor.codes.title"),
                i18n::key!("auth.mail.second_factor.codes.body"),
            ),
            Notice::Failures => (
                i18n::key!("auth.mail.second_factor.failures.title"),
                i18n::key!("auth.mail.second_factor.failures.body"),
            ),
            Notice::Released => (
                i18n::key!("auth.mail.second_factor.released.title"),
                i18n::key!("auth.mail.second_factor.released.body"),
            ),
            Notice::RecoveryUsed { left } => {
                let title = i18n::key!("auth.mail.second_factor.recovery_used.title");
                let body = i18n::key!("auth.mail.second_factor.recovery_used.body");
                return (locale.t(title), locale.t_n(body, left, &[]));
            }
        };
        (locale.t(title), locale.t(body))
    }
}

/// What happened to the second factor of an account, to its owner: one mail, with a text for each
/// [`Notice`]. The one of the support has the link to a new password when the old one went.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecondFactorNotice {
    pub to: Address,
    pub notice: Notice,
    pub at: DateTime<Utc>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

#[mailable(
    name = "auth.second_factor",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::second_factor_mail_on
)]
impl Mailable for SecondFactorNotice {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Your two-step sign-in")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let config = AuthConfig::from_state(ctx.state());
        let link = self
            .token
            .as_deref()
            .map(|token| config.link(LinkKind::PasswordReset, token));
        let (title, body) = self.notice.text(&crate::locale_of(ctx.state()));
        Ok(context! {
            notice => self.notice.name(),
            title,
            body,
            at => self.at.format("%Y-%m-%d %H:%M UTC").to_string(),
            link,
            works_for => self.expires_at.map(|expires_at| left(ctx, expires_at).text),
            reset => config.password_reset,
        })
    }

    fn preview() -> Self {
        SecondFactorNotice {
            to: example(),
            notice: Notice::Released,
            at: rwfw_core::clock::now(),
            token: Some(example_token()),
            expires_at: Some(example_expiry(3_600)),
        }
    }

    async fn failed(self, ctx: &MailContext, _failure: MailFailure) -> Result<(), MailError> {
        match &self.token {
            Some(token) => forget(ctx, token).await,
            None => Ok(()),
        }
    }
}

/// The link of a guest's grant (`guests::invite`, `guests::resend`), to the email the app invited.
/// The rest is read when the mail is made: a grant revoked by then sends nothing.
///
/// An app writes its own with `web/templates/auth/mail/guest_invite.*`, which get `resource_kind`,
/// `title`, `name`, `role`, the `context` of the invite and `ends_at` (RFC 3339).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuestInvite {
    pub to: Address,
    pub grant: Uuid,
    pub token: String,
    pub expires_at: DateTime<Utc>,
    /// The language of the invite; without one, the one of who sent it.
    #[serde(default)]
    pub locale: Option<String>,
}

#[mailable(
    name = "auth.guest_invite",
    unscoped = "the guests' tables belong to no tenant",
    when = crate::config::guests_on
)]
impl Mailable for GuestInvite {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("You have been invited")
    }

    fn locale(&self) -> Option<String> {
        self.locale.clone()
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let link = AuthConfig::from_state(ctx.state()).link(LinkKind::Guest, &self.token);
        let left = left(ctx, self.expires_at);
        if ctx.is_preview() {
            return Ok(context! {
                link,
                works_for => left.text,
                works_for_count => left.count,
                works_for_unit => left.unit,
                resource_kind => "quote",
                title => "Quote 42",
                name => "Ana",
                role => "filler",
                context => serde_json::json!({}),
                ends_at => example_expiry(30 * 86_400).to_rfc3339(),
            });
        }
        let grant = crate::guests::find(ctx.db(), self.grant)
            .await
            .map_err(MailError::msg)?
            .filter(|grant| grant.is_live());
        let Some(grant) = grant else {
            return Err(MailError::skip("the guest's grant ended"));
        };
        Ok(context! {
            link,
            works_for => left.text,
            works_for_count => left.count,
            works_for_unit => left.unit,
            resource_kind => grant.resource_kind,
            // Typed by whoever invites, to an address nobody proved: no site in them.
            title => plain(&grant.title),
            name => grant.name.as_deref().and_then(plain),
            role => grant.role,
            context => grant.context,
            ends_at => grant.expires_at.to_rfc3339(),
        })
    }

    fn preview() -> Self {
        GuestInvite {
            to: example(),
            grant: Uuid::nil(),
            token: example_token(),
            expires_at: example_expiry(259_200),
            locale: None,
        }
    }

    async fn failed(self, ctx: &MailContext, failure: MailFailure) -> Result<(), MailError> {
        if failure.maybe_delivered() {
            return Ok(());
        }
        crate::guests::undelivered(ctx.db(), &self.token)
            .await
            .map_err(MailError::msg)
    }
}

/// The link that confirms an email: of an account, or of a sign-up (`signup`), whose account is
/// made when it is opened.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailConfirmation {
    pub to: Address,
    pub token: String,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub signup: bool,
}

#[mailable(
    name = "auth.email_confirmation",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::confirmation_on
)]
impl Mailable for EmailConfirmation {
    fn envelope(&self) -> Envelope {
        let subject = if self.signup {
            "Finish signing up"
        } else {
            "Confirm your email"
        };
        Envelope::to(self.to.clone()).subject(subject)
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let link =
            AuthConfig::from_state(ctx.state()).link(LinkKind::EmailConfirmation, &self.token);
        let left = left(ctx, self.expires_at);
        Ok(context! {
            link,
            works_for => left.text,
            works_for_count => left.count,
            works_for_unit => left.unit,
            signup => self.signup,
        })
    }

    fn preview() -> Self {
        EmailConfirmation {
            to: example(),
            token: example_token(),
            expires_at: example_expiry(86_400),
            signup: true,
        }
    }

    async fn failed(self, ctx: &MailContext, _failure: MailFailure) -> Result<(), MailError> {
        forget(ctx, &self.token).await
    }
}

/// Why someone was told their address has an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exists {
    /// Someone signed up with it.
    Signup,
    /// Someone asked to change their account's email to it.
    EmailChange,
}

/// To the owner of an address someone signed up with, or asked to change to: it has an account
/// already, and how to get in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountExists {
    pub to: Address,
    pub reason: Exists,
    pub has_password: bool,
    /// The display names of its providers.
    pub providers: Vec<String>,
}

#[mailable(
    name = "auth.account_exists",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::account_exists_on
)]
impl Mailable for AccountExists {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("You already have an account")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let config = AuthConfig::from_state(ctx.state());
        let reset = config.password_reset && (self.has_password || self.providers.is_empty());
        Ok(context! {
            signup => self.reason == Exists::Signup,
            providers => either(ctx, &self.providers),
            has_password => self.has_password,
            reset,
        })
    }

    fn preview() -> Self {
        AccountExists {
            to: example(),
            reason: Exists::Signup,
            has_password: true,
            providers: Vec::new(),
        }
    }
}

/// The link to the new address of a change of email.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailChange {
    pub to: Address,
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

#[mailable(
    name = "auth.email_change",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::email_change_on
)]
impl Mailable for EmailChange {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Confirm your new email")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let link = AuthConfig::from_state(ctx.state()).link(LinkKind::EmailChange, &self.token);
        let left = left(ctx, self.expires_at);
        Ok(context! {
            link,
            works_for => left.text,
            works_for_count => left.count,
            works_for_unit => left.unit,
        })
    }

    fn preview() -> Self {
        EmailChange {
            to: example(),
            token: example_token(),
            expires_at: example_expiry(86_400),
        }
    }

    async fn failed(self, ctx: &MailContext, _failure: MailFailure) -> Result<(), MailError> {
        forget(ctx, &self.token).await
    }
}

/// To the current address: someone asked to change the account's email to `new_email`
/// (masked).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailChangeRequested {
    pub to: Address,
    pub new_email: String,
}

#[mailable(
    name = "auth.email_change_requested",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::email_change_on
)]
impl Mailable for EmailChangeRequested {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("A change of your email was asked")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let reset = AuthConfig::from_state(ctx.state()).password_reset;
        Ok(context! { new_email => self.new_email, reset })
    }

    fn preview() -> Self {
        EmailChangeRequested {
            to: example(),
            new_email: "n***@example.org".to_string(),
        }
    }
}

/// To the old address, once the change happened: the new one, masked, and the undo link when
/// this change made it (the first change while none is alive).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailChanged {
    pub to: Address,
    pub new_email: String,
    pub token: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[mailable(
    name = "auth.email_changed",
    unscoped = "the sign-in tables belong to no tenant",
    when = crate::config::email_change_on
)]
impl Mailable for EmailChanged {
    fn envelope(&self) -> Envelope {
        Envelope::to(self.to.clone()).subject("Your email was changed")
    }

    async fn context(&self, ctx: &mut MailContext) -> Result<Value, MailError> {
        let config = AuthConfig::from_state(ctx.state());
        let link = self
            .token
            .as_deref()
            .map(|token| config.link(LinkKind::EmailRevert, token));
        let left = self.expires_at.map(|expires_at| left(ctx, expires_at));
        Ok(context! {
            new_email => self.new_email,
            link,
            works_for => left.as_ref().map(|left| left.text.as_str()),
            works_for_count => left.as_ref().map(|left| left.count),
            works_for_unit => left.as_ref().map(|left| left.unit),
        })
    }

    fn preview() -> Self {
        EmailChanged {
            to: example(),
            new_email: "n***@example.org".to_string(),
            token: Some(example_token()),
            expires_at: Some(example_expiry(7 * 86_400)),
        }
    }

    async fn failed(self, ctx: &MailContext, _failure: MailFailure) -> Result<(), MailError> {
        match &self.token {
            Some(token) => forget(ctx, token).await,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::works_for;

    #[test]
    fn how_long_a_link_works_is_rounded_up() {
        assert_eq!(works_for(3_600), "60 minutes");
        assert_eq!(works_for(3_599), "60 minutes");
        assert_eq!(works_for(10), "1 minute");
        assert_eq!(works_for(7_200), "120 minutes");
        assert_eq!(works_for(86_400), "24 hours");
        assert_eq!(works_for(259_200), "3 days");
        assert_eq!(works_for(7 * 86_400 - 30), "7 days");
    }
}
