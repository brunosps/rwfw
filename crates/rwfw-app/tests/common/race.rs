//! Two transactions at once, on Postgres: SQLite's one connection runs them one after the other.

use std::time::Duration;

use rwfw_core::sql::sql;
use rwfw_core::testing::TestApp;

pub fn postgres(app: &TestApp) -> bool {
    app.database_url().starts_with("postgres")
}

/// Until another connection of the test's database waits for a lock.
pub async fn someone_waits(app: &TestApp) {
    for _ in 0..400 {
        let waiting = sql!(
            "SELECT pid FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'"
        )
        .all(app.db())
        .await
        .unwrap();
        if !waiting.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("nobody waited for the lock");
}
