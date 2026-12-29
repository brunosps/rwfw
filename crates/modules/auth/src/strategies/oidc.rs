use crate::config::OidcProviderConfig;
use crate::org_sso::{brief, rules::Answer};
use crate::repositories::oauth_repo::ExternalIdentity;
use anyhow::Context;
use openidconnect::core::{
    CoreAuthenticationFlow, CoreClient, CoreJsonWebKeySet, CoreProviderMetadata,
};
use openidconnect::reqwest;
use openidconnect::{
    AccessTokenHash, AsyncHttpClient, AuthorizationCode, ClaimsVerificationError, ClientId,
    ClientSecret, CsrfToken, HttpRequest, HttpResponse, IssuerUrl, LoginHint, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};
use rwfw_core::app::AppState;
use rwfw_core::cache::Cache;
use rwfw_core::config::AppConfig;
use std::pin::Pin;
use std::time::Duration;

#[path = "guarded.rs"]
mod guarded;

use guarded::Guarded;

/// How long the IdP's discovery and keys are kept.
const METADATA_TTL: Duration = Duration::from_secs(3600);
/// How long past that they still serve while the IdP does not answer.
const METADATA_STALE: Duration = Duration::from_secs(24 * 3600);
/// A provider's keys are fetched again, after an `id_token` they do not verify, at most this
/// often.
const REFETCH_EVERY: Duration = Duration::from_secs(60);

pub struct OidcAuthorization {
    pub authorization_url: String,
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
}

/// The provider of an organization, with its secret open (R36).
pub(crate) struct OrgClient {
    /// The id of the connection.
    pub connection: String,
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
}

impl OrgClient {
    /// Who waits in the queue of its lookups. The id of an organization is a text of the app, and
    /// may be the one of somebody else's connection: each has its prefix.
    fn customer(&self) -> String {
        format!("connection:{}", self.connection)
    }
}

/// A provider as a sign-in uses it, whoever it comes from.
struct Endpoint {
    issuer: String,
    client_id: String,
    client_secret: String,
    scopes: Vec<String>,
    /// Where its documents are kept. An organization's never read the ones of the config, which
    /// may be of the inner network.
    kept: String,
    http: Http,
}

impl Endpoint {
    fn of_the_config(provider: &OidcProviderConfig) -> anyhow::Result<Self> {
        let (client_id, client_secret) = client_credentials(provider)?;
        Ok(Self {
            issuer: provider.issuer_url.clone(),
            client_id,
            client_secret,
            scopes: effective_scopes(provider),
            kept: format!("auth.oidc:{}", provider.issuer_url),
            http: Http::Open(http_client()?),
        })
    }

    fn of_an_org(client: &OrgClient, config: &AppConfig) -> anyhow::Result<Self> {
        Ok(Self {
            issuer: client.issuer.clone(),
            client_id: client.client_id.clone(),
            client_secret: client.client_secret.clone(),
            scopes: ["openid", "profile", "email"].map(String::from).to_vec(),
            kept: org_key(&client.issuer),
            http: Http::Guarded(Guarded::new(config, &client.customer())?),
        })
    }
}

fn org_key(issuer: &str) -> String {
    format!("auth.org_sso:{issuer}")
}

/// How a provider is reached: the config's as it is, written by whoever runs the app; an
/// organization's behind the guard of the network.
#[derive(Clone)]
enum Http {
    Open(reqwest::Client),
    Guarded(Guarded),
}

/// A call to a provider that failed.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct CallError(String);

type Call = Pin<Box<dyn Future<Output = Result<HttpResponse, CallError>> + Send>>;

impl Http {
    /// The client `openidconnect` takes: a function of a request.
    fn calls(&self) -> impl Fn(HttpRequest) -> Call + Send + Sync + 'static {
        let http = self.clone();
        move |request| {
            let http = http.clone();
            Box::pin(async move {
                match http {
                    Http::Open(client) => AsyncHttpClient::call(&client, request)
                        .await
                        .map_err(|error| CallError(format!("{:#}", anyhow::Error::new(error)))),
                    Http::Guarded(guarded) => guarded
                        .call(request)
                        .await
                        .map_err(|error| CallError(format!("{error:#}"))),
                }
            })
        }
    }
}

/// Read the provider of an organization before its connection is written, past what is kept: its
/// documents answer, and every address in them is one the app may call.
pub(crate) async fn read_org_provider(
    state: &AppState,
    org: &str,
    issuer: &str,
) -> anyhow::Result<()> {
    let guarded = Guarded::new(&state.config, &format!("org:{org}"))?;
    let (metadata, _) = discover(issuer, &Http::Guarded(guarded.clone())).await?;
    let token = metadata
        .token_endpoint()
        .context("the provider has no token_endpoint")?;
    for url in [
        metadata.authorization_endpoint().url(),
        token.url(),
        metadata.jwks_uri().url(),
    ] {
        guarded.check_url(url)?;
    }
    state.cache.local().forget(&org_key(issuer)).await;
    Ok(())
}

/// [`authorization_url`] of an organization's provider. `email` goes as the hint of who signs in,
/// so nobody types it again.
pub(crate) async fn org_authorization_url(
    state: &AppState,
    client: &OrgClient,
    redirect_url: &str,
    email: &str,
) -> anyhow::Result<OidcAuthorization> {
    let endpoint = Endpoint::of_an_org(client, &state.config)?;
    let started = authorize(&state.cache, &endpoint, redirect_url, Some(email)).await?;
    // The browser goes there: a `javascript:` or an inner address does not come out of here.
    let url = openidconnect::url::Url::parse(&started.authorization_url)?;
    Guarded::new(&state.config, &client.customer())?.check_url(&url)?;
    Ok(started)
}

/// [`exchange_code`] of an organization's provider: what it said, with every field.
pub(crate) async fn org_exchange_code(
    state: &AppState,
    client: &OrgClient,
    redirect_url: &str,
    code: &str,
    nonce: &str,
    pkce_verifier: &str,
) -> anyhow::Result<Answer> {
    let endpoint = Endpoint::of_an_org(client, &state.config)?;
    let sent = Sent {
        redirect_url,
        code,
        nonce,
        pkce_verifier,
    };
    let verified = exchange(&state.cache, &endpoint, sent).await?;
    Ok(Answer {
        // The fields this crate knows leave out `hd`, the groups and the others.
        claims: payload(&verified.id_token)?,
        subject: verified.subject,
        email: verified.email,
        email_verified: verified.email_verified,
        name: verified.name,
    })
}

/// The fields of an `id_token` whose signature was checked.
fn payload(id_token: &str) -> anyhow::Result<serde_json::Value> {
    let body = id_token
        .split('.')
        .nth(1)
        .context("the id_token has no body")?;
    let bytes = data_encoding::BASE64URL_NOPAD
        .decode(body.as_bytes())
        .context("the id_token's body is not base64url")?;
    serde_json::from_slice(&bytes).context("the id_token's body is not JSON")
}

pub async fn authorization_url(
    cache: &Cache,
    provider: &OidcProviderConfig,
    redirect_url: &str,
) -> anyhow::Result<OidcAuthorization> {
    let endpoint = Endpoint::of_the_config(provider)?;
    authorize(cache, &endpoint, redirect_url, None).await
}

async fn authorize(
    cache: &Cache,
    provider: &Endpoint,
    redirect_url: &str,
    email: Option<&str>,
) -> anyhow::Result<OidcAuthorization> {
    let client = CoreClient::from_provider_metadata(
        provider_metadata(cache, provider).await?,
        ClientId::new(provider.client_id.clone()),
        Some(ClientSecret::new(provider.client_secret.clone())),
    )
    .set_redirect_uri(RedirectUrl::new(redirect_url.to_string())?);
    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();

    let mut request = client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .set_pkce_challenge(pkce_challenge);

    for scope in &provider.scopes {
        // The authorization-code flow already requests `openid`; adding it again
        // would emit a duplicate `scope=openid openid`.
        if scope == "openid" {
            continue;
        }
        request = request.add_scope(Scope::new(scope.clone()));
    }
    if let Some(email) = email {
        request = request.set_login_hint(LoginHint::new(email.to_string()));
    }

    let (authorization_url, state, nonce) = request.url();

    Ok(OidcAuthorization {
        authorization_url: authorization_url.to_string(),
        state: state.secret().to_string(),
        nonce: nonce.secret().to_string(),
        pkce_verifier: pkce_verifier.secret().to_string(),
    })
}

/// Exchange the IdP's `code` and verify the `id_token`. An `id_token` the cached keys do not
/// verify (an unknown `kid`, or a signature that fails) is checked once more against the keys
/// fetched again: the IdP rotated its signing key (see [`refetch`]). The code is never sent twice,
/// because it is single use.
pub async fn exchange_code(
    cache: &Cache,
    provider_name: &str,
    provider: &OidcProviderConfig,
    redirect_url: &str,
    code: &str,
    nonce: &str,
    pkce_verifier: &str,
) -> anyhow::Result<(ExternalIdentity, String)> {
    let endpoint = Endpoint::of_the_config(provider)?;
    let sent = Sent {
        redirect_url,
        code,
        nonce,
        pkce_verifier,
    };
    let verified = exchange(cache, &endpoint, sent).await?;
    let email = verified
        .email
        .ok_or_else(|| anyhow::anyhow!("OIDC provider did not return an email claim"))?;
    Ok((
        ExternalIdentity {
            provider: provider_name.to_string(),
            issuer: provider.issuer_url.clone(),
            subject: verified.subject,
            email_verified: verified.email_verified.unwrap_or(false),
            name: verified.name.unwrap_or_else(|| email.clone()),
            claims: verified.claims,
            email,
        },
        verified.id_token,
    ))
}

/// What goes back to the provider for the `id_token`.
struct Sent<'a> {
    redirect_url: &'a str,
    code: &'a str,
    nonce: &'a str,
    pkce_verifier: &'a str,
}

/// What an `id_token` says, checked.
struct Verified {
    subject: String,
    email: Option<String>,
    email_verified: Option<bool>,
    /// The name, or else the user name.
    name: Option<String>,
    claims: serde_json::Value,
    /// The raw compact JWT, kept so logout can send it back as `id_token_hint`.
    id_token: String,
}

async fn exchange(cache: &Cache, provider: &Endpoint, sent: Sent<'_>) -> anyhow::Result<Verified> {
    let build = |metadata: CoreProviderMetadata| -> anyhow::Result<_> {
        Ok(CoreClient::from_provider_metadata(
            metadata,
            ClientId::new(provider.client_id.clone()),
            Some(ClientSecret::new(provider.client_secret.clone())),
        )
        .set_redirect_uri(RedirectUrl::new(sent.redirect_url.to_string())?))
    };
    let mut client = build(provider_metadata(cache, provider).await?)?;
    let http_client = provider.http.calls();

    let token_response = client
        .exchange_code(AuthorizationCode::new(sent.code.to_string()))?
        .set_pkce_verifier(PkceCodeVerifier::new(sent.pkce_verifier.to_string()))
        .request_async(&http_client)
        .await
        .context("failed to exchange OIDC authorization code")?;

    let id_token = token_response
        .id_token()
        .ok_or_else(|| anyhow::anyhow!("OIDC provider did not return an id_token"))?;
    let id_token_raw = id_token.to_string();
    let nonce = Nonce::new(sent.nonce.to_string());
    let signature_failed = {
        let verifier = client.id_token_verifier();
        matches!(
            id_token.claims(&verifier, &nonce),
            Err(ClaimsVerificationError::SignatureVerification(_))
        )
    };
    if signature_failed && let Some(metadata) = refetch(cache, provider).await? {
        client = build(metadata)?;
    }
    let id_token_verifier = client.id_token_verifier();
    let claims = id_token
        .claims(&id_token_verifier, &nonce)
        .context("failed to verify OIDC id_token")?;

    if let Some(expected_access_token_hash) = claims.access_token_hash() {
        let actual_access_token_hash = AccessTokenHash::from_token(
            token_response.access_token(),
            id_token.signing_alg()?,
            id_token.signing_key(&id_token_verifier)?,
        )?;
        if actual_access_token_hash != *expected_access_token_hash {
            anyhow::bail!("OIDC access token hash verification failed");
        }
    }

    let name = claims
        .name()
        .and_then(|name| name.get(None))
        .map(|name| name.as_str().to_string())
        .or_else(|| {
            claims
                .preferred_username()
                .map(|username| username.as_str().to_string())
        });
    Ok(Verified {
        subject: claims.subject().as_str().to_string(),
        email: claims.email().map(|email| email.as_str().to_string()),
        email_verified: claims.email_verified(),
        name,
        claims: serde_json::to_value(claims).context("failed to serialize OIDC claims")?,
        id_token: id_token_raw,
    })
}

/// Build the RP-initiated logout URL (OpenID Connect Session Management
/// `end_session_endpoint`) so logging out of the app also terminates the IdP
/// session. Returns `None` if the provider's discovery document has no
/// `end_session_endpoint`. Sends `id_token_hint` (so the IdP knows which session
/// to end), `post_logout_redirect_uri`, and `client_id`.
pub async fn end_session_url(
    provider: &OidcProviderConfig,
    id_token: &str,
    post_logout_redirect: &str,
) -> anyhow::Result<Option<String>> {
    let discovery_url = format!(
        "{}/.well-known/openid-configuration",
        provider.issuer_url.trim_end_matches('/')
    );
    let http_client = http_client()?;
    let doc: serde_json::Value = http_client
        .get(&discovery_url)
        .send()
        .await
        .context("failed to fetch OIDC discovery document")?
        .json()
        .await
        .context("failed to parse OIDC discovery document")?;

    let Some(endpoint) = doc.get("end_session_endpoint").and_then(|v| v.as_str()) else {
        return Ok(None);
    };

    let (client_id, _) = client_credentials(provider)?;
    Ok(Some(build_end_session_url(
        endpoint,
        &client_id,
        id_token,
        post_logout_redirect,
    )?))
}

/// Build the RP-initiated logout URL (pure; no network) from a discovered
/// `end_session_endpoint` plus the hint/redirect/client params.
fn build_end_session_url(
    endpoint: &str,
    client_id: &str,
    id_token: &str,
    post_logout_redirect: &str,
) -> anyhow::Result<String> {
    let mut url =
        openidconnect::url::Url::parse(endpoint).context("invalid end_session_endpoint URL")?;
    url.query_pairs_mut()
        .append_pair("id_token_hint", id_token)
        .append_pair("post_logout_redirect_uri", post_logout_redirect)
        .append_pair("client_id", client_id);
    Ok(url.to_string())
}

fn client_credentials(provider: &OidcProviderConfig) -> anyhow::Result<(String, String)> {
    let client_id = std::env::var(&provider.client_id_env).with_context(|| {
        format!(
            "missing OIDC client id env var `{}`",
            provider.client_id_env
        )
    })?;
    let client_secret = std::env::var(&provider.client_secret_env).with_context(|| {
        format!(
            "missing OIDC client secret env var `{}`",
            provider.client_secret_env
        )
    })?;

    Ok((client_id, client_secret))
}

/// The provider's discovery and keys, kept in this instance's cache for an hour, and served for a
/// day past that while the IdP does not answer: an IdP down for a moment does not take down the
/// sign-in of those who had the documents. The keys are kept beside the discovery, which does not
/// serialize them (`#[serde(skip)]` in openidconnect).
async fn provider_metadata(
    cache: &Cache,
    provider: &Endpoint,
) -> anyhow::Result<CoreProviderMetadata> {
    let (metadata, jwks): (CoreProviderMetadata, CoreJsonWebKeySet) = cache
        .local()
        .remember(&provider.kept, METADATA_TTL, || {
            discover(&provider.issuer, &provider.http)
        })
        .stale(METADATA_STALE)
        .await?;
    Ok(metadata.set_jwks(jwks))
}

async fn discover(
    issuer: &str,
    http: &Http,
) -> anyhow::Result<(CoreProviderMetadata, CoreJsonWebKeySet)> {
    let http_client = http.calls();
    let metadata =
        CoreProviderMetadata::discover_async(IssuerUrl::new(issuer.to_string())?, &http_client)
            .await
            .context("failed to discover OIDC provider metadata")
            // The cache writes it to the log, and an organization's provider writes what is in it.
            .map_err(|error| match http {
                Http::Open(_) => error,
                Http::Guarded(_) => anyhow::anyhow!(brief(&error)),
            })?;
    let jwks = metadata.jwks().clone();
    Ok((metadata, jwks))
}

/// Forget the provider's documents and fetch them again, at most once every 60 s per provider, as
/// the JWKS clients do: an IdP that rotated its signing key signs with one the kept set does not
/// have, and without this the SSO would fail until the kept documents expire. `None` when the
/// provider was fetched again less than 60 s ago.
async fn refetch(
    cache: &Cache,
    provider: &Endpoint,
) -> anyhow::Result<Option<CoreProviderMetadata>> {
    let local = cache.local();
    let key = &provider.kept;
    let recent = format!("{key}:refetched");
    if local.get::<bool>(&recent).await.is_some() {
        return Ok(None);
    }
    local.put(&recent, &true, REFETCH_EVERY).await;
    local.forget(key).await;
    tracing::info!(issuer = %provider.issuer, "OIDC id_token not verified by the kept keys; fetching them again");
    provider_metadata(cache, provider).await.map(Some)
}

/// 10 s for a call to the IdP, 5 s of it to connect: an IdP that hangs fails the sign-in instead of
/// holding the request.
fn http_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::ClientBuilder::new()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .build()?)
}

fn effective_scopes(provider: &OidcProviderConfig) -> Vec<String> {
    let mut scopes = if provider.scopes.is_empty() {
        vec![
            "openid".to_string(),
            "profile".to_string(),
            "email".to_string(),
        ]
    } else {
        provider.scopes.clone()
    };

    if !scopes.iter().any(|scope| scope == "openid") {
        scopes.insert(0, "openid".to_string());
    }

    scopes
}

#[cfg(test)]
mod tests {
    use super::build_end_session_url;

    #[test]
    fn end_session_url_carries_hint_redirect_and_client() {
        let url = build_end_session_url(
            "https://idp.example/realms/x/protocol/openid-connect/logout",
            "my-client",
            "the.id.token",
            "https://app.example/auth/login",
        )
        .unwrap();
        assert!(url.starts_with("https://idp.example/realms/x/protocol/openid-connect/logout?"));
        assert!(url.contains("id_token_hint=the.id.token"));
        assert!(url.contains("client_id=my-client"));
        assert!(url.contains("post_logout_redirect_uri=https%3A%2F%2Fapp.example%2Fauth%2Flogin"));
    }
}
