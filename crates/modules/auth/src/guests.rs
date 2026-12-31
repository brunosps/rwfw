//! Guests (R34): someone with no account, or an account limited to one thing, opens one resource by
//! a link in an email. An app with `auth.guests` on gives a grant, and marks the routes a guest may
//! use with `.guests()` ([`rwfw_core::authz::Guests`]).
//!
//! ```ignore
//! let grant = guests::invite(
//!     &state,
//!     &tx,
//!     GuestInvite::new(&quote, QuoteRole::Filler, "ana@example.com")
//!         .title("Quote 42")
//!         .opens(format!("/quotes/{}/form", quote.id))
//!         .expires_at(quote.due_at)
//!         .invited_by(user.id),
//! )
//! .await?;
//! // later, from the next request on:
//! guests::revoke(&tx, grant.id).await?;
//! ```
//!
//! - The grant, its mail and the link go in the caller's transaction. The link works once, for
//!   `auth.guest_link_ttl`; the browser that opens it keeps the access for `auth.guest_session_ttl`;
//!   the grant ends at its date. Whoever comes later asks for a new link, to the same email.
//! - A resource has one grant that is not revoked for each email: inviting again changes its role and
//!   its date, and sends another link.
//! - Whoever takes a role out of an account revokes its grants too ([`revoke_user`]), and whoever
//!   deletes a resource forgets them ([`forget`]), in the same transaction.
//!
//! The guide is `docs/AUTH.md`.

use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{DateTime, Duration, Utc};
use rwfw_core::app::AppState;
use rwfw_core::auth::{CurrentUser, email_key, email_to_store, keyed_hash, token_hash};
use rwfw_core::authz::guests as core_guests;
use rwfw_core::authz::guests::store::{self, Opened, Target, Terms};
use rwfw_core::authz::{Named, Policy};
use rwfw_core::error::AppError;
use rwfw_core::i18n;
use rwfw_core::jobs::JobConnection;
use rwfw_core::mail::{Address, Delivery, MailContext, MailError, MailSendError};
use sea_orm::{ConnectionTrait, DbErr, TransactionTrait};
use std::collections::HashMap;
use uuid::Uuid;

use crate::accounts;
use crate::config::{AuthConfig, LinkKind};
use crate::mail;
use crate::tokens;

pub use rwfw_core::authz::Grant;
pub use rwfw_core::authz::guests::store::TargetError;

/// The longest a grant may last from the invite.
pub const MAX_DAYS: i64 = 365;

/// Why a guest was not invited, or got no new link.
#[derive(Debug)]
#[non_exhaustive]
pub enum GuestError {
    /// `auth.guests` is off in this app's config.
    Off,
    /// No check would find a grant on this resource.
    Resource(TargetError),
    /// `.expires_at(..)` is missing, past, or more than [`MAX_DAYS`] away.
    InvalidEnd,
    /// `.opens(..)` is missing, or is not a path of the app.
    InvalidPage,
    /// Not an email address.
    InvalidEmail,
    /// No account has the id of `for_account`.
    NoAccount,
    /// The account of `for_account` is blocked ([`accounts::block`]).
    Blocked,
    /// The account behind the grant is gone or blocked, or its email changed: invite it again.
    AccountChanged,
    /// The grant is revoked, past its date, or was never given.
    Ended,
    /// The email got `auth.guest_links_per_email` links in 24 hours.
    TooManyToEmail,
    /// Who invites sent `auth.guest_links_per_inviter` links in 24 hours.
    TooManyFromInviter,
    Mail(MailSendError),
    Db(DbErr),
}

impl std::fmt::Display for GuestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GuestError::Off => f.write_str("auth.guests is off in the app's config"),
            GuestError::Resource(error) => write!(f, "{error}"),
            GuestError::InvalidEnd => write!(
                f,
                "a grant has an end: `.expires_at(..)`, in the future and at most {MAX_DAYS} days away"
            ),
            GuestError::InvalidPage => {
                f.write_str("`.opens(..)` is the page the link leads to: a path that starts with `/`")
            }
            GuestError::InvalidEmail => f.write_str("not an email address"),
            GuestError::NoAccount => f.write_str("no account has this id"),
            GuestError::Blocked => f.write_str("the account is blocked"),
            GuestError::AccountChanged => f.write_str(
                "the account behind the grant is gone or changed its email: invite it again",
            ),
            GuestError::Ended => f.write_str("the grant is revoked or past its date"),
            GuestError::TooManyToEmail => f.write_str(
                "this email got as many guest links as a day takes (auth.guest_links_per_email)",
            ),
            GuestError::TooManyFromInviter => f.write_str(
                "this person sent as many guest links as a day takes (auth.guest_links_per_inviter)",
            ),
            GuestError::Mail(error) => write!(f, "{error}"),
            GuestError::Db(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for GuestError {}

impl From<DbErr> for GuestError {
    fn from(error: DbErr) -> Self {
        GuestError::Db(error)
    }
}

impl From<MailSendError> for GuestError {
    fn from(error: MailSendError) -> Self {
        GuestError::Mail(error)
    }
}

impl From<TargetError> for GuestError {
    fn from(error: TargetError) -> Self {
        GuestError::Resource(error)
    }
}

/// The two limits are a 429 with their text; an invalid email and a blocked account, a 422 on
/// `email`, and the one of the block does not say so; the rest are mistakes of the app, or of the
/// moment: a 500.
impl From<GuestError> for AppError {
    fn from(error: GuestError) -> Self {
        let on_email = |key: &str| HashMap::from([("email".to_string(), vec![text(key)])]);
        match error {
            GuestError::TooManyToEmail | GuestError::TooManyFromInviter => {
                AppError::TooManyRequests {
                    retry_after: None,
                    errors: on_email(i18n::key!("auth.limits.link.no_wait")),
                }
            }
            GuestError::InvalidEmail => {
                AppError::Validation(on_email(i18n::key!("auth.errors.invalid_email")))
            }
            GuestError::Blocked => {
                AppError::Validation(on_email(i18n::key!("auth.errors.cannot_invite")))
            }
            GuestError::Db(error) => AppError::from(error),
            error => AppError::Internal(error.into()),
        }
    }
}

/// A key's text in the request's language; the key where no request runs.
fn text(key: &str) -> String {
    i18n::current().map_or_else(|| key.to_string(), |locale| locale.t(key))
}

#[derive(Clone, Debug)]
enum Whom {
    Email(String),
    Account(Uuid),
}

/// Who gets what, for [`invite`]. `.opens(..)` and `.expires_at(..)` are required.
#[derive(Clone, Debug)]
#[must_use = "an invite goes with `guests::invite`"]
pub struct GuestInvite {
    target: Target,
    role: &'static str,
    whom: Whom,
    name: Option<String>,
    locale: Option<String>,
    title: String,
    opens: String,
    expires_at: Option<DateTime<Utc>>,
    invited_by: Option<Uuid>,
    context: serde_json::Value,
}

impl GuestInvite {
    /// `role` on `resource` to whoever reads the mail at `email`. The type of the resource has no
    /// `PARENT`; the grant counts for its children too.
    pub fn new<P: Policy>(resource: &P, role: P::Role, email: impl Into<String>) -> Self {
        Self::to(resource, role, Whom::Email(email.into()))
    }

    /// `role` on `resource` to an account, which does not sign in: the link opens only this. It
    /// goes to the account's email, and stops working when that changes.
    pub fn for_account<P: Policy>(resource: &P, role: P::Role, user_id: Uuid) -> Self {
        Self::to(resource, role, Whom::Account(user_id))
    }

    fn to<P: Policy>(resource: &P, role: P::Role, whom: Whom) -> Self {
        GuestInvite {
            target: Target::of(resource),
            role: role.name(),
            whom,
            name: None,
            locale: None,
            title: String::new(),
            opens: String::new(),
            expires_at: None,
            invited_by: None,
            context: serde_json::Value::Null,
        }
    }

    /// How the mail greets them. An account's own name, without it. The framework's mail and pages
    /// leave out a name or a title with the address of a site.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into()).filter(|name| !name.trim().is_empty());
        self
    }

    /// What it is, in the mail, its subject and the link's page: "Quote 42".
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// The page the link leads to, a path of the app under `.guests()`. The mail does not carry it,
    /// but the database keeps it in the clear: no secret in it.
    pub fn opens(mut self, path: impl Into<String>) -> Self {
        self.opens = path.into();
        self
    }

    /// The end of the grant, at most [`MAX_DAYS`] away.
    pub fn expires_at(mut self, at: DateTime<Utc>) -> Self {
        self.expires_at = Some(at);
        self
    }

    /// Who invites, for the limit of what one person sends.
    pub fn invited_by(mut self, user_id: Uuid) -> Self {
        self.invited_by = Some(user_id);
        self
    }

    /// What the app's own template of the mail reads as `context`.
    pub fn context(mut self, context: serde_json::Value) -> Self {
        self.context = context;
        self
    }

    /// The language of the mails of this grant (`pt-BR`). Without it, the one of the request that
    /// sends each.
    pub fn locale(mut self, locale: impl Into<String>) -> Self {
        self.locale = Some(locale.into());
        self
    }
}

/// The app does not serve links anybody could make: a server that nobody said is `development` or
/// `test`, and without `RWFW_SECRET_KEY`. A command of such a machine still runs.
pub(crate) fn check_key(state: &AppState) -> anyhow::Result<()> {
    let config = &state.config;
    if AuthConfig::from_state(state).guests
        && config.secret_key().is_none()
        && !config.is_local_declared()
    {
        anyhow::bail!(
            "auth.guests makes the links of the app's own mails with a key: set RWFW_SECRET_KEY, or \
             RWFW_ENV=development, as `rwfw dev` does"
        );
    }
    Ok(())
}

fn on(state: &AppState) -> Result<std::sync::Arc<AuthConfig>, GuestError> {
    let config = AuthConfig::from_state(state);
    if config.guests {
        Ok(config)
    } else {
        Err(GuestError::Off)
    }
}

/// Give a grant and mail its link (`auth.guest_invite`), in the transaction of `conn`: a rollback
/// takes both. Inviting an email again on the same resource keeps the grant's id and changes the
/// rest, also when it was past its date; with another account behind, the old grant is revoked and
/// a new one is given.
///
/// It locks the account of the person: in a transaction that also revokes or forgets a grant of
/// theirs, invite first.
pub async fn invite<C>(state: &AppState, conn: &C, invite: GuestInvite) -> Result<Grant, GuestError>
where
    C: JobConnection + ConnectionTrait,
{
    let config = on(state)?;
    invite.target.check(state)?;
    let now = rwfw_core::clock::now();
    let expires_at = invite
        .expires_at
        .filter(|at| *at > now && *at <= now + Duration::days(MAX_DAYS))
        .ok_or(GuestError::InvalidEnd)?;
    let opens = rwfw_core::flash::local_path(&invite.opens).ok_or(GuestError::InvalidPage)?;
    let (email, name, user_id) = match invite.whom {
        Whom::Email(email) => {
            if !validator::ValidateEmail::validate_email(&email.trim()) {
                return Err(GuestError::InvalidEmail);
            }
            if of_blocked(conn, &email).await? {
                return Err(GuestError::Blocked);
            }
            (email_to_store(&email), invite.name, None)
        }
        Whom::Account(id) => {
            // Locked: a block at the same time ends the grants it finds, and this one would stay.
            let account = accounts::lock(conn, id)
                .await?
                .ok_or(GuestError::NoAccount)?;
            if account.blocked {
                return Err(GuestError::Blocked);
            }
            let name = invite.name.or(Some(account.name));
            (account.email, name, Some(id))
        }
    };
    let terms = Terms {
        role: invite.role,
        email,
        name,
        locale: invite.locale,
        user_id,
        invited_by: invite.invited_by,
        title: invite.title,
        opens,
        context: invite.context,
        expires_at,
    };
    let key = email_key(&terms.email);
    room(state, &config, conn, &key, terms.invited_by).await?;
    let grant = match store::lock_one(conn, &invite.target, &key).await? {
        Some(old) if old.user_id == terms.user_id => store::renew(conn, old, &terms).await?,
        Some(old) => {
            store::revoke(conn, &[old.id]).await?;
            store::insert(conn, &invite.target, &terms).await?
        }
        None => store::insert(conn, &invite.target, &terms).await?,
    };
    send(state, &config, conn, &grant).await?;
    sweep_later(state);
    Ok(grant)
}

/// Mail another link of a grant that lives, to its email. The ones before still work.
pub async fn resend<C>(state: &AppState, conn: &C, grant_id: Uuid) -> Result<Grant, GuestError>
where
    C: JobConnection + ConnectionTrait,
{
    let config = on(state)?;
    let grant = live(find(conn, grant_id).await?)?;
    room(state, &config, conn, &grant.email_key(), grant.invited_by).await?;
    let grant = live(store::lock(conn, grant_id).await?)?;
    if !store::account_matches(conn, &grant).await? {
        return Err(GuestError::AccountChanged);
    }
    send(state, &config, conn, &grant).await?;
    sweep_later(state);
    Ok(grant)
}

/// A link of a grant that lives, for another mail of the app (a reminder), called in its `context`
/// and written with `absolute_url(link)`. Send that mail to the grant's email and to no one else:
/// whoever opens the link is the guest.
///
/// The attempts of one mail give the same link. A grant that ended skips the mail. It counts among
/// the links of the email in a day, but is never refused.
pub async fn link(ctx: &MailContext, grant_id: Uuid) -> Result<String, MailError> {
    let state = ctx.state();
    let config = AuthConfig::from_state(state);
    if ctx.is_preview() {
        return Ok(config.link(LinkKind::Guest, &mail::example_token()));
    }
    if !config.guests {
        return Err(MailError::fatal(GuestError::Off));
    }
    let grant = find(ctx.db(), grant_id).await.map_err(MailError::msg)?;
    let Some(grant) = grant.filter(Grant::is_live) else {
        return Err(MailError::skip("the guest's grant ended"));
    };
    if !store::account_matches(ctx.db(), &grant)
        .await
        .map_err(MailError::msg)?
    {
        return Err(MailError::skip("the account behind the grant changed"));
    }
    let token = keyed_hash(
        &state.config,
        "auth.guest.link",
        &format!("{}|{grant_id}", ctx.mail_id()),
    );
    keep(state, &config, ctx.db(), &grant, &token)
        .await
        .map_err(MailError::msg)?;
    Ok(config.link(LinkKind::Guest, &token))
}

/// A grant by its id, revoked or past its date too, for the app's own record.
pub async fn find(conn: &impl ConnectionTrait, grant_id: Uuid) -> Result<Option<Grant>, DbErr> {
    store::grant(conn, grant_id).await
}

/// The grants on `resource` that are not revoked, past their date too, the oldest first.
pub async fn list<P: Policy>(
    conn: &impl ConnectionTrait,
    resource: &P,
) -> Result<Vec<Grant>, DbErr> {
    store::list(conn, &Target::of(resource)).await
}

/// End a grant: its links and its accesses close, and the next request is refused. The row stays,
/// with its id, for the app's record. `false` when it was revoked already, or never given.
pub async fn revoke(conn: &impl ConnectionTrait, grant_id: Uuid) -> Result<bool, DbErr> {
    Ok(store::revoke(conn, &[grant_id]).await? > 0)
}

/// End every grant with this account behind it (`for_account`): a grant does not follow the roles of
/// the account. How many ended.
pub async fn revoke_user(conn: &impl ConnectionTrait, user_id: Uuid) -> Result<u64, DbErr> {
    let ids = store::of_user(conn, user_id).await?;
    store::revoke(conn, &ids).await
}

/// End what a blocked account opens as a guest: the grants with it behind, and the ones given to its
/// email, once confirmed. An address nobody confirmed may be of another person.
pub(crate) async fn revoke_account(
    conn: &impl ConnectionTrait,
    account: &accounts::Account,
) -> Result<u64, DbErr> {
    let mut ids = store::of_user(conn, account.id).await?;
    if account.verified {
        ids.extend(store::of_email(conn, &account.email_key()).await?);
    }
    store::revoke(conn, &ids).await
}

/// Whether `email` is the confirmed one of a blocked account. Its accounts are locked (two that
/// differ in capitals may be there from before): a block at the same time ends the grants it finds,
/// and the one of this invite would stay.
async fn of_blocked(conn: &impl ConnectionTrait, email: &str) -> Result<bool, DbErr> {
    let mut found = rwfw_core::auth::users_with_email_key(conn, email)
        .await
        .map_err(|error| DbErr::Custom(format!("{error:#}")))?;
    found.sort();
    let mut blocked = false;
    for (id, _) in found {
        blocked |= accounts::lock(conn, id).await?.is_some_and(|account| {
            account.blocked && account.verified && account.email_key() == email_key(email)
        });
    }
    Ok(blocked)
}

/// Delete every grant on `resource`, with the names and the emails, in the transaction that deletes
/// it: an id used again would find them.
pub async fn forget<P: Policy>(conn: &impl ConnectionTrait, resource: &P) -> Result<u64, DbErr> {
    store::forget(conn, &Target::of(resource)).await
}

fn live(grant: Option<Grant>) -> Result<Grant, GuestError> {
    grant.filter(Grant::is_live).ok_or(GuestError::Ended)
}

/// Room for one more link to the email `key`, which is held until the transaction ends: invites sent
/// at once count each other. The one who invites is not held, so what they send at once to several
/// emails may go a little past their limit.
async fn room(
    state: &AppState,
    config: &AuthConfig,
    conn: &impl ConnectionTrait,
    key: &str,
    inviter: Option<Uuid>,
) -> Result<(), GuestError> {
    hold(conn, key).await?;
    let day = rwfw_core::clock::now() - Duration::hours(24);
    let most = config.guest_links_per_email;
    if store::sent_to(conn, &mailbox(state, key), day, most).await? >= most as usize {
        return Err(GuestError::TooManyToEmail);
    }
    if let Some(inviter) = inviter {
        let most = config.guest_links_per_inviter;
        if store::sent_by(conn, inviter, day, most).await? >= most as usize {
            return Err(GuestError::TooManyFromInviter);
        }
    }
    Ok(())
}

/// Hold the email `key` until the transaction ends: its links are counted one flow at a time.
async fn hold(conn: &impl ConnectionTrait, key: &str) -> Result<(), DbErr> {
    tokens::lock_key(conn, &format!("guest:{key}")).await
}

/// How the links keep whose they are once the grant is deleted: no email in it.
fn mailbox(state: &AppState, key: &str) -> String {
    keyed_hash(&state.config, "auth.guest.mailbox", key)
}

/// Keep the link of `token`, and give its end: the grant's, when that comes first.
async fn keep(
    state: &AppState,
    config: &AuthConfig,
    conn: &impl ConnectionTrait,
    grant: &Grant,
    token: &str,
) -> Result<DateTime<Utc>, DbErr> {
    let ttl = Duration::seconds(config.guest_link_ttl as i64);
    let expires_at = (rwfw_core::clock::now() + ttl).min(grant.expires_at);
    let mailbox = mailbox(state, &grant.email_key());
    store::add_link(conn, grant, &token_hash(token), &mailbox, expires_at).await?;
    Ok(expires_at)
}

async fn send<C>(
    state: &AppState,
    config: &AuthConfig,
    conn: &C,
    grant: &Grant,
) -> Result<(), GuestError>
where
    C: JobConnection + ConnectionTrait,
{
    let to = Address::parse(&grant.email).map_err(|_| GuestError::InvalidEmail)?;
    let token = rwfw_core::auth::random_token();
    let expires_at = keep(state, config, conn, grant, &token).await?;
    // As every mail with a link, it dies at half the link's life.
    let half = (expires_at - rwfw_core::clock::now())
        .to_std()
        .unwrap_or_default()
        / 2;
    let invite = mail::GuestInvite {
        to,
        grant: grant.id,
        token,
        expires_at,
        locale: grant.locale.clone(),
    };
    state
        .mail
        .send_in(conn, Delivery::new(invite).expire_after(half))
        .await?;
    Ok(())
}

/// The dead links and accesses go, on the pool, after the caller's transaction (SQLite's one
/// connection is the caller's until then).
fn sweep_later(state: &AppState) {
    let db = state.db.clone();
    tokio::spawn(async move {
        if let Err(error) = store::sweep(&db).await {
            tracing::warn!(error = %error, "Failed to sweep the dead guest links");
        }
    });
}

/// The link of `token` did not arrive: it is not among the live ones any more, and still counts in
/// the day's.
pub(crate) async fn undelivered(conn: &impl ConnectionTrait, token: &str) -> Result<(), DbErr> {
    store::give_up(conn, &token_hash(token)).await
}

/// Close the links and the accesses of the grants with this account behind: a reset of its password,
/// a change of its email. The grants stay, and a new link goes to the email the account has.
pub(crate) async fn close_account(conn: &impl ConnectionTrait, user_id: Uuid) -> Result<(), DbErr> {
    let ids = store::of_user(conn, user_id).await?;
    store::close(conn, &ids).await
}

// The pages' side.

/// The link of a page, used or late too, while its grant lives and the account behind it is the
/// same. Nothing is spent.
pub(crate) async fn of_token(state: &AppState, raw: &str) -> Result<Option<store::Link>, DbErr> {
    let Some(link) = store::link(&state.db, &token_hash(raw)).await? else {
        return Ok(None);
    };
    let same = store::account_matches(&state.db, &link.grant).await?;
    Ok(same.then_some(link))
}

/// What this browser opened.
pub(crate) async fn of_browser(state: &AppState, headers: &HeaderMap) -> Result<Opened, DbErr> {
    match core_guests::cookie_of(headers, &state.config) {
        Some(cookie) => store::opened(&state.db, &token_hash(&cookie)).await,
        None => Ok(Opened::default()),
    }
}

/// Whether `user` is whom the grant is for.
pub(crate) fn is_for(grant: &Grant, user: &CurrentUser) -> bool {
    match grant.user_id {
        Some(id) => id == user.id,
        None => grant.email_key() == email_key(&user.email),
    }
}

/// What a click on the button of the link's page gives.
pub(crate) enum Access {
    /// The access is open: the cookie of this browser, and the page to go to.
    Open { cookie: String, to: String },
    /// The link was used, or is late: another one may be asked for.
    Used(Box<Grant>),
    /// The grant ended, or never was.
    Nothing,
}

/// Spend the link of `raw` and open its grant in this browser, whose cookie gets a new value and
/// keeps the other grants of the same email. With `sign_out`, the session of that token ends too.
///
/// The account behind is locked before the grant, as every flow that takes both.
pub(crate) async fn open(
    state: &AppState,
    headers: &HeaderMap,
    raw: &str,
    sign_out: Option<&str>,
) -> Result<Access, AppError> {
    let config = AuthConfig::from_state(state);
    let hash = token_hash(raw);
    let Some(found) = store::link(&state.db, &hash).await? else {
        return Ok(Access::Nothing);
    };
    let old = core_guests::cookie_of(headers, &state.config).map(|cookie| token_hash(&cookie));

    let txn = state.db.begin().await?;
    if let Some(user_id) = found.grant.user_id {
        accounts::lock(&txn, user_id).await?;
    }
    let Some(grant) = store::lock_to_open(&txn, &found.grant, old.as_deref())
        .await?
        .filter(Grant::is_live)
    else {
        return Ok(Access::Nothing);
    };
    if !store::account_matches(&txn, &grant).await? {
        return Ok(Access::Nothing);
    }
    if store::spend(&txn, &hash).await? != Some(grant.id) {
        return Ok(Access::Used(Box::new(grant)));
    }
    store::use_up(&txn, grant.id).await?;
    let now = rwfw_core::clock::now();
    let ttl = Duration::seconds(config.guest_session_ttl as i64);
    let token = rwfw_core::auth::random_token();
    let new = token_hash(&token);
    store::open(
        &txn,
        &grant,
        (now + ttl).min(grant.expires_at),
        &new,
        old.as_deref(),
    )
    .await?;
    let opened = store::opened(&txn, &new).await?;
    if let Some(session) = sign_out {
        end_session(state, &txn, session).await?;
    }
    txn.commit().await?;
    tracing::info!(grant_id = %grant.id, "A guest opened their access");

    // The cookie lasts as long as the longest grant in it: the row decides when the access ends, and
    // the page of an ended one knows whose it was.
    let last = opened
        .live
        .iter()
        .chain(&opened.expired)
        .map(|grant| grant.expires_at)
        .max()
        .unwrap_or(grant.expires_at);
    let cookie = core_guests::cookie(&state.config, &token, (last - now).num_seconds());
    Ok(Access::Open {
        cookie,
        to: grant.opens,
    })
}

/// Sign out the account of the session `token`, and tell its open pages. The session of an SSO
/// provider stays: ending it leaves the app, and the person is on the way to the guest's page.
pub(crate) async fn end_session(
    state: &AppState,
    conn: &impl ConnectionTrait,
    token: &str,
) -> Result<(), AppError> {
    if let Some(user_id) = rwfw_core::auth::delete_session(conn, token).await? {
        let message = rwfw_core::bus::Message::new(rwfw_core::streams::SIGNED_OUT, user_id);
        state.bus.publish_in(conn, message).await?;
    }
    Ok(())
}

/// "Send me a new link", by the guest. With [`tokens::LIVE`] links alive nothing goes, and the answer
/// is the same: any of them opens.
pub(crate) async fn again(state: &AppState, grant_id: Uuid) -> Result<(), GuestError> {
    let txn = state.db.begin().await?;
    let grant = live(find(&txn, grant_id).await?)?;
    hold(&txn, &grant.email_key()).await?;
    if store::live_links(&txn, grant_id).await? >= tokens::LIVE {
        tracing::info!("A guest link was left out: the grant has enough of them alive");
        return Ok(());
    }
    resend(state, &txn, grant_id).await?;
    txn.commit().await?;
    Ok(())
}

/// The guest of this browser leaves: what the cookie opened closes, and the cookie goes. A request
/// without one is left alone.
pub(crate) async fn leave(state: &AppState, headers: &HeaderMap, response: &mut Response) {
    let Some(cookie) = core_guests::cookie_of(headers, &state.config) else {
        return;
    };
    if let Err(error) = store::close_cookie(&state.db, &token_hash(&cookie)).await {
        tracing::warn!(error = %error, "Failed to close a guest's access");
    }
    rwfw_core::auth::append_set_cookie(response, core_guests::cookie(&state.config, "", 0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_and_a_wrong_email_are_the_callers_answer() {
        let too_many = AppError::from(GuestError::TooManyToEmail);
        assert!(matches!(too_many, AppError::TooManyRequests { .. }));
        let invalid = AppError::from(GuestError::InvalidEmail);
        assert!(matches!(invalid, AppError::Validation(_)));
        let mistake = AppError::from(GuestError::InvalidEnd);
        assert!(matches!(mistake, AppError::Internal(_)));
    }
}
