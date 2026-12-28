//! What a page shows of the tokens: never a value, and the state a person has to act on.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use sea_orm::{ConnectionTrait, DbErr, QueryResult, TransactionTrait};
use serde::Serialize;
use uuid::Uuid;

use super::kind::Target;
use super::live;
use crate::app::AppState;
use crate::auth::EmailConfirmation;
use crate::error::AppError;
use crate::sql::{Sql, get_bool, get_time, sql, time_of};

/// How close to its end a token is said to end soon.
const SOON_DAYS: i64 = 7;

/// How a token is now. The first that fits, in this order from the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum TokenState {
    Live,
    /// Live, with 7 days or less left.
    Expiring,
    /// Live, of the resource, and someone who saw a value that still serves changed the password or
    /// the email since, or their account is gone: rotate it, or [`keep`](super::Keys::keep) it.
    Review,
    /// It does not serve now ([`TokenInfo::why`]). Not revoked: a personal one serves again once
    /// the owner has the role back, or rotates it after a change of password.
    Stopped,
    Expired,
    Revoked,
}

/// Why a token is [`Stopped`](TokenState::Stopped): a personal one, but for `Undeclared`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StopReason {
    /// The owner no longer has the role.
    Role,
    /// The owner changed the password or the email.
    Credentials,
    /// The account is gone or blocked, or has to confirm its email.
    Account,
    /// The code no longer declares the type or the role. Of the resource too.
    Undeclared,
}

/// Someone of a token. Without a name and an email once the account is gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Person {
    pub id: Uuid,
    pub name: Option<String>,
    pub email: Option<String>,
}

/// A token, for a page.
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct TokenInfo {
    pub id: Uuid,
    pub name: String,
    pub tenant: Option<String>,
    /// The type of the resource.
    pub kind: String,
    /// The resource's id as the table keeps it: a `Uuid` without hyphens.
    pub resource_id: String,
    pub role: String,
    pub personal: bool,
    pub owner: Option<Person>,
    pub created_by: Option<Person>,
    /// Who saw the value it has now: whoever created it, or rotated it last.
    pub seen_by: Option<Person>,
    /// The start of the value: `cs_k3f7`. What `Rotate::seen` takes.
    pub hint: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// The last call, to within five minutes.
    pub last_used_at: Option<DateTime<Utc>>,
    /// Until when the value before the last rotation serves too.
    pub overlap_until: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub revoked_by: Option<Person>,
    pub revoked_reason: Option<String>,
    pub state: TokenState,
    pub why: Option<StopReason>,
}

impl TokenInfo {
    /// The resource, for the tokens of a [`Kind`](super::Kind).
    pub fn target(&self) -> Target {
        Target {
            tenant: self.tenant.clone().unwrap_or_default(),
            kind: self.kind.clone(),
            id: self.resource_id.clone(),
        }
    }
}

fn person(row: &QueryResult, prefix: &str, id: &str) -> Result<Option<Person>, DbErr> {
    let Some(id) = row.try_get::<Option<Uuid>>("", id)? else {
        return Ok(None);
    };
    Ok(Some(Person {
        id,
        name: row.try_get("", &format!("{prefix}_name"))?,
        email: row.try_get("", &format!("{prefix}_email"))?,
    }))
}

fn info_of(row: &QueryResult, state: &AppState) -> Result<TokenInfo, DbErr> {
    let now = crate::clock::now();
    let tenant: String = row.try_get("", "tenant_id")?;
    let owner = person(row, "o", "user_id")?;
    let expires_at = time_of(row, "expires_at")?;
    let revoked_at = get_time(row, "revoked_at")?;
    let why = if owner.is_none() {
        None
    } else if !get_bool(row, "owner_found")?
        || (state.email_confirmation() == EmailConfirmation::Required
            && !get_bool(row, "owner_verified")?)
    {
        Some(StopReason::Account)
    } else if get_bool(row, "secret_changed")? {
        Some(StopReason::Credentials)
    } else {
        None
    };
    let kind: String = row.try_get("", "resource_kind")?;
    let role: String = row.try_get("", "role")?;
    let known = state.api_tokens.knows(state, &kind, &role);
    let why = why.or((!known).then_some(StopReason::Undeclared));
    let review =
        owner.is_none() && (get_bool(row, "secret_changed")? || get_bool(row, "previous_changed")?);
    let state = if revoked_at.is_some() {
        TokenState::Revoked
    } else if expires_at <= now {
        TokenState::Expired
    } else if why.is_some() {
        TokenState::Stopped
    } else if review {
        TokenState::Review
    } else if expires_at <= now + Duration::days(SOON_DAYS) {
        TokenState::Expiring
    } else {
        TokenState::Live
    };
    Ok(TokenInfo {
        id: row.try_get("", "id")?,
        name: row.try_get("", "name")?,
        tenant: (!tenant.is_empty()).then_some(tenant),
        kind,
        resource_id: row.try_get("", "resource_id")?,
        role,
        personal: owner.is_some(),
        owner,
        created_by: person(row, "c", "created_by")?,
        seen_by: person(row, "s", "secret_by")?,
        hint: row.try_get("", "hint")?,
        created_at: time_of(row, "created_at")?,
        expires_at,
        last_used_at: get_time(row, "last_used_at")?,
        overlap_until: get_time(row, "previous_expires_at")?.filter(|until| *until > now),
        revoked_at,
        revoked_by: person(row, "r", "revoked_by")?,
        revoked_reason: row.try_get("", "revoked_reason")?,
        why: why.filter(|_| state == TokenState::Stopped),
        state,
    })
}

/// The tokens `which` names, a condition on `t`; at most `limit`, in the order shown. The role of an owner is read once for each person
/// and resource.
pub(crate) async fn list<C>(
    state: &AppState,
    db: &C,
    which: Sql,
    limit: Option<i64>,
) -> Result<Vec<TokenInfo>, AppError>
where
    C: ConnectionTrait + TransactionTrait,
{
    let now = Sql::now();
    let mut query = sql!(
        "SELECT t.id, t.name, t.tenant_id, t.resource_kind, t.resource_id, t.role, t.user_id, \
                t.created_by, t.secret_by, t.revoked_by, t.hint, t.created_at, t.expires_at, \
                t.last_used_at, t.previous_expires_at, t.revoked_at, t.revoked_reason, \
                o.name AS o_name, o.email AS o_email, c.name AS c_name, c.email AS c_email, \
                s.name AS s_name, s.email AS s_email, r.name AS r_name, r.email AS r_email, \
                (o.id IS NOT NULL AND o.blocked_at IS NULL) AS owner_found, \
                o.email_verified_at IS NOT NULL AS owner_verified, \
                (t.secret_by IS NOT NULL AND (s.id IS NULL \
                    OR s.credentials_changed_at IS DISTINCT FROM t.secret_mark)) \
                    AS secret_changed, \
                (t.previous_by IS NOT NULL AND t.previous_expires_at > {now} AND (p.id IS NULL \
                    OR p.credentials_changed_at IS DISTINCT FROM t.previous_mark)) IS TRUE \
                    AS previous_changed \
           FROM rwfw_api_tokens t \
           LEFT JOIN auth_users o ON o.id = t.user_id \
           LEFT JOIN auth_users c ON c.id = t.created_by \
           LEFT JOIN auth_users s ON s.id = t.secret_by \
           LEFT JOIN auth_users p ON p.id = t.previous_by \
           LEFT JOIN auth_users r ON r.id = t.revoked_by \
          WHERE {which} \
          ORDER BY CASE WHEN t.revoked_at IS NULL THEN 0 ELSE 1 END, \
                   CASE WHEN t.expires_at > {now} THEN 0 ELSE 1 END, t.created_at DESC, t.id"
    );
    if let Some(most) = limit {
        query.push(sql!(" LIMIT {most}"));
    }
    let mut tokens = query
        .all(db)
        .await?
        .iter()
        .map(|row| info_of(row, state))
        .collect::<Result<Vec<_>, _>>()?;

    let mut asked: HashMap<(Uuid, Target, String), bool> = HashMap::new();
    for token in &mut tokens {
        let Some(owner) = &token.owner else { continue };
        if matches!(
            token.state,
            TokenState::Revoked | TokenState::Expired | TokenState::Stopped
        ) {
            continue;
        }
        let question = (owner.id, token.target(), token.role.clone());
        let holds = match asked.get(&question) {
            Some(holds) => *holds,
            None => {
                let (owner, target, role) = &question;
                let holds = live::owner_holds(state, db, target, role, *owner).await?;
                asked.insert(question, holds);
                holds
            }
        };
        if !holds {
            token.state = TokenState::Stopped;
            token.why = Some(StopReason::Role);
        }
    }
    Ok(tokens)
}
