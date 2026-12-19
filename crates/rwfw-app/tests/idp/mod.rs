//! A local OIDC provider for the tests: it signs its `id_token`s with RSA keys made per test, and
//! signs in whoever [`Idp::signs_in`] says. Each test crate uses part of it.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::routing::{get, post};
use openidconnect::core::{
    CoreIdToken, CoreIdTokenClaims, CoreJsonWebKeySet, CoreJwsSigningAlgorithm,
    CoreRsaPrivateSigningKey,
};
use openidconnect::{
    Audience, EmptyAdditionalClaims, EndUserEmail, IssuerUrl, JsonWebKeyId, Nonce,
    PrivateSigningKey, StandardClaims, SubjectIdentifier,
};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rwfw_core::testing::{TestApp, TestAppBuilder, TestServer};

pub const PROVIDER: &str = "rotating";

/// A key of the IdP: `kid` and the RSA pair.
pub fn key(kid: &str) -> Arc<CoreRsaPrivateSigningKey> {
    let pair = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).expect("an RSA key");
    let pem = pair.to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).expect("PEM");
    Arc::new(
        CoreRsaPrivateSigningKey::from_pem(&pem, Some(JsonWebKeyId::new(kid.to_string())))
            .expect("the key"),
    )
}

#[derive(Default)]
pub struct Published {
    /// The key in the JWKS, and the one that signs.
    jwks: Option<Arc<CoreRsaPrivateSigningKey>>,
    signing: Option<Arc<CoreRsaPrivateSigningKey>>,
    /// The nonce of the sign-in under way.
    pub nonce: String,
    /// The discovery answers 500.
    down: bool,
    /// Who the IdP signs in.
    claims: Claims,
}

/// Who the IdP signs in: `sso-user-1`, `sso@example.com`, with the email confirmed.
#[derive(Clone)]
pub struct Claims {
    pub subject: String,
    pub email: String,
    pub verified: bool,
}

impl Default for Claims {
    fn default() -> Self {
        Claims {
            subject: "sso-user-1".into(),
            email: "sso@example.com".into(),
            verified: true,
        }
    }
}

pub struct Idp {
    pub base_url: String,
    discovery_hits: Arc<AtomicUsize>,
    pub published: Arc<Mutex<Published>>,
    _server: TestServer,
}

impl Idp {
    pub async fn spawn(first: Arc<CoreRsaPrivateSigningKey>) -> Idp {
        let discovery_hits = Arc::new(AtomicUsize::new(0));
        let published = Arc::new(Mutex::new(Published {
            jwks: Some(first.clone()),
            signing: Some(first),
            ..Published::default()
        }));
        let (hits, shared) = (discovery_hits.clone(), published.clone());
        let server = rwfw_core::testing::serve_with(move |base_url| {
            let document = serde_json::json!({
                "issuer": base_url,
                "authorization_endpoint": format!("{base_url}/authorize"),
                "token_endpoint": format!("{base_url}/token"),
                "jwks_uri": format!("{base_url}/jwks"),
                "response_types_supported": ["code"],
                "subject_types_supported": ["public"],
                "id_token_signing_alg_values_supported": ["RS256"],
            });
            let issuer = base_url.to_string();
            let (for_discovery, for_jwks, for_token) =
                (shared.clone(), shared.clone(), shared.clone());
            axum::Router::new()
                .route(
                    "/.well-known/openid-configuration",
                    get(move || {
                        let hits = hits.clone();
                        let document = document.clone();
                        let down = for_discovery.lock().unwrap().down;
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            if down {
                                return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
                            }
                            Ok(axum::Json(document))
                        }
                    }),
                )
                .route(
                    "/jwks",
                    get(move || {
                        let keys = for_jwks
                            .lock()
                            .unwrap()
                            .jwks
                            .iter()
                            .map(|key| key.as_verification_key())
                            .collect();
                        async move { axum::Json(CoreJsonWebKeySet::new(keys)) }
                    }),
                )
                .route(
                    "/token",
                    post(move || {
                        let published = for_token.lock().unwrap();
                        let token = id_token(
                            &issuer,
                            published.signing.as_deref().expect("a signing key"),
                            &published.nonce,
                            &published.claims,
                        );
                        async move {
                            axum::Json(serde_json::json!({
                                "access_token": "access",
                                "token_type": "bearer",
                                "expires_in": 300,
                                "id_token": token,
                            }))
                        }
                    }),
                )
        })
        .await;
        Idp {
            base_url: server.url().to_string(),
            discovery_hits,
            published,
            _server: server,
        }
    }

    pub fn discovery_hits(&self) -> usize {
        self.discovery_hits.load(Ordering::SeqCst)
    }

    /// The IdP rotates its key: the JWKS has only `next`, which signs from now on.
    pub fn rotate(&self, next: Arc<CoreRsaPrivateSigningKey>) {
        let mut published = self.published.lock().unwrap();
        published.jwks = Some(next.clone());
        published.signing = Some(next);
    }

    pub fn down(&self, down: bool) {
        self.published.lock().unwrap().down = down;
    }

    /// The next sign-ins are of `claims`.
    pub fn signs_in(&self, claims: Claims) {
        self.published.lock().unwrap().claims = claims;
    }
}

/// An `id_token` of `claims`, to the app (the client id is `CARGO_PKG_NAME`).
fn id_token(issuer: &str, key: &CoreRsaPrivateSigningKey, nonce: &str, claims: &Claims) -> String {
    let now = chrono::Utc::now();
    let claims = CoreIdTokenClaims::new(
        IssuerUrl::new(issuer.to_string()).unwrap(),
        vec![Audience::new(env!("CARGO_PKG_NAME").to_string())],
        now + chrono::Duration::minutes(5),
        now,
        StandardClaims::new(SubjectIdentifier::new(claims.subject.clone()))
            .set_email(Some(EndUserEmail::new(claims.email.clone())))
            .set_email_verified(Some(claims.verified)),
        EmptyAdditionalClaims {},
    )
    .set_nonce(Some(Nonce::new(nonce.to_string())));
    CoreIdToken::new(
        claims,
        key,
        CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256,
        None,
        None,
    )
    .expect("a signed id_token")
    .to_string()
}

/// `builder` with the IdP as the provider `rotating`, "Rotating IdP".
pub fn with_idp(idp: &Idp, builder: TestAppBuilder) -> TestAppBuilder {
    let provider = format!("auth.oidc.providers.{PROVIDER}");
    builder
        .config(&format!("{provider}.issuer_url"), idp.base_url.as_str())
        .config(&format!("{provider}.display_name"), "Rotating IdP")
        .config(&format!("{provider}.client_id_env"), "CARGO_PKG_NAME")
        .config(&format!("{provider}.client_secret_env"), "CARGO_PKG_NAME")
}

pub async fn boot(idp: &Idp) -> TestApp {
    with_idp(idp, TestApp::builder())
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

/// Start a sign-in: the IdP learns the nonce, and the test gets the `state` for the callback.
pub async fn start(app: &TestApp, idp: &Idp) -> String {
    let response = app
        .get(&format!("/auth/sso/{PROVIDER}/start"))
        .await
        .assert_status(303);
    let location = response.header("location").expect("a redirect to the IdP");
    assert!(location.starts_with(&idp.base_url), "{location}");
    let url = openidconnect::url::Url::parse(location).unwrap();
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
            .unwrap_or_else(|| panic!("no {name} in {location}"))
    };
    idp.published.lock().unwrap().nonce = param("nonce");
    param("state")
}

pub async fn callback(app: &TestApp, state: &str) -> rwfw_core::testing::TestResponse {
    app.get(&format!(
        "/auth/sso/{PROVIDER}/callback?code=the-code&state={state}"
    ))
    .await
}
