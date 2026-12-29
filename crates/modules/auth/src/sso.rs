//! The SSO of R22a: the cookie that ties a sign-in to the browser that started it, and what a
//! callback does with the identity the provider returned. It replaces the link by the email
//! alone: an account with the same email gets the identity only when the provider confirmed the
//! email and the account cannot be someone else's (it has the mark, or no password, or the browser
//! is signed in to it).

use axum::http::HeaderMap;
use rwfw_core::app::AppState;
use rwfw_core::auth::{PASSED_SECOND_FACTOR, email_key};
use rwfw_core::i18n::{self, Locale};
use rwfw_core::jobs::JobConnection;
use rwfw_core::sql::{Sql, sql};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, DbErr, EntityTrait,
    QueryFilter, Set, TransactionTrait,
};
use uuid::Uuid;

use crate::accounts::{self, Account, Proof};
use crate::entry::{self, Method};
use crate::models::oauth_identity::{
    ActiveModel as IdentityActiveModel, Column as IdentityColumn, Entity as IdentityEntity,
};
use crate::org_sso::rules::in_domains;
use crate::repositories::oauth_repo::ExternalIdentity;
use crate::tokens;

/// The cookie of the sign-in under way: the OIDC `state`, set at the start and checked at the
/// callback. Without it, whoever started a sign-in could send the provider's URL to someone else,
/// and the callback in their browser would sign them in to the starter's account, or link their
/// identity to it.
pub const STATE_COOKIE: &str = "rwfw_sso_state";

const STATE_TTL: i64 = 600;

/// The cookie goes only to the SSO routes.
const STATE_PATH: &str = "/auth/sso";

/// `Set-Cookie` of the state, for the start's redirect.
pub fn state_cookie(state: &str, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{STATE_COOKIE}={state}; Path={STATE_PATH}; HttpOnly; SameSite=Lax; Max-Age={STATE_TTL}{secure}"
    )
}

/// `Set-Cookie` that takes the state out, on every callback.
pub fn expired_state_cookie() -> String {
    format!("{STATE_COOKIE}=; Path={STATE_PATH}; HttpOnly; SameSite=Lax; Max-Age=0")
}

/// Whether the request's state cookie is `state`.
pub fn state_matches(headers: &HeaderMap, state: &str) -> bool {
    let Some(cookies) = headers
        .get(axum::http::header::COOKIE)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    cookies.split(';').any(|cookie| {
        cookie
            .trim()
            .split_once('=')
            .is_some_and(|(name, value)| name == STATE_COOKIE && same(value, state))
    })
}

/// Equal in a time that does not depend on where they differ.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |diff, (x, y)| diff | (x ^ y))
            == 0
}

/// Whether the cookies go with `Secure`: outside development, or behind an HTTPS proxy.
pub fn secure_cookie(state: &AppState, headers: &HeaderMap) -> bool {
    !state.config.is_development()
        || headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            .map(|proto| proto.eq_ignore_ascii_case("https"))
            .unwrap_or(false)
}

/// What the callback does with an identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    SignIn(Uuid),
    Refused(Refusal),
}

/// Why it does not sign in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The provider did not confirm the email and `require_verified_email` is on.
    NotVerified,
    /// An account uses the email and the provider did not confirm it, or two accounts do, or a
    /// live undo of a change of email reserves it: "Sign in with your usual method."
    UsualMethod,
    /// An account with a password and without the mark uses the email: "Sign in with its
    /// password, then use the provider again."
    PasswordFirst,
    /// The same, in an app without the password sign-in: "Ask an administrator."
    AskAdmin,
}

impl Refusal {
    /// [`message`](Self::message) in `locale`, from the catalogs: what the callback flashes.
    pub(crate) fn translated(self, locale: &Locale, provider: &str) -> String {
        match self {
            Refusal::NotVerified => locale.t(i18n::key!("auth.flash.sso_not_allowed")),
            Refusal::UsualMethod => locale.t(i18n::key!("auth.flash.sso_usual_method")),
            Refusal::PasswordFirst => locale.t_with(
                i18n::key!("auth.flash.sso_password_first"),
                &[("provider", &provider)],
            ),
            Refusal::AskAdmin => locale.t(i18n::key!("auth.flash.sso_ask_admin")),
        }
    }

    /// The refusal in English.
    pub fn message(self, provider: &str) -> String {
        match self {
            Refusal::NotVerified => "SSO user is not allowed".to_string(),
            Refusal::UsualMethod => {
                "An account already uses this email. Sign in with your usual method.".to_string()
            }
            Refusal::PasswordFirst => format!(
                "An account already uses this email. Sign in with its password, then use \
                 {provider} again."
            ),
            Refusal::AskAdmin => {
                "An account already uses this email. Ask an administrator.".to_string()
            }
        }
    }
}

/// Whose provider answered.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Source<'a> {
    /// One of the config's, which are the whole app's.
    App { require_verified_email: bool },
    /// An organization's (R36), which speaks for the emails at `domains` and is who confirms them.
    /// The email of the identity is there: `org_sso::rules::speaks_for`.
    Org { domains: &'a [String] },
}

/// What [`resolve_in`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resolved {
    Account {
        user_id: Uuid,
        /// Made now.
        created: bool,
        blocked: bool,
    },
    Refused(Refusal),
}

/// Resolve the identity to an account, in a transaction with the email's key locked.
/// `session` is the token of the callback's session (a pending one included), never a datum kept at
/// the start. It is read again with the account locked: a link that proved the mailbox while the
/// provider answered signed it out.
pub async fn resolve(
    state: &AppState,
    identity: &ExternalIdentity,
    require_verified_email: bool,
    session: Option<&str>,
) -> anyhow::Result<Outcome> {
    let txn = state.db.begin().await?;
    let source = Source::App {
        require_verified_email,
    };
    match resolve_in(state, &txn, identity, source, session).await? {
        Resolved::Account { user_id, .. } => {
            txn.commit().await?;
            Ok(Outcome::SignIn(user_id))
        }
        Resolved::Refused(refusal) => Ok(Outcome::Refused(refusal)),
    }
}

/// [`resolve`] in the caller's transaction, which goes back when it refuses.
pub(crate) async fn resolve_in(
    state: &AppState,
    txn: &DatabaseTransaction,
    identity: &ExternalIdentity,
    source: Source<'_>,
    session: Option<&str>,
) -> anyhow::Result<Resolved> {
    let password_login = crate::config::AuthConfig::from_state(state).password_login;
    let key = email_key(&identity.email);
    tokens::lock_key(txn, &key).await?;

    let existing = IdentityEntity::find()
        .filter(IdentityColumn::Provider.eq(identity.provider.as_str()))
        .filter(IdentityColumn::Subject.eq(identity.subject.as_str()))
        .one(txn)
        .await?;
    if let Some(existing) = existing {
        let user_id = existing.user_id;
        // Before the identity's row, as every flow that takes both.
        let Some(account) = accounts::lock(txn, user_id).await? else {
            anyhow::bail!("the identity's account is gone");
        };
        // The account left the company's domains: its provider opens it no more, and this is a new
        // identity.
        if let Source::Org { domains } = source
            && !in_domains(&account.email, domains)
        {
            IdentityEntity::delete_by_id(existing.id).exec(txn).await?;
            return resolve_new(state, txn, identity, source, session, password_login, &key).await;
        }
        let mut active: IdentityActiveModel = existing.into();
        active.email = Set(Some(identity.email.clone()));
        active.email_verified = Set(identity.email_verified);
        active.claims = Set(identity.claims.clone());
        active.updated_at = Set(rwfw_core::clock::now().fixed_offset());
        active.update(txn).await?;
        // The path of the SSO-only accounts made before the mark existed: the provider confirms
        // the account's own email, and no password could be someone else's.
        if identity.email_verified
            && !account.verified
            && !account.has_password()
            && account.email_key() == key
        {
            mark(state, txn, &account, &identity.provider).await?;
        }
        return Ok(Resolved::Account {
            user_id,
            created: false,
            blocked: account.blocked,
        });
    }
    resolve_new(state, txn, identity, source, session, password_login, &key).await
}

/// An identity no account has: the table of `docs/SSO.md`, "User Policy".
async fn resolve_new(
    state: &AppState,
    txn: &DatabaseTransaction,
    identity: &ExternalIdentity,
    source: Source<'_>,
    session: Option<&str>,
    password_login: bool,
    key: &str,
) -> anyhow::Result<Resolved> {
    let refused = |refusal| Ok(Resolved::Refused(refusal));
    if let Source::App {
        require_verified_email: true,
    } = source
        && !identity.email_verified
    {
        return refused(Refusal::NotVerified);
    }

    let ids: Vec<Uuid> = rwfw_core::auth::users_with_email_key(txn, key)
        .await?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let account_id = match ids.as_slice() {
        [] => None,
        [one] => Some(*one),
        many => match signed_in(txn, session)
            .await?
            .filter(|id| many.contains(id))
        {
            Some(id) => Some(id),
            None => return refused(Refusal::UsualMethod),
        },
    };
    let Some(account_id) = account_id else {
        if tokens::reserved(txn, key).await? {
            return refused(Refusal::UsualMethod);
        }
        let first = match source {
            Source::App { .. } => accounts::First::IsAdmin,
            // A company of the app's customers does not make the app's administrator.
            Source::Org { .. } => accounts::First::IsAsTheOthers,
        };
        let user_id = accounts::insert_with(
            txn,
            &identity.name,
            &identity.email,
            None,
            identity.email_verified,
            first,
        )
        .await?;
        create_identity(txn, user_id, identity).await?;
        return Ok(Resolved::Account {
            user_id,
            created: true,
            blocked: false,
        });
    };
    let Some(account) = accounts::lock(txn, account_id).await? else {
        anyhow::bail!("the account went away");
    };
    if account.email_key() != key {
        // It left this address while the lock waited.
        return refused(Refusal::UsualMethod);
    }
    let here = signed_in(txn, session).await? == Some(account.id);
    // A new way in to an account with a second factor waits for a session that gave the code: it
    // would outlive the authenticator.
    if !here && crate::second_factor::is_on(txn, account.id).await? {
        return refused(match password_login && account.has_password() {
            true => Refusal::PasswordFirst,
            false => Refusal::UsualMethod,
        });
    }
    let marks = if !identity.email_verified {
        if !here {
            return refused(Refusal::UsualMethod);
        }
        false
    } else if account.verified {
        false
    } else if !account.has_password() || here {
        true
    } else if password_login {
        return refused(Refusal::PasswordFirst);
    } else {
        return refused(Refusal::AskAdmin);
    };
    // A blocked account gets nothing new of a company: the session only shows it the block.
    let new = !(account.blocked && matches!(source, Source::Org { .. }));
    if new {
        create_identity(txn, account.id, identity).await?;
    }
    if new && marks {
        mark(state, txn, &account, &identity.provider).await?;
    }
    Ok(Resolved::Account {
        user_id: account.id,
        created: false,
        blocked: account.blocked,
    })
}

/// The account of the session `token`, as the database has it now.
async fn signed_in(db: &impl ConnectionTrait, token: Option<&str>) -> Result<Option<Uuid>, DbErr> {
    let Some(token) = token else {
        return Ok(None);
    };
    let (hash, now) = (rwfw_core::auth::session_token_hash(token), Sql::now());
    sql!(
        "SELECT user_id FROM auth_sessions WHERE token = {hash} AND expires_at > {now} \
         AND {PASSED_SECOND_FACTOR:raw}"
    )
    .optional(db)
    .await?
    .map(|row| row.try_get("", "user_id"))
    .transpose()
}

/// The session of a resolved identity, with the account locked: `None` when the identity went away
/// after [`resolve`] (a link proved the mailbox and took it out), which signed every session out.
pub(crate) async fn enter(
    state: &AppState,
    identity: &ExternalIdentity,
    id_token: &str,
    user_id: Uuid,
) -> anyhow::Result<Option<String>> {
    let txn = state.db.begin().await?;
    accounts::lock(&txn, user_id).await?;
    let linked = IdentityEntity::find()
        .filter(IdentityColumn::Provider.eq(identity.provider.as_str()))
        .filter(IdentityColumn::Subject.eq(identity.subject.as_str()))
        .filter(IdentityColumn::UserId.eq(user_id))
        .one(&txn)
        .await?;
    if linked.is_none() {
        return Ok(None);
    }
    let method = Method::Sso {
        provider: &identity.provider,
        id_token,
    };
    let token = entry::enter(state, &txn, user_id, method).await?;
    txn.commit().await?;
    Ok(Some(token))
}

/// The account proved its mailbox by the provider: the mark, the identities that did not confirm
/// the email go (another one of this provider too), the sessions go and the event leaves.
async fn mark(
    state: &AppState,
    db: &(impl JobConnection + ConnectionTrait),
    account: &Account,
    provider: &str,
) -> anyhow::Result<()> {
    accounts::proved(db, account.id, Proof::default()).await?;
    accounts::credentials_changed(state, db, account.id).await?;
    tracing::info!(user_id = %account.id, provider, "Email confirmed by the SSO provider");
    Ok(())
}

async fn create_identity(
    db: &impl ConnectionTrait,
    user_id: Uuid,
    identity: &ExternalIdentity,
) -> anyhow::Result<()> {
    let now = rwfw_core::clock::now().fixed_offset();
    IdentityActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        provider: Set(identity.provider.clone()),
        issuer: Set(identity.issuer.clone()),
        subject: Set(identity.subject.clone()),
        email: Set(Some(identity.email.clone())),
        email_verified: Set(identity.email_verified),
        claims: Set(identity.claims.clone()),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(db)
    .await?;
    Ok(())
}

/// `/auth/login?return_to=<path>`.
pub fn login_then(path: &str) -> String {
    rwfw_macros::route!("/auth/login", return_to = path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_cookie_matches_only_its_value() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            "a=1; rwfw_sso_state=abc; b=2".parse().unwrap(),
        );
        assert!(state_matches(&headers, "abc"));
        assert!(!state_matches(&headers, "abd"));
        assert!(!state_matches(&headers, "ab"));
        assert!(!state_matches(&HeaderMap::new(), "abc"));
    }
}
