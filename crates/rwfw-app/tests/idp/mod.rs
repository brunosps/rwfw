//! A local OIDC provider for the tests: it signs its `id_token`s with RSA keys made per test, and
//! signs in whoever [`Idp::signs_in`] says. Each test crate uses part of it.
#![allow(dead_code)]

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use openidconnect::core::{
    CoreGenderClaim, CoreJsonWebKeySet, CoreJweContentEncryptionAlgorithm, CoreJwsSigningAlgorithm,
    CoreRsaPrivateSigningKey,
};
use openidconnect::{
    AdditionalClaims, Audience, EndUserEmail, EndUserName, IdToken, IdTokenClaims, IssuerUrl,
    JsonWebKeyId, Nonce, PrivateSigningKey, StandardClaims, SubjectIdentifier,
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
    /// The only code `/token` takes. Any, when `None`.
    pub code: Option<String>,
    /// The `Authorization` and the body of the last call to `/token`.
    pub exchanged: Option<(String, String)>,
    /// What happens elsewhere while the app waits for `/token`.
    pub during_token: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    /// The discovery sends whoever asks to this address.
    pub moved_to: Option<String>,
    /// Another address in place of `/token` in the discovery.
    pub token_endpoint: Option<String>,
}

/// Who the IdP signs in: `sso-user-1`, `sso@example.com`, with the email confirmed.
#[derive(Clone)]
pub struct Claims {
    pub subject: String,
    /// Empty: the `id_token` has none.
    pub email: String,
    pub verified: bool,
    /// The `id_token` has no `email_verified`, as Microsoft Entra's.
    pub silent: bool,
    pub name: Option<String>,
    /// The other fields: `hd`, the groups.
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Extra {
    #[serde(flatten)]
    all: serde_json::Map<String, serde_json::Value>,
}

impl AdditionalClaims for Extra {}

impl Default for Claims {
    fn default() -> Self {
        Claims {
            subject: "sso-user-1".into(),
            email: "sso@example.com".into(),
            verified: true,
            silent: false,
            name: None,
            extra: serde_json::Map::new(),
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
                        let mut document = document.clone();
                        let published = for_discovery.lock().unwrap();
                        let (down, moved_to) = (published.down, published.moved_to.clone());
                        if let Some(other) = &published.token_endpoint {
                            document["token_endpoint"] = other.as_str().into();
                        }
                        drop(published);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            if down {
                                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                            }
                            match moved_to {
                                Some(to) => {
                                    axum::response::Redirect::temporary(&to).into_response()
                                }
                                None => axum::Json(document).into_response(),
                            }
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
                    post(move |headers: HeaderMap, body: String| {
                        let mut published = for_token.lock().unwrap();
                        let sent = openidconnect::url::form_urlencoded::parse(body.as_bytes())
                            .find(|(name, _)| name == "code")
                            .map(|(_, code)| code.into_owned());
                        let takes = published.code.is_none() || published.code == sent;
                        let authorization = headers
                            .get("authorization")
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or_default();
                        published.exchanged = Some((authorization.to_string(), body));
                        let during = published.during_token.take();
                        let token = id_token(
                            &issuer,
                            published.signing.as_deref().expect("a signing key"),
                            &published.nonce,
                            &published.claims,
                        );
                        async move {
                            if !takes {
                                let refused = serde_json::json!({ "error": "invalid_grant" });
                                return (StatusCode::BAD_REQUEST, axum::Json(refused))
                                    .into_response();
                            }
                            if let Some(during) = during {
                                during.await;
                            }
                            axum::Json(serde_json::json!({
                                "access_token": "access",
                                "token_type": "bearer",
                                "expires_in": 300,
                                "id_token": token,
                            }))
                            .into_response()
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
    let email = (!claims.email.is_empty()).then(|| EndUserEmail::new(claims.email.clone()));
    let name = claims
        .name
        .clone()
        .map(|name| EndUserName::new(name).into());
    let standard = StandardClaims::new(SubjectIdentifier::new(claims.subject.clone()))
        .set_name(name)
        .set_email(email)
        .set_email_verified((!claims.silent).then_some(claims.verified));
    let claims = IdTokenClaims::<Extra, CoreGenderClaim>::new(
        IssuerUrl::new(issuer.to_string()).unwrap(),
        vec![Audience::new(env!("CARGO_PKG_NAME").to_string())],
        now + chrono::Duration::minutes(5),
        now,
        standard,
        Extra {
            all: claims.extra.clone(),
        },
    )
    .set_nonce(Some(Nonce::new(nonce.to_string())));
    IdToken::<_, _, CoreJweContentEncryptionAlgorithm, _>::new(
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
    at_the_idp(idp, location)("state").expect("a state")
}

/// The browser gets to the IdP by `location`: it learns the nonce. What the address says, by name.
pub fn at_the_idp(idp: &Idp, location: &str) -> impl Fn(&str) -> Option<String> + use<> {
    assert!(location.starts_with(&idp.base_url), "{location}");
    let url = openidconnect::url::Url::parse(location).unwrap();
    let param = move |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    idp.published.lock().unwrap().nonce = param("nonce").expect("a nonce");
    param
}

pub async fn callback(app: &TestApp, state: &str) -> rwfw_core::testing::TestResponse {
    app.get(&format!(
        "/auth/sso/{PROVIDER}/callback?code=the-code&state={state}"
    ))
    .await
}
