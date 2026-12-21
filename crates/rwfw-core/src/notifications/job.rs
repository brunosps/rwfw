//! The job `notification:<name>`: one per recipient and channel outside the database.

use std::marker::PhantomData;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Notification, Recipient};
use crate::jobs::{Failure, Job, JobContext, JobError, JobOptions};

/// The job of a notification for one recipient and one channel: `#[notification]` registers
/// it. The value goes as it was encoded by `send_in`, once for every job of the delivery.
#[derive(Serialize, Deserialize)]
#[serde(bound = "")]
pub struct NotificationJob<N> {
    pub(crate) notification: serde_json::Value,
    pub(crate) to: Recipient,
    pub(crate) channel: String,
    pub(crate) delivery: Uuid,
    #[serde(skip)]
    pub(crate) _type: PhantomData<fn() -> N>,
}

impl<N: Notification> NotificationJob<N> {
    pub(crate) fn new(
        notification: serde_json::Value,
        to: Recipient,
        channel: &str,
        delivery: Uuid,
    ) -> Self {
        Self {
            notification,
            to,
            channel: channel.to_string(),
            delivery,
            _type: PhantomData,
        }
    }
}

impl<N: Notification> Job for NotificationJob<N> {
    const NAME: &'static str = N::JOB_NAME;
    const WHEN: Option<fn(&crate::config::AppConfig) -> bool> = N::WHEN;

    fn options() -> JobOptions {
        let options = N::options();
        let mut job = JobOptions::default()
            .queue(options.queue)
            .attempts(options.attempts);
        if let Some(backoff) = options.backoff {
            job = job.backoff(backoff);
        }
        if let Some(timeout) = options.timeout {
            job = job.timeout(timeout);
        }
        if options.sensitive {
            job = job.sensitive();
        }
        if let Some(reason) = options.unscoped {
            job = job.unscoped(reason);
        }
        job
    }

    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        let _ = ctx;
        Err(JobError::fatal(anyhow::anyhow!(
            "notification {}: the channel {} is not sent yet",
            N::NAME,
            self.channel
        )))
    }

    async fn on_dead(self, ctx: JobContext, failure: Failure) -> Result<(), JobError> {
        let _ = ctx;
        tracing::warn!(
            target: "rwfw::notifications",
            notification = N::NAME,
            channel = %self.channel,
            delivery = %self.delivery,
            reason = failure.reason().as_str(),
            "notification died"
        );
        Ok(())
    }
}
