//! R21: the OIDC documents of mod-auth. The discovery and the keys are kept in the instance's
//! cache for an hour, and served for a day past that while the IdP does not answer; an `id_token`
//! signed with a key the kept set does not have fetches the keys again, at most once a minute.
//!
//! The IdP here is a local server that signs its `id_token`s with RSA keys made per test.

mod idp;

use idp::{Idp, PROVIDER, boot, callback, key, start};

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
