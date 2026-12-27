//! The second step of a sign-in (R39): the code of an authenticator app, the recovery codes for who
//! lost it, and how the support lets a person in who lost both. The guide is
//! `docs/SECOND_FACTOR.md`.
//!
//! The core keeps a session that owes the code out of everything (`rwfw_core::auth`); here is who
//! gives the code, and what an account has. Every change starts with the account's lock.

pub mod recovery;
pub mod totp;

use std::collections::HashMap;

use rwfw_core::app::AppState;
use rwfw_core::client_ip::ClientIp;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::i18n;
use rwfw_core::jobs::{JobConnection, Jobs};
use rwfw_core::mail::Address;
use rwfw_core::seal::{SealError, Sealer};
use rwfw_core::sql::{Sql, get_time, sql};
use sea_orm::{ConnectionTrait, DbErr, TransactionTrait};
use uuid::Uuid;

use crate::accounts::{self, Account};
use crate::config::AuthConfig;
use crate::jobs::{LinkRequest, Request};
use crate::limits::{self, Attempts};
use crate::mail::{Notice, SecondFactorNotice};
use recovery::RecoveryCode;
use totp::Secret;

/// The field of a code, which takes a recovery code too. `rwfw_core::flash` never keeps it.
pub(crate) const FIELD: &str = "one_time_code";
/// The purposes of the encryption: the secret of an account, and the one a page proposes.
const KEPT: &str = "auth.second_factor";
const PROPOSED: &str = "auth.second_factor.proposal";
/// The wrong codes in a row that mail the person: whoever types them passed the first step.
const WARN_AT: i32 = 5;

/// Whether the account has a second factor.
pub async fn is_on(db: &impl ConnectionTrait, user_id: Uuid) -> Result<bool, DbErr> {
    sql!("SELECT 1 AS found FROM auth_users WHERE id = {user_id} AND second_factor_at IS NOT NULL")
        .optional(db)
        .await
        .map(|row| row.is_some())
}

/// The squares of the QR of `text`: the size of its side, and the path of the dark ones in an SVG.
/// The page draws it, so the secret goes to no service.
pub(crate) fn qr(text: &str) -> anyhow::Result<(usize, String)> {
    use std::fmt::Write as _;
    let code = qrcode::QrCode::new(text)
        .map_err(|error| anyhow::anyhow!("the QR of the setup: {error}"))?;
    let side = code.width();
    let mut path = String::new();
    for (at, color) in code.to_colors().into_iter().enumerate() {
        if color == qrcode::Color::Dark {
            let _ = write!(path, "M{} {}h1v1h-1z", at % side, at / side);
        }
    }
    Ok((side, path))
}

/// The recovery codes the account did not use yet.
pub async fn recovery_left(db: &impl ConnectionTrait, user_id: Uuid) -> Result<i64, DbErr> {
    sql!(
        "SELECT COUNT(*) AS n FROM auth_recovery_codes \
         WHERE user_id = {user_id} AND used_at IS NULL"
    )
    .one(db)
    .await?
    .try_get("", "n")
}

/// The app does not serve a setup that cannot encrypt: a server that nobody said is `development`, and
/// without `RWFW_SECRET_KEY`. A command of such a machine still runs.
pub(crate) fn check_key(state: &AppState) -> anyhow::Result<()> {
    let config = &state.config;
    let weak = |secret: Vec<u8>| secret.len() < rwfw_core::seal::LEAST_SECRET;
    let undeclared = config.is_development() && !config.is_development_declared();
    if state.second_factor().enabled()
        && (Sealer::new(config, KEPT).is_err()
            || undeclared && config.secret_key().is_some_and(weak))
    {
        anyhow::bail!(
            "auth.second_factor encrypts the secrets of the authenticators: set RWFW_SECRET_KEY, \
             with {} characters or more, or RWFW_ENV=development, as `rwfw dev` does",
            rwfw_core::seal::LEAST_SECRET
        );
    }
    Ok(())
}

fn field_error(message: &str) -> AppError {
    AppError::Validation(HashMap::from([(
        FIELD.to_string(),
        vec![message.to_string()],
    )]))
}

pub(crate) fn wrong_code() -> AppError {
    field_error(i18n::key!("auth.errors.wrong_code"))
}

enum Verdict {
    Right,
    Wrong,
    /// Right, and used before: a form sent twice. It counts as a wrong one.
    Used,
    /// The secret does not open: `RWFW_SECRET_KEY` changed. It is no mistake of the person.
    Unreadable,
}

/// Take the code `typed` by the person of `user_id`, or a recovery code: once, and counted, whatever
/// the request does next. The inner error is the answer to a refusal of the limits.
pub(crate) async fn check(
    state: &AppState,
    ip: &ClientIp,
    user_id: Uuid,
    typed: &str,
) -> Result<Result<(), axum::response::Response>, AppError> {
    let recovery = RecoveryCode::parse(typed);
    let key = user_id.to_string();
    let refused = |limited| limits::refused_on(state, limited, Attempts::SecondFactor, FIELD);
    let pair = match state
        .limits
        .rate(limits::SECOND_FACTOR_IP)
        .hit_with_ip(&key, ip)
        .await
    {
        Ok(hit) => hit,
        Err(limited) => return Ok(Err(refused(limited))),
    };
    // Nobody guesses a recovery code, and it is the way in of an owner whose day someone else
    // used up.
    let day = match recovery {
        Some(_) => None,
        None => match state.limits.rate(limits::SECOND_FACTOR_DAY).hit(&key).await {
            Ok(hit) => Some(hit),
            Err(limited) => {
                pair.undo().await;
                return Ok(Err(refused(limited)));
            }
        },
    };
    let verdict = verify(state, user_id, typed, recovery).await;
    match verdict {
        Ok(Verdict::Wrong) => return Err(wrong_code()),
        Ok(Verdict::Used) => return Err(field_error(i18n::key!("auth.errors.used_code"))),
        Ok(Verdict::Right) => {
            let pair = state.limits.rate(limits::SECOND_FACTOR_IP);
            pair.reset_with_ip(&key, ip).await;
        }
        Ok(Verdict::Unreadable) | Err(_) => pair.undo().await,
    }
    if let Some(day) = day {
        day.undo().await;
    }
    match verdict.map_err(AppError::Internal)? {
        Verdict::Right => Ok(Ok(())),
        _ => Err(field_error(i18n::key!("auth.errors.code_unavailable"))),
    }
}

/// [`check`]'s own transaction: the code is used, or the error counted, before anything else runs.
async fn verify(
    state: &AppState,
    user_id: Uuid,
    typed: &str,
    recovery: Option<RecoveryCode>,
) -> anyhow::Result<Verdict> {
    let txn = state.db.begin().await?;
    let Some(account) = accounts::lock(&txn, user_id).await? else {
        return Ok(Verdict::Wrong);
    };
    let row = sql!("SELECT secret FROM auth_second_factors WHERE user_id = {user_id}")
        .optional(&txn)
        .await?;
    let Some(row) = row else {
        return Ok(Verdict::Wrong);
    };
    let by_recovery = recovery.is_some();
    let mut refusal = Verdict::Wrong;
    let used = match recovery {
        Some(code) => {
            let (hash, now) = (code.hash(user_id), Sql::now());
            sql!(
                "UPDATE auth_recovery_codes SET used_at = {now} \
                 WHERE user_id = {user_id} AND code_hash = {hash} AND used_at IS NULL"
            )
            .execute(&txn)
            .await?
        }
        None => {
            let sealed: String = row.try_get("", "secret")?;
            let opened = Sealer::new(&state.config, KEPT)
                .and_then(|sealer| sealer.open(user_id.as_bytes(), &sealed))
                .and_then(|bytes| Secret::from_bytes(bytes).ok_or(SealError::Broken));
            let secret = match opened {
                Ok(secret) => secret,
                Err(error) => {
                    tracing::error!(%user_id, "The authenticator of an account does not open: {error}");
                    return Ok(Verdict::Unreadable);
                }
            };
            match secret.check(typed, rwfw_core::clock::now()) {
                Some(step) => {
                    refusal = Verdict::Used;
                    sql!(
                        "UPDATE auth_second_factors SET last_step = {step} \
                         WHERE user_id = {user_id} AND last_step < {step}"
                    )
                    .execute(&txn)
                    .await?
                }
                None => 0,
            }
        }
    };
    if used == 1 {
        sql!("UPDATE auth_second_factors SET failures = 0 WHERE user_id = {user_id}")
            .execute(&txn)
            .await?;
        if by_recovery {
            let left = recovery_left(&txn, user_id).await?;
            record(&txn, user_id, "recovery_used", OWNER, None).await?;
            notify(state, &txn, &account, Notice::RecoveryUsed { left }).await?;
        }
        txn.commit().await?;
        return Ok(Verdict::Right);
    }
    let failures: i32 = sql!(
        "UPDATE auth_second_factors SET failures = failures + 1 WHERE user_id = {user_id} \
         RETURNING failures"
    )
    .one(&txn)
    .await?
    .try_get("", "failures")?;
    if failures == WARN_AT {
        record(&txn, user_id, "failures", "unknown", None).await?;
        notify(state, &txn, &account, Notice::Failures).await?;
    }
    txn.commit().await?;
    Ok(refusal)
}

/// Who did it, in the log, when it was the person.
const OWNER: &str = "owner";

/// What happened to the second factor of an account, for `auth_second_factor_events`.
async fn record(
    conn: &impl ConnectionTrait,
    user_id: Uuid,
    event: &str,
    actor: &str,
    reason: Option<&str>,
) -> Result<(), DbErr> {
    let (id, now) = (Uuid::now_v7(), Sql::now());
    sql!(
        "INSERT INTO auth_second_factor_events (id, user_id, event, actor, reason, created_at) \
         VALUES ({id}, {user_id}, {event}, {actor}, {reason}, {now})"
    )
    .execute(conn)
    .await?;
    tracing::info!(%user_id, event, actor, "Second factor");
    Ok(())
}

/// The mail about it, in an app that sends mail.
async fn notify<C>(
    state: &AppState,
    conn: &C,
    account: &Account,
    notice: Notice,
) -> anyhow::Result<()>
where
    C: JobConnection + ConnectionTrait,
{
    if !crate::config::second_factor_mail_on(&state.config) {
        return Ok(());
    }
    let Ok(to) = Address::parse(&account.email) else {
        return Ok(());
    };
    let mail = SecondFactorNotice {
        to,
        notice,
        at: rwfw_core::clock::now(),
        token: None,
        expires_at: None,
    };
    state.mail.send_in(conn, mail).await?;
    Ok(())
}

/// The secret a page proposes, for a cookie: of this person in this session, and of nobody else.
pub(crate) fn seal_proposal(
    state: &AppState,
    user_id: Uuid,
    session: &str,
    secret: &Secret,
) -> anyhow::Result<String> {
    let sealer = Sealer::new(&state.config, PROPOSED)?;
    Ok(sealer.seal(&proposal_owner(user_id, session), secret.bytes()))
}

pub(crate) fn open_proposal(
    state: &AppState,
    user_id: Uuid,
    session: &str,
    sealed: &str,
) -> Option<Secret> {
    let sealer = Sealer::new(&state.config, PROPOSED).ok()?;
    let opened = sealer
        .open(&proposal_owner(user_id, session), sealed)
        .ok()?;
    Secret::from_bytes(opened)
}

fn proposal_owner(user_id: Uuid, session: &str) -> Vec<u8> {
    format!("{user_id}:{}", rwfw_core::auth::session_token_hash(session)).into_bytes()
}

/// Turn the second factor on, in the session `session`, with the `step` of the code that proved the
/// authenticator: it is used already. The other sessions go; the API tokens stay. It gives the
/// recovery codes and the new value of the session, or `None` when the account has one, or the session
/// went away meanwhile (a new password takes it out).
pub(crate) async fn turn_on(
    state: &AppState,
    user_id: Uuid,
    session: &str,
    secret: &Secret,
    step: i64,
) -> anyhow::Result<Option<(Vec<RecoveryCode>, String)>> {
    let sealed = Sealer::new(&state.config, KEPT)?.seal(user_id.as_bytes(), secret.bytes());
    let txn = state.db.begin().await?;
    let Some(account) = accounts::lock(&txn, user_id).await? else {
        return Ok(None);
    };
    if is_on(&txn, user_id).await? {
        return Ok(None);
    }
    let Some(session) = rwfw_core::auth::renew_session(&txn, session, true).await? else {
        return Ok(None);
    };
    let now = Sql::now();
    sql!(
        "INSERT INTO auth_second_factors (user_id, secret, last_step, created_at) \
         VALUES ({user_id}, {sealed}, {step}, {now})"
    )
    .execute(&txn)
    .await?;
    sql!("UPDATE auth_users SET second_factor_at = {now} WHERE id = {user_id}")
        .execute(&txn)
        .await?;
    let codes = replace_codes(&txn, user_id).await?;
    rwfw_core::auth::revoke_sessions(&txn, user_id, Some(&session)).await?;
    accounts::sessions_revoked(&state.bus, &txn, user_id).await?;
    record(&txn, user_id, "on", OWNER, None).await?;
    notify(state, &txn, &account, Notice::On).await?;
    txn.commit().await?;
    Ok(Some((codes, session)))
}

/// Turn it off, by the person of the session `session`, who gave a code: the other sessions go, and
/// this one has a new value. `None` when it was off, or the session went away.
pub(crate) async fn turn_off(
    state: &AppState,
    user_id: Uuid,
    session: &str,
) -> anyhow::Result<Option<String>> {
    let txn = state.db.begin().await?;
    let Some(account) = accounts::lock(&txn, user_id).await? else {
        return Ok(None);
    };
    if !is_on(&txn, user_id).await? {
        return Ok(None);
    }
    let Some(session) = rwfw_core::auth::renew_session(&txn, session, false).await? else {
        return Ok(None);
    };
    take_out(&txn, user_id).await?;
    rwfw_core::auth::revoke_sessions(&txn, user_id, Some(&session)).await?;
    accounts::sessions_revoked(&state.bus, &txn, user_id).await?;
    record(&txn, user_id, "off", OWNER, None).await?;
    notify(state, &txn, &account, Notice::Off).await?;
    txn.commit().await?;
    Ok(Some(session))
}

/// New recovery codes, by the person, who gave a code. `None` without a second factor.
pub(crate) async fn new_codes(
    state: &AppState,
    user_id: Uuid,
) -> anyhow::Result<Option<Vec<RecoveryCode>>> {
    let txn = state.db.begin().await?;
    let Some(account) = accounts::lock(&txn, user_id).await? else {
        return Ok(None);
    };
    if !is_on(&txn, user_id).await? {
        return Ok(None);
    }
    let codes = replace_codes(&txn, user_id).await?;
    record(&txn, user_id, "codes", OWNER, None).await?;
    notify(state, &txn, &account, Notice::Codes).await?;
    txn.commit().await?;
    Ok(Some(codes))
}

async fn replace_codes(
    conn: &impl ConnectionTrait,
    user_id: Uuid,
) -> Result<Vec<RecoveryCode>, DbErr> {
    sql!("DELETE FROM auth_recovery_codes WHERE user_id = {user_id}")
        .execute(conn)
        .await?;
    let codes = RecoveryCode::generate();
    for code in &codes {
        let hash = code.hash(user_id);
        sql!("INSERT INTO auth_recovery_codes (user_id, code_hash) VALUES ({user_id}, {hash})")
            .execute(conn)
            .await?;
    }
    Ok(codes)
}

/// The authenticator, the recovery codes and the mark of the account, together. Who calls takes the
/// other sessions out: one that owes the code would become complete.
async fn take_out(conn: &impl ConnectionTrait, user_id: Uuid) -> Result<(), DbErr> {
    sql!("DELETE FROM auth_recovery_codes WHERE user_id = {user_id}")
        .execute(conn)
        .await?;
    sql!("DELETE FROM auth_second_factors WHERE user_id = {user_id}")
        .execute(conn)
        .await?;
    sql!("UPDATE auth_users SET second_factor_at = NULL WHERE id = {user_id}")
        .execute(conn)
        .await?;
    Ok(())
}

/// The undo of a change of email: an authenticator turned on after `since` goes, since it may be of
/// whoever changed the email. The undo signs every session out.
pub(crate) async fn undo_since(
    conn: &impl ConnectionTrait,
    user_id: Uuid,
    since: chrono::DateTime<chrono::Utc>,
) -> Result<(), DbErr> {
    let row = sql!("SELECT second_factor_at FROM auth_users WHERE id = {user_id}")
        .optional(conn)
        .await?;
    let on = match row {
        Some(row) => get_time(&row, "second_factor_at")?,
        None => None,
    };
    if on.is_some_and(|on| on >= since) {
        take_out(conn, user_id).await?;
        record(conn, user_id, "undone", "email_revert", None).await?;
    }
    Ok(())
}

/// Who lets a person in who lost the phone and the recovery codes, and why: both stay in
/// `auth_second_factor_events`.
#[derive(Debug, Clone)]
pub struct Reset {
    by: String,
    why: String,
    keep_password: bool,
}

impl Reset {
    pub fn by(who: impl Into<String>, why: impl Into<String>) -> Self {
        Self {
            by: who.into(),
            why: why.into(),
            keep_password: false,
        }
    }

    /// Leave the account's password as it is. Without this it stops working, and the mail has the
    /// link to a new one: who found the password out would only wait for the support to take the
    /// second step away. An app that sends no link to a new password needs it.
    pub fn keep_password(mut self) -> Self {
        self.keep_password = true;
        self
    }
}

/// Why [`reset`] did not.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ResetError {
    #[error("no account has this id")]
    NoAccount,
    #[error("the account has no second factor")]
    NotOn,
    #[error("say who does it and why")]
    NoReason,
    #[error(
        "the app has no way to send a link to a new password (auth.password_reset or \
         auth.invites): keep the password"
    )]
    NoLink,
    #[error("{0:#}")]
    Db(anyhow::Error),
}

impl From<anyhow::Error> for ResetError {
    fn from(error: anyhow::Error) -> Self {
        ResetError::Db(error)
    }
}

impl From<DbErr> for ResetError {
    fn from(error: DbErr) -> Self {
        ResetError::Db(error.into())
    }
}

/// Take the second factor of an account out, for a person who lost the phone and the recovery codes,
/// in the caller's transaction: the sessions go, the API tokens of the person stop, the password
/// stops working ([`Reset::keep_password`]), and the person gets a mail. `rwfw auth
/// reset-second-factor` does the same.
///
/// The app checks who may do it, and that the person is who they say. Put
/// [`Confirmed`](rwfw_core::auth::Confirmed) on the route.
pub async fn reset<C>(
    state: &AppState,
    conn: &C,
    user_id: Uuid,
    reset: Reset,
) -> Result<(), ResetError>
where
    C: JobConnection + ConnectionTrait,
{
    let auth = AuthConfig::from_state(state);
    release(&state.config, &auth, &state.jobs, conn, user_id, &reset).await?;
    accounts::credentials_changed(state, conn, user_id).await?;
    Ok(())
}

/// [`reset`] without the bus, which a command does not have.
pub(crate) async fn release<C>(
    config: &AppConfig,
    auth: &AuthConfig,
    jobs: &Jobs,
    conn: &C,
    user_id: Uuid,
    reset: &Reset,
) -> Result<(), ResetError>
where
    C: JobConnection + ConnectionTrait,
{
    let (by, why) = (reset.by.trim(), reset.why.trim());
    if by.is_empty() || why.is_empty() {
        return Err(ResetError::NoReason);
    }
    let why: String = why.chars().take(500).collect();
    let account = accounts::lock(conn, user_id)
        .await?
        .ok_or(ResetError::NoAccount)?;
    if !is_on(conn, user_id).await? {
        return Err(ResetError::NotOn);
    }
    let new_password = account.has_password() && !reset.keep_password;
    if new_password {
        // One link of an hour is not enough: another has to be there to ask for.
        if !auth.password_login || !(auth.password_reset || auth.invites) {
            return Err(ResetError::NoLink);
        }
        accounts::set_password(conn, user_id, None).await?;
    }
    take_out(conn, user_id).await?;
    rwfw_core::auth::revoke_sessions(conn, user_id, None).await?;
    rwfw_core::auth::mark_credentials_changed(conn, user_id).await?;
    record(conn, user_id, "released", by, Some(&why)).await?;
    if crate::config::second_factor_mail_on(config) {
        let request = Request::SecondFactorReleased {
            user_id,
            new_password,
        };
        jobs.enqueue_in(conn, LinkRequest::new(config, request))
            .await
            .map_err(|error| ResetError::Db(error.into()))?;
    }
    Ok(())
}
