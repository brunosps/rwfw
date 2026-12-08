//! R04 navigation policy over HTTP: the `no_prefetch` guard on the report demo
//! and on the SSO start, the layout metas, and the logout response.
//! The browser side (morph, Turbo's prefetch, logout redirects) is in `e2e.rs`.

mod common;

use common::{MockIdp, TestApp};
use rwfw_core::view::{TemplateRoot, ViewRenderer};
use sea_orm::{ConnectionTrait, Statement};

fn report_runs(html: &str) -> u64 {
    let marker = r#"id="report-runs">"#;
    let start = html.find(marker).expect("report runs") + marker.len();
    let end = start + html[start..].find('<').unwrap();
    html[start..end].parse().unwrap()
}

#[tokio::test]
async fn a_prefetch_of_the_report_does_not_run_its_handler() {
    let app = TestApp::spawn().await.expect("test app");

    let first = app.get("/demo/report").send().await.unwrap();
    assert_eq!(first.status().as_u16(), 200);
    let runs = report_runs(&first.text().await.unwrap());

    for (header, value) in [
        ("x-sec-purpose", "prefetch"),
        ("sec-purpose", "prefetch;prerender"),
    ] {
        let res = app
            .get("/demo/report")
            .header(header, value)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 204, "{header}: {value}");
        assert_eq!(res.headers()["cache-control"], "no-store");
        assert!(res.headers().get("content-type").is_none());
        assert!(res.text().await.unwrap().is_empty());
    }

    let again = app.get("/demo/report").send().await.unwrap();
    assert_eq!(report_runs(&again.text().await.unwrap()), runs + 1);
}

async fn login_states(app: &TestApp, provider: &str) -> i64 {
    let backend = app.db.get_database_backend();
    let sql = format!(
        "SELECT COUNT(*) AS n FROM auth_oauth_login_states WHERE provider = {}",
        rwfw_core::sql::placeholder(backend, 1)
    );
    app.db
        .query_one(Statement::from_sql_and_values(
            backend,
            sql,
            [provider.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "n")
        .unwrap()
}

/// The SSO start calls the IdP and stores an OIDC state row: a prefetch must do
/// neither. Without the header it does both and redirects to the IdP.
#[tokio::test]
async fn a_prefetch_of_the_sso_start_does_not_reach_the_idp() {
    let idp = MockIdp::spawn().await;
    let app = TestApp::spawn_with(|config| idp.configure(config, "mock-start"))
        .await
        .expect("test app");
    let states = login_states(&app, "mock-start").await;

    let login = app.get("/auth/login").send().await.unwrap();
    let login = login.text().await.unwrap();
    // MiniJinja escapes the slashes in the href.
    let link = login
        .split("<a ")
        .find(|tag| tag.contains("Continue with Mock IdP"))
        .expect("SSO link");
    assert!(
        link.contains("mock-start&#x2f;start") && link.contains(r#"data-turbo="false""#),
        "{link}"
    );

    let res = app
        .get("/auth/sso/mock-start/start")
        .header("x-sec-purpose", "prefetch")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 204);
    assert_eq!(res.headers()["cache-control"], "no-store");
    assert_eq!(idp.discovery_hits(), 0);
    assert_eq!(login_states(&app, "mock-start").await, states);

    let res = app.get("/auth/sso/mock-start/start").send().await.unwrap();
    assert_eq!(res.status().as_u16(), 303);
    let location = res.headers()["location"].to_str().unwrap();
    assert!(
        location.starts_with(&format!("{}/authorize?", idp.base_url)),
        "{location}"
    );
    assert!(idp.discovery_hits() >= 1);
    assert_eq!(login_states(&app, "mock-start").await, states + 1);
}

#[tokio::test]
async fn layouts_carry_the_navigation_metas() {
    let app = TestApp::spawn().await.expect("test app");
    app.login_admin().await;

    let home = app.get("/home").send().await.unwrap().text().await.unwrap();
    for meta in [
        r#"<meta name="turbo-refresh-method" content="morph">"#,
        r#"<meta name="turbo-refresh-scroll" content="preserve">"#,
        r#"<meta name="turbo-prefetch" content="true">"#,
    ] {
        assert!(home.contains(meta), "missing {meta}");
    }
    assert!(
        !home.contains("turbo-cache-control"),
        "home is not sensitive"
    );
    assert!(!home.contains("turbo-visit-control"));
    assert!(
        home.contains(r#"<form method="post" action="/auth/logout" data-turbo="false">"#),
        "logout form posts through Turbo"
    );

    let login = app
        .get("/auth/login")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(login.contains(r#"<meta name="turbo-visit-control" content="reload">"#));
    assert!(login.contains(r#"<meta name="turbo-refresh-method" content="morph">"#));

    // R12: a page that reloads posts its form without Turbo, or Turbo's fetch would read the
    // errors of a failed submit and the reload would show the page without them.
    let register = app
        .get("/auth/register")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for (page, action) in [(&login, "login"), (&register, "register")] {
        let form = page
            .split("<form ")
            .skip(1)
            .map(|rest| &rest[..rest.find('>').unwrap()])
            .find(|tag| {
                tag.contains(&format!("auth&#x2f;{action}\""))
                    || tag.contains(&format!("auth/{action}\""))
            })
            .unwrap_or_else(|| panic!("no {action} form"));
        assert!(
            form.contains(r#"data-turbo="false""#),
            "{action}: <form {form}>"
        );
    }
}

/// The app's real layouts, rendered with and without `sensitive`, as the
/// `sensitive` middleware leaves it for the `View`.
#[test]
fn a_sensitive_page_asks_turbo_for_no_snapshot() {
    let dir = std::env::temp_dir().join(format!("rwfw_navigation_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("page.html.j2"),
        r#"{% extends "layouts/app.html.j2" %}{% block content %}<p>statement</p>{% endblock %}"#,
    )
    .unwrap();
    let layouts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/templates");
    let renderer = ViewRenderer::new(vec![TemplateRoot::app(&dir), TemplateRoot::app(&layouts)]);
    let render = |ctx: serde_json::Value| {
        renderer
            .render_to_string(
                "page",
                rwfw_core::reactive::minijinja::Value::from_serialize(ctx),
            )
            .unwrap()
    };

    let meta = r#"<meta name="turbo-cache-control" content="no-cache">"#;
    let sensitive = render(serde_json::json!({ "sensitive": true }));
    assert!(sensitive.contains(meta) && sensitive.contains("statement"));
    assert!(!render(serde_json::json!({})).contains(meta));
}

#[tokio::test]
async fn the_logout_response_is_not_stored() {
    let app = TestApp::spawn().await.expect("test app");
    app.login_admin().await;
    let token = app.csrf_token("/home").await;
    let res = app
        .post("/auth/logout")
        .header("x-csrf-token", &token)
        .form(&[("_csrf", token.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 303);
    assert_eq!(res.headers()["location"], "/auth/login");
    assert_eq!(res.headers()["cache-control"], "no-store");
}
