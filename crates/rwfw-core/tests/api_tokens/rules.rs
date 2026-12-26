//! What the boot refuses, and what never shows a value.

use axum::Router;
use rwfw_core::api_tokens::Kind;
use rwfw_core::app::RwfwApp;
use rwfw_core::authz::Memberships;
use rwfw_core::config::AppConfig;
use rwfw_core::sql::sql;
use rwfw_core::testing::{TestApp, TestAppBuilder, UserFactory};
use serde_json::{Value, json};

use crate::model::*;

async fn refused(
    builder: TestAppBuilder,
    build: impl AsyncFnOnce(AppConfig) -> anyhow::Result<Router>,
) -> String {
    match builder.try_boot(build, run_migrations).await {
        Ok(_) => panic!("the app started"),
        Err(error) => format!("{error:#}"),
    }
}

async fn complete(config: AppConfig) -> anyhow::Result<Router> {
    declared(RwfwApp::new(config)).build().await
}

#[rwfw_macros::test]
async fn the_section_is_checked() {
    let on = || TestApp::builder().config("api_tokens.enabled", true);
    let error = refused(on(), complete).await;
    assert!(error.contains("api_tokens.prefix is missing"), "{error}");
    let error = refused(on().config("api_tokens.prefix", "CS"), complete).await;
    assert!(error.contains("api_tokens.prefix `CS`"), "{error}");
    let error = refused(builder().config("api_tokens.ttl", 3), complete).await;
    assert!(error.contains("api_tokens"), "{error}");
    let error = refused(builder().config("api_tokens.ttl_days", 400), complete).await;
    assert!(error.contains("ttl_days"), "{error}");
}

#[rwfw_macros::test]
async fn the_types_are_checked() {
    let error = refused(builder(), async |config| {
        RwfwApp::new(config)
            .module(Box::new(Ak))
            .resource::<Org>(Memberships::framework())
            .build()
            .await
    })
    .await;
    assert!(error.contains("no type takes a token"), "{error}");
    let error = refused(builder(), async |config| {
        declared(RwfwApp::new(config))
            .api_tokens(Kind::new("ak_project", &["author"]))
            .build()
            .await
    })
    .await;
    assert!(error.contains("take its Kind out"), "{error}");
    let error = refused(builder(), async |config| {
        declared(RwfwApp::new(config))
            .api_tokens(Kind::new("workspace", &["agent"]))
            .build()
            .await
    })
    .await;
    assert!(error.contains("declared twice"), "{error}");
}

#[rwfw_macros::test]
async fn a_value_is_in_no_text() {
    let app = app().await;
    let token = app.token(&project(1, false), ProjectRole::Author).await;
    assert!(!format!("{token:?}").contains(&token.value));
    let (_, logged) = captured(async {
        app.get("/ak/projects/1/view")
            .bearer(&token)
            .await
            .assert_ok();
        app.get("/ak/plain/1/view").bearer(&token).await;
        app.get("/ak/forgets").bearer(&token).await;
        app.post("/ak/note/1")
            .body("not json", "application/json")
            .bearer(&token)
            .await;
    })
    .await;
    assert!(logged.contains("rwfw::api_tokens"), "{logged}");
    assert!(!logged.contains(&token.value[3..]), "{logged}");
}

/// Where a value is made: the answer has it, and nothing else does.
#[rwfw_macros::test]
async fn a_new_value_is_only_in_its_answer() {
    let app = app().await;
    let ana = UserFactory::new().create(&app).await;
    app.grant(ana.id, &project(1, false), ProjectRole::Manager)
        .await;
    app.sign_in(ana.id).await;
    let (values, logged) = captured(async {
        let ask = json!({ "name": "agent", "role": "author" });
        let first = app.post("/ak/manage/1").json(&ask).await;
        let made: Value = first.json();
        let (id, value) = (
            made["id"].as_str().unwrap(),
            made["value"].as_str().unwrap(),
        );
        let ask = json!({ "seen": &value[..7] });
        let path = format!("/ak/manage/1/{id}/rotate");
        let second = app.post(&path).json(&ask).await;
        let rotated: Value = second.json();
        let values = [value, rotated["value"].as_str().unwrap()].map(str::to_string);
        for (answer, value) in [&first, &second].into_iter().zip(&values) {
            let headers = format!("{:?}", answer.headers());
            assert!(!headers.contains(&value[3..]), "{headers}");
        }
        app.get("/ak/manage/1").accept_json().await.assert_ok();
        values
    })
    .await;
    for value in &values {
        assert!(!logged.contains(&value[3..]), "{logged}");
        let like = format!("%{}%", &value[3..]);
        let jobs: i64 =
            sql!("SELECT COUNT(*) AS n FROM rwfw_jobs WHERE CAST(args AS TEXT) LIKE {like}")
                .one(app.db())
                .await
                .unwrap()
                .try_get("", "n")
                .unwrap();
        assert_eq!(jobs, 0);
    }
}

/// The output of `work` and what it logged, at `trace`.
async fn captured<T>(work: impl Future<Output = T>) -> (T, String) {
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use tracing::instrument::WithSubscriber;

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let sink = Sink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let done = work.with_subscriber(subscriber).await;
    let logged = String::from_utf8_lossy(&sink.0.lock().unwrap()).into_owned();
    (done, logged)
}
