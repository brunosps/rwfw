//! `auth.link_request` (R22a): every request that mails a link goes through the worker. The
//! request validates, counts its limits and enqueues this job; the worker looks the account up
//! and decides what to send. Neither the time of the answer nor the answer says whether the
//! address has an account.
//!
//! - The throttle (60 s, the second request dropped) is keyed by the purpose and the email's
//!   canonical form, as an HMAC: the key stays readable in `rwfw_jobs`.
//! - The token is made in the job's transaction with the mail's `send_in`; it never goes in the
//!   job's arguments, only in the mail's data, which are sensitive too.
//! - A mail asked for by someone not signed in counts in `auth.mail.to` by its recipient, on the
//!   job's first attempt: past it the mail is left out with an `info`. The notices of security
//!   and a support request do not count; a sign-in link counts in `auth.link.to`, apart.

use std::time::Duration;

use rwfw_core::app::AppState;
use rwfw_core::auth::{EmailConfirmation, email_key, email_to_store, keyed_hash};
use rwfw_core::config::AppConfig;
use rwfw_core::jobs::{Job, JobContext, JobError, job};
use rwfw_core::mail::{Address, Delivery};
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::accounts::{self, Account};
use crate::config::AuthConfig;
use crate::mail;
use crate::tokens::{self, Purpose};

/// A request that may mail a link.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkRequest {
    /// The throttle's key: [`LinkRequest::new`] makes it.
    pub key: String,
    pub request: Request,
    /// The language of who asked, which the mail takes. A job of before has none, nor has a
    /// command: `app.locale`.
    #[serde(default)]
    pub locale: Option<String>,
}

/// What was asked.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "purpose", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Request {
    /// "Forgot your password?", or `rwfw auth send-reset` (`support`).
    PasswordReset {
        email: String,
        #[serde(default)]
        support: bool,
    },
    /// A sign-up with the confirmation on: the password's hash, made in the request.
    Signup {
        email: String,
        name: String,
        password_hash: String,
    },
    /// "Send me a link" of the confirmation.
    EmailConfirmation { email: String },
    /// A change of the account's email to `new_email`.
    EmailChange { user_id: Uuid, new_email: String },
    /// "Send me a link to sign in", and where to go then.
    Login {
        email: String,
        #[serde(default)]
        return_to: Option<String>,
    },
    /// The support took the second factor of an account out (`second_factor::reset`), and its
    /// password with it (`new_password`).
    SecondFactorReleased { user_id: Uuid, new_password: bool },
}

impl Request {
    fn purpose(&self) -> &'static str {
        match self {
            Request::PasswordReset { support: true, .. } => "support",
            Request::PasswordReset { .. } => "password_reset",
            Request::Signup { .. } => "signup",
            Request::EmailConfirmation { .. } => "email_confirmation",
            Request::EmailChange { .. } => "email_change",
            Request::Login { .. } => "login",
            Request::SecondFactorReleased { .. } => "second_factor",
        }
    }

    fn subject(&self) -> String {
        match self {
            Request::PasswordReset { email, .. }
            | Request::Signup { email, .. }
            | Request::EmailConfirmation { email }
            | Request::Login { email, .. } => email_key(email),
            Request::EmailChange { user_id, new_email } => {
                format!("{user_id}|{}", email_key(new_email))
            }
            Request::SecondFactorReleased { user_id, .. } => user_id.to_string(),
        }
    }
}

impl LinkRequest {
    /// The job of `request`, with its throttle's key and the locale of the running request.
    pub fn new(config: &AppConfig, request: Request) -> Self {
        let value = format!("{}|{}", request.purpose(), request.subject());
        LinkRequest {
            key: keyed_hash(config, "auth.link_request", &value),
            request,
            locale: rwfw_core::i18n::current().map(|locale| locale.tag().to_string()),
        }
    }
}

#[job(
    name = "auth.link_request",
    queue = "mail",
    sensitive,
    unscoped = "the sign-in tables belong to no tenant",
    throttle = "60s",
    throttle_drop,
    attempts = 5,
    expire_after = "15m",
    key = "{key}",
    when = crate::config::any_mail_on
)]
impl Job for LinkRequest {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let state = ctx.state().clone();
        // The dead tokens, on the pool, before the job's transaction.
        if let Err(error) = tokens::sweep(&state.db).await {
            tracing::warn!(error = %error, "Failed to sweep the dead auth tokens");
        }
        let first = ctx.attempt() == 1;
        let locale = match &self.locale {
            Some(tag) => state.locale_for(tag),
            None => state.default_locale(),
        };
        let work = async {
            match self.request {
                Request::PasswordReset { email, support } => {
                    password_reset(&ctx, &state, &email, support, first).await
                }
                Request::Signup {
                    email,
                    name,
                    password_hash,
                } => signup(&ctx, &state, &email, &name, &password_hash, first).await,
                Request::EmailConfirmation { email } => {
                    email_confirmation(&ctx, &state, &email, first).await
                }
                Request::EmailChange { user_id, new_email } => {
                    email_change(&ctx, &state, user_id, &new_email, first).await
                }
                Request::Login { email, return_to } => {
                    login(&ctx, &state, &email, return_to.as_deref(), first).await
                }
                Request::SecondFactorReleased {
                    user_id,
                    new_password,
                } => second_factor_released(&ctx, &state, user_id, new_password).await,
            }
        };
        locale.scope(work).await
    }
}

/// The address a mail goes to: the one stored, never the one typed to find it.
fn address(email: &str) -> Option<Address> {
    match Address::parse(email) {
        Ok(address) => Some(address),
        Err(_) => {
            tracing::warn!("An auth mail was left out: the stored email is not an address");
            None
        }
    }
}

/// Count a mail asked for by someone not signed in: `false` when `auth.mail.to` refuses it.
async fn counted(state: &AppState, to: &str, first: bool) -> bool {
    counted_in(state, crate::limits::MAIL_TO, to, first).await
}

/// [`counted`], in the limit `name`.
async fn counted_in(state: &AppState, name: &'static str, to: &str, first: bool) -> bool {
    if !first {
        return true;
    }
    match state.limits.rate(name).hit(&email_key(to)).await {
        Ok(_) => true,
        Err(_) => {
            tracing::info!("An auth mail was left out: {name} is full for its address");
            false
        }
    }
}

/// The mail with a link dies at half the link's life.
fn half(ttl: u64) -> Duration {
    Duration::from_secs(ttl / 2)
}

/// The display names of the account's SSO providers.
async fn providers(
    db: &impl ConnectionTrait,
    config: &AuthConfig,
    account: &Account,
) -> anyhow::Result<Vec<String>> {
    let providers: Vec<String> = crate::org_sso::ways_in(db, config, account)
        .await?
        .into_iter()
        .map(|identity| identity.provider)
        .collect();
    Ok(crate::org_sso::provider_names(db, config, &providers).await?)
}

/// `before`, locked: `None` when it went away, its email changed since it was read, or it is blocked.
/// A link of the account never goes to an address it has just left.
async fn lock_same(
    db: &impl ConnectionTrait,
    before: &Account,
) -> Result<Option<Account>, sea_orm::DbErr> {
    let locked = accounts::lock(db, before.id).await?;
    Ok(locked.filter(|account| !account.blocked && account.email_key() == before.email_key()))
}

async fn password_reset(
    ctx: &JobContext,
    state: &AppState,
    email: &str,
    support: bool,
    first: bool,
) -> Result<(), JobError> {
    let config = AuthConfig::from_state(state);
    let Some(account) = accounts::find(&state.db, email).await? else {
        return Ok(());
    };
    let Some(to) = address(&account.email) else {
        return Ok(());
    };
    let providers = providers(&state.db, &config, &account).await?;
    let sso_only = !account.has_password() && !providers.is_empty();
    if !support && !counted(state, &account.email, first).await {
        return Ok(());
    }
    let txn = ctx.db().begin().await?;
    let Some(account) = lock_same(&txn, &account).await? else {
        return Ok(());
    };
    if sso_only && !config.password_reset_for_sso {
        // To whoever owns the address: the app's locale, never the one of who asked.
        state
            .default_locale()
            .scope(state.mail.send_in(
                &txn,
                mail::SsoOnly {
                    to,
                    providers,
                    link: false,
                },
            ))
            .await?;
    } else {
        send_reset(state, &txn, &account, to).await?;
    }
    txn.commit().await?;
    Ok(())
}

/// The notice that the support took the second factor out, with the link to a new password when the
/// old one went. To whoever owns the address: the app's locale, never the one of the support.
async fn second_factor_released(
    ctx: &JobContext,
    state: &AppState,
    user_id: Uuid,
    new_password: bool,
) -> Result<(), JobError> {
    let txn = ctx.db().begin().await?;
    let Some(account) = accounts::lock(&txn, user_id).await? else {
        return Ok(());
    };
    if account.blocked {
        return Ok(());
    }
    let Some(to) = address(&account.email) else {
        return Ok(());
    };
    let ttl = AuthConfig::from_state(state).ttl(Purpose::PasswordReset);
    let issued = match new_password && !account.has_password() {
        true => Some(
            tokens::issue(
                &txn,
                Purpose::PasswordReset,
                Some(account.id),
                &account.email,
                None,
                ttl,
            )
            .await?,
        ),
        false => None,
    };
    let (token, expires_at) = match issued {
        Some(issued) => (Some(issued.token), Some(issued.expires_at)),
        None => (None, None),
    };
    let notice = mail::SecondFactorNotice {
        to,
        notice: mail::Notice::Released,
        at: rwfw_core::clock::now(),
        token,
        expires_at,
    };
    state
        .default_locale()
        .scope(
            state
                .mail
                .send_in(&txn, Delivery::new(notice).expire_after(half(ttl))),
        )
        .await?;
    txn.commit().await?;
    Ok(())
}

/// A `password_reset` token and its mail, in `conn`'s transaction.
pub(crate) async fn send_reset<C>(
    state: &AppState,
    conn: &C,
    account: &Account,
    to: Address,
) -> anyhow::Result<()>
where
    C: rwfw_core::jobs::JobConnection + ConnectionTrait,
{
    let config = AuthConfig::from_state(state);
    let ttl = config.ttl(Purpose::PasswordReset);
    let issued = tokens::issue(
        conn,
        Purpose::PasswordReset,
        Some(account.id),
        &account.email,
        None,
        ttl,
    )
    .await?;
    let reset = mail::PasswordReset {
        to,
        token: issued.token,
        expires_at: issued.expires_at,
        set: !account.has_password(),
    };
    state
        .mail
        .send_in(conn, Delivery::new(reset).expire_after(half(ttl)))
        .await?;
    Ok(())
}

/// "Send me a link to sign in". With [`tokens::LIVE`] links alive nothing goes and no link goes
/// away: whoever asks without end does not lock the owner out, who enters by any of them. The limit
/// counts the mails that go, on the pool, before the transaction: SQLite has one connection.
async fn login(
    ctx: &JobContext,
    state: &AppState,
    email: &str,
    return_to: Option<&str>,
    first: bool,
) -> Result<(), JobError> {
    let config = AuthConfig::from_state(state);
    if !config.login_link {
        return Ok(());
    }
    let Some(account) = accounts::find(&state.db, email).await? else {
        return Ok(());
    };
    let Some(to) = address(&account.email) else {
        return Ok(());
    };
    let identities = crate::org_sso::ways_in(&state.db, &config, &account).await?;
    if config.held_by_sso(&account, &identities).is_empty()
        && tokens::live(&state.db, account.id, Purpose::Login, None).await? >= tokens::LIVE
    {
        tracing::info!("A sign-in link was left out: the account has enough of them alive");
        return Ok(());
    }
    if !counted_in(state, crate::limits::LINK_TO, &account.email, first).await {
        return Ok(());
    }
    let txn = ctx.db().begin().await?;
    let Some(account) = lock_same(&txn, &account).await? else {
        return Ok(());
    };
    let identities = crate::org_sso::ways_in(&txn, &config, &account).await?;
    let holding = config.holding(&account, &identities);
    if !holding.is_empty() {
        let providers = crate::org_sso::provider_names(&txn, &config, &holding).await?;
        // To whoever owns the address: the app's locale, never the one of who asked.
        let sso_only = mail::SsoOnly {
            to,
            providers,
            link: true,
        };
        state
            .default_locale()
            .scope(state.mail.send_in(&txn, sso_only))
            .await?;
    } else if tokens::live(&txn, account.id, Purpose::Login, None).await? < tokens::LIVE {
        let ttl = config.ttl(Purpose::Login);
        let issued = tokens::issue(
            &txn,
            Purpose::Login,
            Some(account.id),
            &account.email,
            return_to.map(|to| serde_json::json!({ "return_to": to })),
            ttl,
        )
        .await?;
        let link = mail::LoginLink {
            to,
            token: issued.token,
            expires_at: issued.expires_at,
        };
        state
            .mail
            .send_in(&txn, Delivery::new(link).expire_after(half(ttl)))
            .await?;
    }
    txn.commit().await?;
    Ok(())
}

async fn signup(
    ctx: &JobContext,
    state: &AppState,
    email: &str,
    name: &str,
    password_hash: &str,
    first: bool,
) -> Result<(), JobError> {
    let config = AuthConfig::from_state(state);
    let mode = state.email_confirmation();
    if mode == EmailConfirmation::Off {
        return Ok(());
    }
    let email = email_to_store(email);
    let key = email_key(&email);
    if !counted(state, &email, first).await {
        return Ok(());
    }
    let txn = ctx.db().begin().await?;
    tokens::lock_key(&txn, &key).await?;
    if let Some(account) = accounts::find(&txn, &email).await? {
        if account.blocked {
            return Ok(());
        }
        let Some(to) = address(&account.email) else {
            return Ok(());
        };
        let providers = providers(&txn, &config, &account).await?;
        let exists = mail::AccountExists {
            to,
            reason: mail::Exists::Signup,
            has_password: account.has_password(),
            providers,
        };
        // To the owner of the address: the app's locale, never the one of who signed up.
        state
            .default_locale()
            .scope(state.mail.send_in(&txn, exists))
            .await?;
        txn.commit().await?;
        return Ok(());
    }
    if accounts::key_taken(&txn, &key).await? {
        // The undo of a change holds the address.
        return Ok(());
    }
    let Some(to) = address(&email) else {
        return Ok(());
    };
    let ttl = config.ttl(Purpose::EmailConfirmation);
    let (purpose, user_id, data) = match mode {
        EmailConfirmation::Required => (
            Purpose::Signup,
            None,
            Some(serde_json::json!({ "name": name, "password_hash": password_hash })),
        ),
        _ => {
            let user_id = accounts::insert(&txn, name, &email, Some(password_hash), false).await?;
            (Purpose::EmailConfirmation, Some(user_id), None)
        }
    };
    let issued = tokens::issue(&txn, purpose, user_id, &email, data, ttl).await?;
    let confirmation = mail::EmailConfirmation {
        to,
        token: issued.token,
        expires_at: issued.expires_at,
        signup: purpose == Purpose::Signup,
    };
    state
        .mail
        .send_in(&txn, Delivery::new(confirmation).expire_after(half(ttl)))
        .await?;
    txn.commit().await?;
    Ok(())
}

async fn email_confirmation(
    ctx: &JobContext,
    state: &AppState,
    email: &str,
    first: bool,
) -> Result<(), JobError> {
    let Some(account) = accounts::find(&state.db, email).await? else {
        return Ok(());
    };
    if account.verified {
        return Ok(());
    }
    let Some(to) = address(&account.email) else {
        return Ok(());
    };
    if !counted(state, &account.email, first).await {
        return Ok(());
    }
    let txn = ctx.db().begin().await?;
    let Some(account) = lock_same(&txn, &account).await? else {
        return Ok(());
    };
    if !account.verified {
        send_confirmation(state, &txn, &account, to).await?;
    }
    txn.commit().await?;
    Ok(())
}

/// An `email_confirmation` token and its mail, in `conn`'s transaction.
pub(crate) async fn send_confirmation<C>(
    state: &AppState,
    conn: &C,
    account: &Account,
    to: Address,
) -> anyhow::Result<()>
where
    C: rwfw_core::jobs::JobConnection + ConnectionTrait,
{
    let config = AuthConfig::from_state(state);
    let ttl = config.ttl(Purpose::EmailConfirmation);
    let issued = tokens::issue(
        conn,
        Purpose::EmailConfirmation,
        Some(account.id),
        &account.email,
        None,
        ttl,
    )
    .await?;
    let confirmation = mail::EmailConfirmation {
        to,
        token: issued.token,
        expires_at: issued.expires_at,
        signup: false,
    };
    state
        .mail
        .send_in(conn, Delivery::new(confirmation).expire_after(half(ttl)))
        .await?;
    Ok(())
}

async fn email_change(
    ctx: &JobContext,
    state: &AppState,
    user_id: Uuid,
    new_email: &str,
    first: bool,
) -> Result<(), JobError> {
    let config = AuthConfig::from_state(state);
    let new_email = email_to_store(new_email);
    let new_key = email_key(&new_email);
    let Some(account) = accounts::load(&state.db, user_id).await? else {
        return Ok(());
    };
    if !account.verified || account.email_key() == new_key {
        return Ok(());
    }
    let owner = accounts::find(&state.db, &new_email).await?;
    let reserved = owner.is_none() && tokens::reserved(&state.db, &new_key).await?;
    let to_new = match &owner {
        Some(owner) => address(&owner.email),
        None if reserved => None,
        None => address(&new_email),
    };
    let to_new = match to_new {
        Some(to) if counted(state, to.email(), first).await => Some(to),
        _ => None,
    };
    let txn = ctx.db().begin().await?;
    let Some(account) = accounts::lock(&txn, user_id).await? else {
        return Ok(());
    };
    if !account.verified || account.blocked {
        return Ok(());
    }
    if let Some(to) = to_new {
        match &owner {
            Some(owner) if owner.blocked => {}
            Some(owner) => {
                let providers = providers(&txn, &config, owner).await?;
                let exists = mail::AccountExists {
                    to,
                    reason: mail::Exists::EmailChange,
                    has_password: owner.has_password(),
                    providers,
                };
                // To the owner of the address: the app's locale, never the one of who asked.
                state
                    .default_locale()
                    .scope(state.mail.send_in(&txn, exists))
                    .await?;
            }
            None => {
                let ttl = config.ttl(Purpose::EmailChange);
                let issued = tokens::issue(
                    &txn,
                    Purpose::EmailChange,
                    Some(account.id),
                    &account.email,
                    Some(serde_json::json!({ "new_email": new_email })),
                    ttl,
                )
                .await?;
                let change = mail::EmailChange {
                    to,
                    token: issued.token,
                    expires_at: issued.expires_at,
                };
                state
                    .mail
                    .send_in(&txn, Delivery::new(change).expire_after(half(ttl)))
                    .await?;
            }
        }
    }
    if let Some(current) = address(&account.email) {
        let requested = mail::EmailChangeRequested {
            to: current,
            new_email: accounts::masked(&new_email),
        };
        state.mail.send_in(&txn, requested).await?;
    }
    txn.commit().await?;
    Ok(())
}
