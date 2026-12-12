//! R20: the app's schedule, `app.prune_sessions` from `build_app`, and its job. The guide's
//! example: the schedule through `app.schedule()`, the job straight through `perform`.

use chrono::{Duration, TimeZone, Utc};
use rwfw_app::jobs::PruneSessions;
use rwfw_core::sql::{Sql, sql};
use rwfw_core::testing::TestApp;

#[rwfw_macros::test]
async fn prune_sessions_runs_every_hour(app: TestApp) {
    app.freeze();
    app.travel_to(Utc.with_ymd_and_hms(2026, 12, 14, 10, 20, 0).unwrap());
    let schedule = app.schedule();
    assert_eq!(
        schedule.upcoming("app.prune_sessions", 2),
        [
            Utc.with_ymd_and_hms(2026, 12, 14, 11, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap()
        ]
    );
    schedule.run_due().await.assert_nothing_fired();
    schedule.travel_to_next("app.prune_sessions").await;
    schedule
        .run_due()
        .await
        .assert_fired("app.prune_sessions");
    app.jobs().drain().await.assert_all_completed();
}

#[rwfw_macros::test]
async fn prune_sessions_deletes_only_what_expired(app: TestApp) {
    app.sign_in_admin().await;
    let insert_state = async |state: &str, expires_at: chrono::DateTime<Utc>| {
        let expires_at = Sql::time(expires_at);
        sql!(
            "INSERT INTO auth_oauth_login_states (provider, state, nonce, pkce_verifier, expires_at)
             VALUES ('google', {state}, 'nonce', 'verifier', {expires_at})"
        )
        .execute(app.db())
        .await
        .unwrap();
    };
    insert_state("gone", app.now() - Duration::minutes(1)).await;
    insert_state("live", app.now() + Duration::minutes(9)).await;

    app.jobs().perform(PruneSessions).await.assert_completed();
    app.assert_database_count("auth_sessions", 1).await;
    app.assert_database_count("auth_oauth_login_states", 1).await;

    app.travel(Duration::days(400));
    app.jobs().perform(PruneSessions).await.assert_completed();
    app.assert_database_count("auth_sessions", 0).await;
    app.assert_database_count("auth_oauth_login_states", 0).await;
}
