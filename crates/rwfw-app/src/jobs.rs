//! The app's own jobs.

use rwfw_core::jobs::{Job, JobContext, JobError, job};
use rwfw_core::sql::{Sql, sql};
use serde::{Deserialize, Serialize};

/// Delete the sessions and the SSO login states past their `expires_at`. A sign-out deletes its
/// session and a login deletes the state it used, but the ones that expire unused stay until
/// this runs. `build_app` schedules it every hour (docs/SCHEDULE.md).
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct PruneSessions;

#[job(
    name = "app.prune_sessions",
    attempts = 3,
    unscoped = "the sign-in tables belong to no tenant"
)]
impl Job for PruneSessions {
    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let now = Sql::now();
        let sessions = sql!("DELETE FROM auth_sessions WHERE expires_at <= {now}")
            .execute(ctx.db())
            .await?;
        let now = Sql::now();
        let states = sql!("DELETE FROM auth_oauth_login_states WHERE expires_at <= {now}")
            .execute(ctx.db())
            .await?;
        if sessions + states > 0 {
            tracing::info!(
                "deleted {sessions} expired session(s) and {states} expired SSO login state(s)"
            );
        }
        Ok(())
    }
}
