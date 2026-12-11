use rwfw_core::jobs::{Job, JobContext, JobError, job};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct SyncAccount {
    account_id: i64,
    kind: String,
}

#[job(
    name = "accounts.sync",
    queue = "sync",
    priority = -5,
    attempts = 1000,
    backoff = "500ms",
    backoff_max = "6h",
    timeout = "24h",
    debounce = "30s",
    max_wait = "5m",
    after_dead = "1h",
    key = "{account_id}:{kind}",
    expire_after = "7d",
    sensitive,
    max_snoozes = 3
)]
impl Job for SyncAccount {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

fn main() {
    let job = SyncAccount { account_id: 7, kind: "full".into() };
    assert_eq!(job.key().as_deref(), Some("7:full"));
    assert_eq!(<SyncAccount as Job>::NAME, "accounts.sync");
    assert!(!<SyncAccount as Job>::HAS_ON_DEAD);
    let options = SyncAccount::options();
    assert_eq!(options.queue, "sync");
    assert_eq!(options.priority, -5);
    assert_eq!(options.attempts, 1000);
    assert!(options.sensitive);
}
