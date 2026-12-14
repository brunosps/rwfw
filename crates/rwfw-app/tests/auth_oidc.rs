//! R21: the OIDC documents of mod-auth. The discovery and the keys are kept in the instance's
//! cache for an hour, and served for a day past that while the IdP does not answer; an `id_token`
//! signed with a key the kept set does not have fetches the keys again, at most once a minute.
//!
//! The IdP here is a local server that signs its `id_token`s with RSA keys made per test.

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
use rwfw_core::testing::{TestApp, TestServer};

const PROVIDER: &str = "rotating";

/// A key of the IdP: `kid` and the RSA pair.
fn key(kid: &str) -> Arc<CoreRsaPrivateSigningKey> {
    let pair = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).expect("an RSA key");
    let pem = pair.to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).expect("PEM");
    Arc::new(
        CoreRsaPrivateSigningKey::from_pem(&pem, Some(JsonWebKeyId::new(kid.to_string())))
            .expect("the key"),
    )
}

#[derive(Default)]
struct Published {
    /// The key in the JWKS, and the one that signs.
    jwks: Option<Arc<CoreRsaPrivateSigningKey>>,
    signing: Option<Arc<CoreRsaPrivateSigningKey>>,
    /// The nonce of the sign-in under way.
    nonce: String,
    /// The discovery answers 500.
    down: bool,
}

struct Idp {
    base_url: String,
    discovery_hits: Arc<AtomicUsize>,
    published: Arc<Mutex<Published>>,
    _server: TestServer,
}

impl Idp {
    async fn spawn(first: Arc<CoreRsaPrivateSigningKey>) -> Idp {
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

    fn discovery_hits(&self) -> usize {
        self.discovery_hits.load(Ordering::SeqCst)
    }

    /// The IdP rotates its key: the JWKS has only `next`, which signs from now on.
    fn rotate(&self, next: Arc<CoreRsaPrivateSigningKey>) {
        let mut published = self.published.lock().unwrap();
        published.jwks = Some(next.clone());
        published.signing = Some(next);
    }

    fn down(&self, down: bool) {
        self.published.lock().unwrap().down = down;
    }
}

/// An `id_token` for `sso@example.com`, to the app (the client id is `CARGO_PKG_NAME`).
fn id_token(issuer: &str, key: &CoreRsaPrivateSigningKey, nonce: &str) -> String {
    let now = chrono::Utc::now();
    let claims = CoreIdTokenClaims::new(
        IssuerUrl::new(issuer.to_string()).unwrap(),
        vec![Audience::new(env!("CARGO_PKG_NAME").to_string())],
        now + chrono::Duration::minutes(5),
        now,
        StandardClaims::new(SubjectIdentifier::new("sso-user-1".to_string()))
            .set_email(Some(EndUserEmail::new("sso@example.com".to_string())))
            .set_email_verified(Some(true)),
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

async fn boot(idp: &Idp) -> TestApp {
    let provider = format!("auth.oidc.providers.{PROVIDER}");
    TestApp::builder()
        .config(&format!("{provider}.issuer_url"), idp.base_url.as_str())
        .config(&format!("{provider}.display_name"), "Rotating IdP")
        .config(&format!("{provider}.client_id_env"), "CARGO_PKG_NAME")
        .config(&format!("{provider}.client_secret_env"), "CARGO_PKG_NAME")
        .boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
}

/// Start a sign-in: the IdP learns the nonce, and the test gets the `state` for the callback.
async fn start(app: &TestApp, idp: &Idp) -> String {
    let response = app
        .get(&format!("/auth/sso/{PROVIDER}/start"))
        .await
        .assert_status(303);
    let location = response.header("location").expect("a redirect to the IdP");
    assert!(location.starts_with(&idp.base_url), "{location}");
    let url = openidconnect::url::Url::parse(&location).unwrap();
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
            .unwrap_or_else(|| panic!("no {name} in {location}"))
    };
    idp.published.lock().unwrap().nonce = param("nonce");
    param("state")
}

async fn callback(app: &TestApp, state: &str) -> rwfw_core::testing::TestResponse {
    app.get(&format!(
        "/auth/sso/{PROVIDER}/callback?code=the-code&state={state}"
    ))
    .await
}

#[rwfw_macros::test]
async fn the_documents_are_kept_and_serve_while_the_idp_is_down() {
    let idp = Idp::spawn(key("a")).await;
    let app = boot(&idp).await;
    app.freeze();
    start(&app, &idp).await;
    start(&app, &idp).await;
    assert_eq!(idp.discovery_hits(), 1);

    // An hour later the IdP is down: the kept documents still start a sign-in.
    app.travel(chrono::Duration::minutes(61));
    idp.down(true);
    start(&app, &idp).await;
    // Past the day they serve, the sign-in fails.
    app.travel(chrono::Duration::hours(25));
    app.get(&format!("/auth/sso/{PROVIDER}/start"))
        .await
        .assert_redirect("/auth/login")
        .follow()
        .await
        .assert_see_text("Failed to start SSO login");
}

#[rwfw_macros::test]
async fn a_rotated_key_fetches_the_keys_again_once_a_minute() {
    let idp = Idp::spawn(key("a")).await;
    let app = boot(&idp).await;
    app.freeze();

    // The IdP rotates between the start and the callback: the kept keys do not verify the
    // id_token, so the callback fetches them again.
    let state = start(&app, &idp).await;
    idp.rotate(key("b"));
    callback(&app, &state).await.assert_redirect("/home");
    assert_eq!(idp.discovery_hits(), 2);
    assert!(app.cookie("rwfw_session").is_some());

    // Another rotation within the minute: no fetch, the sign-in fails.
    let state = start(&app, &idp).await;
    idp.rotate(key("c"));
    callback(&app, &state)
        .await
        .assert_redirect("/auth/login")
        .follow()
        .await
        .assert_see_text("SSO login failed");
    assert_eq!(idp.discovery_hits(), 2);

    // A minute later, it fetches them again.
    app.travel(chrono::Duration::seconds(61));
    let state = start(&app, &idp).await;
    callback(&app, &state).await.assert_redirect("/home");
    assert_eq!(idp.discovery_hits(), 3);
}
