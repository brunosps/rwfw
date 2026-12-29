//! The sign-in of each organization of the app (R36): its OpenID Connect provider (Google
//! Workspace, Microsoft Entra, Okta, Keycloak), kept in the database, in place of the ones of the
//! config, which are the whole app's.
//!
//! - *Connection*: the provider of one organization. *Organization* is whatever the app calls so:
//!   RWFW keeps its id, as text.
//! - **The provider speaks only for the domains confirmed for it** (`rules`). Whoever runs the app
//!   confirms one, with [`confirm_domain`] or `rwfw auth org-sso confirm-domain`.
//!
//! ```ignore
//! // auth.org_sso: true
//! RwfwApp::new(config).provide(org_sso::OnSignIn::new(arrived))
//!
//! /// `false` refuses the sign-in, and nothing of it is kept.
//! async fn arrived(person: OrgSignIn<'_>) -> Result<bool, AppError> {
//!     members::ensure(person.tx, person.org, person.user_id).await?;
//!     Ok(true)
//! }
//! ```
//!
//! The guide is `docs/SSO.md`, "The sign-in of each organization".

pub(crate) mod rules;
pub(crate) mod sign_in;

use std::fmt::Display;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rwfw_core::app::AppState;
use rwfw_core::config::AppConfig;
use rwfw_core::error::AppError;
use rwfw_core::seal::Sealer;
use rwfw_core::sql::{Sql, get_time, sql};
use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseTransaction, DbErr, QueryResult, TransactionTrait,
};
use uuid::Uuid;

use crate::accounts::{self, Account, Identity};
use crate::config::AuthConfig;
use crate::strategies::oidc;

/// What the secrets of the connections are encrypted for (`rwfw_core::seal`).
const PURPOSE: &str = "auth.org_sso";

/// The provider an organization gives, for [`connect`].
#[derive(Clone)]
pub struct Connection {
    name: String,
    issuer: String,
    client_id: String,
    client_secret: String,
}

impl Connection {
    /// `name` is what the app's mails and messages call it ("Acme"); `issuer` is the provider's
    /// address, where `/.well-known/openid-configuration` answers; `client_id` and `client_secret`
    /// are what the provider gave for this app.
    pub fn new(
        name: impl Into<String>,
        issuer: impl Into<String>,
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            issuer: issuer.into(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
        }
    }

    /// The parts in the form the database keeps, or which one does not serve.
    fn checked(self, local: bool) -> Result<Self, OrgSsoError> {
        let plain = |text: &str, most: usize| {
            let text = text.trim().to_string();
            let fits = (1..=most).contains(&text.chars().count());
            (fits && !text.chars().any(|c| c.is_control() || turns_the_text(c))).then_some(text)
        };
        let issuer = rules::canonical_issuer(&self.issuer).ok_or(OrgSsoError::Issuer)?;
        // On a server, `https` only: the network's guard refuses the rest too.
        if !local && !issuer.starts_with("https://") {
            return Err(OrgSsoError::Issuer);
        }
        if rules::is_shared(&issuer) {
            return Err(OrgSsoError::SharedIssuer);
        }
        Ok(Self {
            name: plain(&self.name, 100).ok_or(OrgSsoError::Name)?,
            issuer,
            client_id: plain(&self.client_id, 255).ok_or(OrgSsoError::ClientId)?,
            client_secret: plain(&self.client_secret, 2000).ok_or(OrgSsoError::ClientSecret)?,
        })
    }
}

/// The marks that change the direction of a text: with one, a name shows another in a list.
fn turns_the_text(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("name", &self.name)
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

/// An organization's connection, without its secret.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct OrgConnection {
    pub id: Uuid,
    /// The organization, as [`connect`] got it.
    pub org: String,
    pub name: String,
    pub issuer: String,
    pub client_id: String,
    /// The address the organization registers at its provider ("redirect URI").
    pub callback_url: String,
    /// The domains the provider speaks for, in alphabetical order. Without one, nobody comes in.
    pub domains: Vec<OrgDomain>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A domain someone confirmed is the organization's.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OrgDomain {
    pub domain: String,
    pub confirmed_by: String,
    pub confirmed_at: DateTime<Utc>,
}

/// Why a function of this module refused.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OrgSsoError {
    #[error("auth.org_sso is off in the app's config")]
    Off,
    /// The provider did not answer as one, or its address is not of the public network. The log
    /// has the reason: a screen that told it would let the network be probed.
    #[error("this provider could not be read")]
    Provider,
    #[error("the name has 1 to 100 characters")]
    Name,
    #[error("the issuer is the provider's https:// address, without a user, a query or a fragment")]
    Issuer,
    #[error("the client id has 1 to 255 characters")]
    ClientId,
    #[error("the client secret has 1 to 2000 characters")]
    ClientSecret,
    #[error("anybody opens an account at this provider: no company runs it")]
    SharedIssuer,
    /// Too many tries of the organization: the limit `auth.org_sso.connect`.
    #[error("too many tries: wait some minutes")]
    TooMany,
    /// A confirmed domain is of the domain and the issuer together: to change the issuer,
    /// [`disconnect`] and connect again, and the domains are confirmed again.
    #[error("the organization's connection has another issuer: disconnect it first")]
    OtherIssuer,
    #[error("the organization has no connection")]
    NotConnected,
    #[error("not a domain, such as `acme.com`")]
    Domain,
    #[error("anybody opens a mailbox at this domain: no organization owns it")]
    PublicDomain,
    #[error("the domain is of another organization's connection")]
    DomainTaken,
    #[error("say who does it")]
    NoOperator,
    #[error("{0:#}")]
    Internal(anyhow::Error),
}

impl From<DbErr> for OrgSsoError {
    fn from(error: DbErr) -> Self {
        OrgSsoError::Internal(error.into())
    }
}

impl From<anyhow::Error> for OrgSsoError {
    fn from(error: anyhow::Error) -> Self {
        OrgSsoError::Internal(error)
    }
}

/// Who came back from an organization's provider, for [`OnSignIn`].
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct OrgSignIn<'a> {
    /// The transaction of the sign-in: what the function writes in it goes when the sign-in does
    /// not end. Use no other connection here: on SQLite there is only this one.
    pub tx: &'a DatabaseTransaction,
    /// The organization, as [`connect`] got it.
    pub org: &'a str,
    pub user_id: Uuid,
    /// The email and the name the provider gave.
    pub email: &'a str,
    pub name: &'a str,
    /// Every field of the provider's `id_token`: its groups, when it sends them.
    pub claims: &'a serde_json::Value,
    /// The account was made by this sign-in.
    pub created: bool,
}

type Answer<'a> = Pin<Box<dyn Future<Output = Result<bool, AppError>> + Send + 'a>>;
type Rule = Arc<dyn for<'a> Fn(OrgSignIn<'a>) -> Answer<'a> + Send + Sync>;

/// What the app does with whoever comes from an organization's provider: an `async fn` of an
/// [`OrgSignIn`], given to the app with `RwfwApp::provide`. It runs at every sign-in, in its
/// transaction: here the app puts the person in the organization. `false`, or an error, refuses the
/// sign-in, and nothing of it is kept, the new account included.
#[derive(Clone)]
pub struct OnSignIn(Rule);

impl OnSignIn {
    pub fn new<F>(rule: F) -> Self
    where
        F: for<'a> SignInRule<'a> + 'static,
    {
        let rule = Arc::new(rule);
        Self(Arc::new(move |person| {
            let rule = rule.clone();
            Box::pin(async move { rule.ask(person).await })
        }))
    }

    pub(crate) async fn ask(&self, person: OrgSignIn<'_>) -> Result<bool, AppError> {
        (self.0)(person).await
    }
}

impl std::fmt::Debug for OnSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OnSignIn")
    }
}

/// An `async fn(OrgSignIn<'_>) -> Result<bool, AppError>`: every one is a rule.
pub trait SignInRule<'a>: Send + Sync {
    fn ask(&self, person: OrgSignIn<'a>) -> impl Future<Output = Result<bool, AppError>> + Send;
}

impl<'a, F, Fut> SignInRule<'a> for F
where
    F: Fn(OrgSignIn<'a>) -> Fut + Send + Sync,
    Fut: Future<Output = Result<bool, AppError>> + Send + 'a,
{
    fn ask(&self, person: OrgSignIn<'a>) -> impl Future<Output = Result<bool, AppError>> + Send {
        self(person)
    }
}

/// The boot's checks that need the state: the app says what it does with who arrives, and the
/// tables are there. The ones of the config are in `AuthConfig::check`.
pub(crate) async fn check(state: &AppState) -> anyhow::Result<()> {
    let config = AuthConfig::from_state(state);
    if !config.org_sso_on() {
        return Ok(());
    }
    if state.get::<OnSignIn>().is_err() {
        anyhow::bail!(
            "auth.org_sso is on, and the app does not say what it does with who arrives: \
             RwfwApp::provide(mod_auth::org_sso::OnSignIn::new(..)) (docs/SSO.md)"
        );
    }
    sealer(&state.config)?;
    sql!("SELECT COUNT(*) AS n FROM auth_org_domains d JOIN auth_org_connections c ON c.id = d.connection_id WHERE d.domain = ''")
        .one(&state.db)
        .await
        .map_err(|error| {
            anyhow::anyhow!("auth.org_sso needs its tables: run the app's migrate command ({error})")
        })?;
    Ok(())
}

fn sealer(config: &AppConfig) -> anyhow::Result<Sealer> {
    Sealer::new(config, PURPOSE).map_err(|error| {
        anyhow::anyhow!(
            "auth.org_sso encrypts the secrets of the organizations' providers: {error}"
        )
    })
}

/// Connect `org` to its provider, or change the name, the client id and the secret of the
/// connection it has. The provider is read before anything is written. Nobody comes in by a new
/// connection until a domain is confirmed ([`confirm_domain`]).
///
/// It asks the provider over the network, so it has no transaction of the caller's. Who may call
/// it is the app's rule: whoever administers the organization.
pub async fn connect(
    state: &AppState,
    org: impl Display,
    connection: Connection,
) -> Result<OrgConnection, OrgSsoError> {
    let config = on(state)?;
    let org = org.to_string();
    if org.trim().is_empty() || org.len() > 255 {
        return Err(OrgSsoError::Internal(anyhow::anyhow!(
            "the id of an organization has 1 to 255 bytes"
        )));
    }
    let given = connection.checked(state.config.is_local_declared())?;
    let sealer = sealer(&state.config)?;
    let limit = state.limits.rate(crate::limits::ORG_SSO_CONNECT);
    if limit.hit(&org).await.is_err() {
        return Err(OrgSsoError::TooMany);
    }
    if let Err(error) = oidc::read_org_provider(state, &org, &given.issuer).await {
        tracing::warn!(
            org = %org,
            issuer = %given.issuer,
            error = %brief(&error),
            "The provider of an organization could not be read"
        );
        return Err(OrgSsoError::Provider);
    }

    let txn = state.db.begin().await?;
    let row = match Row::lock(&txn, &org).await? {
        Some(row) => row,
        None => {
            let id = Uuid::new_v4();
            let (name, issuer, client_id) = (&given.name, &given.issuer, &given.client_id);
            let secret = sealer.seal(id.as_bytes(), given.client_secret.as_bytes());
            let now = Sql::now();
            // Two at once: the second finds the first's.
            sql!(
                "INSERT INTO auth_org_connections \
                 (id, org, name, issuer, client_id, client_secret, created_at, updated_at) \
                 VALUES ({id}, {org}, {name}, {issuer}, {client_id}, {secret}, {now}, {now}) \
                 ON CONFLICT (org) DO NOTHING"
            )
            .execute(&txn)
            .await?;
            Row::lock(&txn, &org)
                .await?
                .ok_or_else(|| anyhow::anyhow!("the connection went away"))?
        }
    };
    if row.issuer != given.issuer {
        return Err(OrgSsoError::OtherIssuer);
    }
    let id = row.id;
    let (name, client_id) = (&given.name, &given.client_id);
    let secret = sealer.seal(id.as_bytes(), given.client_secret.as_bytes());
    let now = Sql::now();
    sql!(
        "UPDATE auth_org_connections SET name = {name}, client_id = {client_id}, \
         client_secret = {secret}, updated_at = {now} WHERE id = {id}"
    )
    .execute(&txn)
    .await?;
    let row = Row::lock(&txn, &org)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the connection went away"))?;
    let kept = row.with_domains(&txn, &config).await?;
    txn.commit().await?;
    tracing::info!(org = %org, connection = %id, issuer = %kept.issuer, "An organization connected its provider");
    Ok(kept)
}

/// Say that `domain` is the organization's, so its provider speaks for the emails there. Call it
/// only after someone made sure: whoever runs the provider at `issuer` will open every account of
/// the app with an email at `domain`.
///
/// `issuer` is the one whoever confirms looked at: when the connection has another by now, it
/// refuses. `by` is who confirms, kept with the domain. A domain that is confirmed already stays
/// as it is.
pub async fn confirm_domain(
    conn: &impl ConnectionTrait,
    org: impl Display,
    domain: &str,
    issuer: &str,
    by: &str,
) -> Result<(), OrgSsoError> {
    let org = org.to_string();
    let domain = rules::canonical_domain(domain).ok_or(OrgSsoError::Domain)?;
    if rules::is_public(&domain) {
        return Err(OrgSsoError::PublicDomain);
    }
    let by = by.trim();
    if by.is_empty() {
        return Err(OrgSsoError::NoOperator);
    }
    let row = Row::lock(conn, &org)
        .await?
        .ok_or(OrgSsoError::NotConnected)?;
    if rules::canonical_issuer(issuer).as_ref() != Some(&row.issuer) {
        return Err(OrgSsoError::OtherIssuer);
    }
    let (id, now) = (row.id, Sql::now());
    let added = sql!(
        "INSERT INTO auth_org_domains (domain, connection_id, confirmed_by, confirmed_at) \
         VALUES ({domain}, {id}, {by}, {now}) ON CONFLICT (domain) DO NOTHING"
    )
    .execute(conn)
    .await?;
    if added == 0 {
        let ours = sql!(
            "SELECT 1 AS found FROM auth_org_domains WHERE domain = {domain} AND connection_id = {id}"
        )
        .optional(conn)
        .await?;
        return match ours {
            Some(_) => Ok(()),
            None => Err(OrgSsoError::DomainTaken),
        };
    }
    tracing::info!(org = %org, connection = %id, domain = %domain, issuer = %row.issuer, by = %by, "A domain was confirmed for an organization");
    Ok(())
}

/// Take a domain out of the organization's connection, in the caller's transaction: nobody with an
/// email there comes in by it any more, and the sessions that came by it end. The accounts stay.
/// `false` when the domain was not the connection's.
pub async fn remove_domain(
    state: &AppState,
    conn: &impl ConnectionTrait,
    org: impl Display,
    domain: &str,
) -> Result<bool, OrgSsoError> {
    let Some(gone) = drop_domain(conn, &org.to_string(), domain).await? else {
        return Ok(false);
    };
    signed_out(state, conn, &gone).await?;
    Ok(true)
}

/// Disconnect the organization's provider, in the caller's transaction: its domains, its secret,
/// the ways in it gave and the sessions that came by it end. The accounts stay, and one without a
/// password can ask for one. `false` when there was no connection.
pub async fn disconnect(
    state: &AppState,
    conn: &impl ConnectionTrait,
    org: impl Display,
) -> Result<bool, OrgSsoError> {
    let org = org.to_string();
    let Some(row) = Row::lock(conn, &org).await? else {
        return Ok(false);
    };
    let people: Vec<Uuid> = arrived_by(conn, row.id)
        .await?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let (id, provider) = (row.id, row.id.to_string());
    for statement in [
        sql!("DELETE FROM auth_oauth_identities WHERE provider = {provider}"),
        sql!("DELETE FROM auth_sessions WHERE oidc_provider = {provider}"),
        sql!("DELETE FROM auth_oauth_login_states WHERE provider = {provider}"),
        sql!("DELETE FROM auth_org_domains WHERE connection_id = {id}"),
        sql!("DELETE FROM auth_org_connections WHERE id = {id}"),
    ] {
        statement.execute(conn).await?;
    }
    signed_out(state, conn, &people).await?;
    tracing::info!(org = %org, connection = %id, issuer = %row.issuer, "An organization disconnected its provider");
    Ok(true)
}

/// The organization's connection, without the secret, or `None`.
pub async fn find(
    state: &AppState,
    org: impl Display,
) -> Result<Option<OrgConnection>, OrgSsoError> {
    let config = on(state)?;
    match Row::read(&state.db, &org.to_string()).await? {
        Some(row) => Ok(Some(row.with_domains(&state.db, &config).await?)),
        None => Ok(None),
    }
}

/// Every connection, for `rwfw auth org-sso list`.
pub(crate) async fn all(
    db: &impl ConnectionTrait,
    config: &AuthConfig,
) -> Result<Vec<OrgConnection>, DbErr> {
    let rows = sql!("SELECT {COLUMNS:raw} FROM auth_org_connections ORDER BY org")
        .all(db)
        .await?;
    let mut all = Vec::with_capacity(rows.len());
    for row in &rows {
        all.push(Row::of(row)?.with_domains(db, config).await?);
    }
    Ok(all)
}

/// [`remove_domain`] without the bus, which a command does not have. The accounts it signed out;
/// `None` when the domain was not the connection's.
pub(crate) async fn drop_domain(
    conn: &impl ConnectionTrait,
    org: &str,
    domain: &str,
) -> Result<Option<Vec<Uuid>>, OrgSsoError> {
    let domain = rules::canonical_domain(domain).ok_or(OrgSsoError::Domain)?;
    let row = Row::lock(conn, org)
        .await?
        .ok_or(OrgSsoError::NotConnected)?;
    let (id, provider) = (row.id, row.id.to_string());
    let taken =
        sql!("DELETE FROM auth_org_domains WHERE domain = {domain} AND connection_id = {id}")
            .execute(conn)
            .await?;
    if taken == 0 {
        return Ok(None);
    }
    let people: Vec<Uuid> = arrived_by(conn, id)
        .await?
        .into_iter()
        .filter(|(_, email)| rules::domain_of(email).as_ref() == Some(&domain))
        .map(|(id, _)| id)
        .collect();
    for some in people.chunks(500) {
        sql!(
            "DELETE FROM auth_oauth_identities WHERE provider = {provider} AND user_id IN ({some:list})"
        )
        .execute(conn)
        .await?;
        sql!(
            "DELETE FROM auth_sessions WHERE oidc_provider = {provider} AND user_id IN ({some:list})"
        )
        .execute(conn)
        .await?;
    }
    tracing::info!(org = %org, connection = %id, domain = %domain, "A domain was taken out of an organization's connection");
    Ok(Some(people))
}

/// The accounts, with their emails, that have an identity or a session of the connection, locked in
/// the order of their ids.
async fn arrived_by(
    conn: &impl ConnectionTrait,
    connection: Uuid,
) -> Result<Vec<(Uuid, String)>, DbErr> {
    let provider = connection.to_string();
    let lock = locks(conn, "FOR UPDATE");
    sql!(
        "SELECT id, email FROM auth_users \
         WHERE id IN (SELECT user_id FROM auth_oauth_identities WHERE provider = {provider}) \
         OR id IN (SELECT user_id FROM auth_sessions WHERE oidc_provider = {provider}) \
         ORDER BY id{lock}"
    )
    .all(conn)
    .await?
    .iter()
    .map(|row| Ok((row.try_get("", "id")?, row.try_get("", "email")?)))
    .collect()
}

/// The open pages of these accounts check their session again.
async fn signed_out(
    state: &AppState,
    conn: &impl ConnectionTrait,
    people: &[Uuid],
) -> Result<(), OrgSsoError> {
    for user_id in people {
        let message = rwfw_core::bus::Message::new(rwfw_core::streams::SIGNED_OUT, user_id);
        state
            .bus
            .publish_in(conn, message)
            .await
            .map_err(|error| OrgSsoError::Internal(error.into()))?;
    }
    Ok(())
}

/// How many accounts have an email at `domain`, and how many of them have the role `admin`.
pub(crate) async fn accounts_at(
    db: &impl ConnectionTrait,
    domain: &str,
) -> Result<(i64, i64), OrgSsoError> {
    let domain = rules::canonical_domain(domain).ok_or(OrgSsoError::Domain)?;
    // A canonical domain has neither `%` nor `_`.
    let ends = format!("%@{domain}");
    let row = sql!(
        "SELECT COUNT(*) AS everybody, COUNT(a.user_id) AS admins FROM auth_users u \
         LEFT JOIN (SELECT DISTINCT ur.user_id FROM auth_user_roles ur \
         JOIN auth_roles r ON r.id = ur.role_id WHERE r.name = 'admin') a ON a.user_id = u.id \
         WHERE lower(u.email) LIKE {ends}"
    )
    .one(db)
    .await?;
    Ok((row.try_get("", "everybody")?, row.try_get("", "admins")?))
}

/// A text somebody else wrote, for the log: what went wrong at a provider, or what an address
/// carries. Without line breaks, and only the start.
pub(crate) fn brief(text: &impl Display) -> String {
    let text = format!("{text:#}");
    text.chars()
        .take(300)
        .map(|c| {
            if c.is_control() || turns_the_text(c) {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// The identities of `account` that open it. The one of an organization does while the email of
/// the account is at a domain of the connection: outside, the sign-in takes the identity out
/// (`sso::resolve_in`), and until then it holds nobody to a way in that does not work.
pub(crate) async fn ways_in(
    db: &impl ConnectionTrait,
    config: &AuthConfig,
    account: &Account,
) -> Result<Vec<Identity>, DbErr> {
    let mut ways = Vec::new();
    for identity in accounts::identities(db, account.id).await? {
        let opens = match connection_id(&identity.provider) {
            None => true,
            Some(_) if !config.org_sso_on() => false,
            Some(id) => match rules::domain_of(&account.email) {
                Some(domain) => sql!(
                    "SELECT 1 AS found FROM auth_org_domains \
                     WHERE domain = {domain} AND connection_id = {id}"
                )
                .optional(db)
                .await?
                .is_some(),
                None => false,
            },
        };
        if opens {
            ways.push(identity);
        }
    }
    Ok(ways)
}

/// The id of a connection, where the name of a provider goes: in an identity, a session and the
/// `state`. A provider of the config has no name like it.
pub(crate) fn connection_id(provider: &str) -> Option<Uuid> {
    Uuid::parse_str(provider)
        .ok()
        .filter(|id| id.to_string() == provider)
}

/// The names of `providers` as the mails and the messages say them: the config's, and the
/// connection's name of an organization's. One the app does not use now is left out.
pub(crate) async fn provider_names(
    db: &impl ConnectionTrait,
    config: &AuthConfig,
    providers: &[String],
) -> Result<Vec<String>, DbErr> {
    let mut names = Vec::with_capacity(providers.len());
    for provider in providers {
        match connection_id(provider) {
            None => names.extend(config.provider_names(std::slice::from_ref(provider))),
            Some(_) if !config.org_sso_on() => {}
            Some(id) => {
                let row = sql!("SELECT name FROM auth_org_connections WHERE id = {id}")
                    .optional(db)
                    .await?;
                if let Some(row) = row {
                    names.push(row.try_get("", "name")?);
                }
            }
        }
    }
    Ok(names)
}

fn on(state: &AppState) -> Result<Arc<AuthConfig>, OrgSsoError> {
    let config = AuthConfig::from_state(state);
    if config.org_sso_on() {
        Ok(config)
    } else {
        Err(OrgSsoError::Off)
    }
}

const COLUMNS: &str = "id, org, name, issuer, client_id, client_secret, created_at, updated_at";

/// The end of a `SELECT` that locks: Postgres only, since SQLite's one connection already runs the
/// transactions one at a time.
fn locks(db: &impl ConnectionTrait, how: &'static str) -> Sql {
    match (db.get_database_backend(), how) {
        (DatabaseBackend::Postgres, "FOR SHARE") => sql!(" FOR SHARE"),
        (DatabaseBackend::Postgres, _) => sql!(" FOR UPDATE"),
        _ => sql!(""),
    }
}

/// A row of `auth_org_connections`. Whoever changes one locks it before any account.
#[derive(Clone)]
pub(crate) struct Row {
    pub id: Uuid,
    pub org: String,
    pub name: String,
    pub issuer: String,
    pub client_id: String,
    sealed: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl Row {
    fn of(row: &QueryResult) -> Result<Self, DbErr> {
        let time = |column: &str| {
            get_time(row, column)?.ok_or_else(|| DbErr::Custom(format!("`{column}` is NULL")))
        };
        Ok(Self {
            id: row.try_get("", "id")?,
            org: row.try_get("", "org")?,
            name: row.try_get("", "name")?,
            issuer: row.try_get("", "issuer")?,
            client_id: row.try_get("", "client_id")?,
            sealed: row.try_get("", "client_secret")?,
            created_at: time("created_at")?,
            updated_at: time("updated_at")?,
        })
    }

    async fn read(db: &impl ConnectionTrait, org: &str) -> Result<Option<Self>, DbErr> {
        let row = sql!("SELECT {COLUMNS:raw} FROM auth_org_connections WHERE org = {org}")
            .optional(db)
            .await?;
        row.as_ref().map(Self::of).transpose()
    }

    /// The organization's, for a change.
    async fn lock(db: &impl ConnectionTrait, org: &str) -> Result<Option<Self>, DbErr> {
        let lock = locks(db, "FOR UPDATE");
        let row = sql!("SELECT {COLUMNS:raw} FROM auth_org_connections WHERE org = {org}{lock}")
            .optional(db)
            .await?;
        row.as_ref().map(Self::of).transpose()
    }

    pub(crate) async fn by_id(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Self>, DbErr> {
        let row = sql!("SELECT {COLUMNS:raw} FROM auth_org_connections WHERE id = {id}")
            .optional(db)
            .await?;
        row.as_ref().map(Self::of).transpose()
    }

    /// For a sign-in: the others of the organization go on, and a change waits.
    pub(crate) async fn share(db: &impl ConnectionTrait, id: Uuid) -> Result<Option<Self>, DbErr> {
        let lock = locks(db, "FOR SHARE");
        let row = sql!("SELECT {COLUMNS:raw} FROM auth_org_connections WHERE id = {id}{lock}")
            .optional(db)
            .await?;
        row.as_ref().map(Self::of).transpose()
    }

    /// The connection `domain` (canonical) is confirmed for.
    pub(crate) async fn of_domain(
        db: &impl ConnectionTrait,
        domain: &str,
    ) -> Result<Option<Self>, DbErr> {
        let row = sql!(
            "SELECT {COLUMNS:raw} FROM auth_org_connections \
             WHERE id = (SELECT connection_id FROM auth_org_domains WHERE domain = {domain})"
        )
        .optional(db)
        .await?;
        row.as_ref().map(Self::of).transpose()
    }

    /// The names of the domains confirmed for it.
    pub(crate) async fn domains(&self, db: &impl ConnectionTrait) -> Result<Vec<String>, DbErr> {
        let id = self.id;
        sql!("SELECT domain FROM auth_org_domains WHERE connection_id = {id} ORDER BY domain")
            .all(db)
            .await?
            .iter()
            .map(|row| row.try_get("", "domain"))
            .collect()
    }

    /// The provider as a sign-in uses it, with its secret open.
    pub(crate) fn client(&self, config: &AppConfig) -> anyhow::Result<oidc::OrgClient> {
        let secret = sealer(config)?
            .open(self.id.as_bytes(), &self.sealed)
            .map_err(|error| {
                anyhow::anyhow!(
                    "the client secret of the organization `{}` does not open ({error}): type it \
                     again where the app connects the provider",
                    self.org
                )
            })?;
        Ok(oidc::OrgClient {
            connection: self.id.to_string(),
            issuer: self.issuer.clone(),
            client_id: self.client_id.clone(),
            client_secret: String::from_utf8(secret)?,
        })
    }

    async fn with_domains(
        self,
        db: &impl ConnectionTrait,
        config: &AuthConfig,
    ) -> Result<OrgConnection, DbErr> {
        let id = self.id;
        let domains = sql!(
            "SELECT domain, confirmed_by, confirmed_at FROM auth_org_domains \
             WHERE connection_id = {id} ORDER BY domain"
        )
        .all(db)
        .await?
        .iter()
        .map(|row| {
            Ok(OrgDomain {
                domain: row.try_get("", "domain")?,
                confirmed_by: row.try_get("", "confirmed_by")?,
                confirmed_at: get_time(row, "confirmed_at")?
                    .ok_or_else(|| DbErr::Custom("`confirmed_at` is NULL".to_string()))?,
            })
        })
        .collect::<Result<_, DbErr>>()?;
        Ok(OrgConnection {
            id,
            callback_url: config.callback_url(&id.to_string()),
            org: self.org,
            name: self.name,
            issuer: self.issuer,
            client_id: self.client_id,
            domains,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acme(issuer: &str) -> Connection {
        Connection::new(" Acme ", issuer, " app ", " s3cret ")
    }

    #[test]
    fn a_connection_is_checked_before_the_network() {
        let kept = acme("https://Login.acme.com/a").checked(false).unwrap();
        assert_eq!(
            (kept.name.as_str(), kept.issuer.as_str()),
            ("Acme", "https://login.acme.com/a")
        );
        assert_eq!(
            (kept.client_id.as_str(), kept.client_secret.as_str()),
            ("app", "s3cret")
        );
        let refused = |connection: Connection, local| connection.checked(local).unwrap_err();
        assert!(matches!(
            refused(acme("http://localhost:8081"), false),
            OrgSsoError::Issuer
        ));
        assert!(acme("http://localhost:8081").checked(true).is_ok());
        assert!(matches!(
            refused(acme("https://login.live.com"), false),
            OrgSsoError::SharedIssuer
        ));
        let with = |name: &str, id: &str, secret: &str| {
            Connection::new(name, "https://login.acme.com", id, secret)
        };
        assert!(matches!(
            refused(with(" ", "a", "s"), false),
            OrgSsoError::Name
        ));
        for name in ["Acme\nInc", "Acme \u{202e}cnI"] {
            assert!(matches!(
                refused(with(name, "a", "s"), false),
                OrgSsoError::Name
            ));
        }
        assert!(matches!(
            refused(with("Acme", "", "s"), false),
            OrgSsoError::ClientId
        ));
        assert!(matches!(
            refused(with("Acme", "a", ""), false),
            OrgSsoError::ClientSecret
        ));
    }

    #[test]
    fn the_secret_is_in_no_text() {
        let text = format!("{:?}", acme("https://login.acme.com"));
        assert!(
            text.contains("login.acme.com") && !text.contains("s3cret"),
            "{text}"
        );
    }

    #[test]
    fn a_connection_id_is_a_uuid_as_the_database_writes_it() {
        let id = Uuid::new_v4();
        assert_eq!(connection_id(&id.to_string()), Some(id));
        for other in [
            "keycloak".to_string(),
            id.simple().to_string(),
            id.to_string().to_uppercase(),
            format!("{{{id}}}"),
        ] {
            // An id of digits alone reads the same in upper case.
            if other != id.to_string() {
                assert_eq!(connection_id(&other), None, "{other}");
            }
        }
    }
}
