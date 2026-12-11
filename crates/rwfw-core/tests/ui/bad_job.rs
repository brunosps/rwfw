#[allow(unused_imports)]
use rwfw_core::jobs::{Job, JobContext, JobError, job};
use serde::{Deserialize, Serialize};

macro_rules! args {
    ($($name:ident),*) => {
        $(
            #[derive(Serialize, Deserialize)]
            struct $name {
                account_id: i64,
            }
        )*
    };
}

args!(NoName, BadName, BadQueue, UnknownKey, BadDuration, DebounceAndUnique, DebounceNoKey);
args!(ThrottleNoKey, AfterDeadAlone, RwfwPrefix, LongTimeout, MaxWaitShort, NoRun);

#[job(queue = "mail")]
impl Job for NoName {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "Billing.Send")]
impl Job for BadName {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send", queue = "Mail Box")]
impl Job for BadQueue {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send", retries = 3)]
impl Job for UnknownKey {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send", backoff = "15 seconds")]
impl Job for BadDuration {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send", unique = "pending", debounce = "1m", key = "{account_id}")]
impl Job for DebounceAndUnique {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send", debounce = "1m")]
impl Job for DebounceNoKey {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send", throttle = "1m")]
impl Job for ThrottleNoKey {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send", after_dead = "1h")]
impl Job for AfterDeadAlone {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "rwfw.send")]
impl Job for RwfwPrefix {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send", timeout = "2d")]
impl Job for LongTimeout {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send", debounce = "1m", max_wait = "30s", key = "{account_id}")]
impl Job for MaxWaitShort {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
}

#[job(name = "billing.send")]
impl Job for NoRun {}

fn main() {}
