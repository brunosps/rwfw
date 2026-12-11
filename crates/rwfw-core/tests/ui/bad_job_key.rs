use rwfw_core::jobs::{Job, JobContext, JobError, job};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct SyncAccount {
    account_id: i64,
}

#[job(name = "accounts.sync", unique = "pending", key = "{acount_id}")]
impl Job for SyncAccount {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

fn main() {}
