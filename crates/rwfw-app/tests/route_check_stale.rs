//! R07: a `route!` that names no route stops the boot.
//!
//! It has a test binary of its own: the check reads every `route!` linked into the binary, so this
//! one would stop the boot of every other test here.

use rwfw_core::testing::TestApp;
use rwfw_macros::route;

#[allow(dead_code)]
fn stale_link() -> String {
    route!("/blog/post/{id}", id = 1)
}

#[tokio::test]
async fn a_stale_route_macro_stops_the_boot() {
    // On a migrated database: the boot checks the resource types' tables before the routes.
    let error = TestApp::builder()
        .manifest_dir(env!("CARGO_MANIFEST_DIR"))
        .try_boot(rwfw_app::build_router, rwfw_app::run_migrations)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with("route check failed: 1 link to fix"),
        "{error}"
    );
    assert!(
        error
            .contains("crates/rwfw-app/tests/route_check_stale.rs:11  route!(\"/blog/post/{id}\")"),
        "{error}"
    );
    assert!(
        error.contains("no such route; did you mean \"/blog/posts/{id}\"?"),
        "{error}"
    );
}
