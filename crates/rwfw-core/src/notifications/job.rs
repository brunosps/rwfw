//! The job `notification:<name>`: one per recipient and channel outside the database. It checks
//! the opt-out again and `should_send`, then hands the mail to `state.mail` (R22) or calls the
//! app's channel.

use std::marker::PhantomData;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::channel::NotifyContext;
use super::mail::{MailKind, NotificationMail};
use super::recorder::Ran;
use super::{MAIL, MailTo, Notification, Outcome, Recipient, Skip, prefs};
use crate::jobs::{Failure, Job, JobContext, JobError, JobOptions};
use crate::mail::{Address, Delivery, MailSendError};
use crate::scope::Scope;

const TARGET: &str = "rwfw::notifications";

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

    fn record(&self, ctx: &JobContext, outcome: Outcome) {
        ctx.state().notify.inner.recorder.ran(Ran {
            name: N::NAME,
            delivery: self.delivery,
            recipient: self.to.clone(),
            channel: self.channel.clone(),
            outcome,
        });
    }

    fn skip(&self, ctx: &JobContext, skip: Skip) -> Result<(), JobError> {
        tracing::info!(
            target: TARGET,
            notification = N::NAME,
            channel = %self.channel,
            reason = skip.as_str(),
            delivery = %self.delivery,
            "notification skipped"
        );
        self.record(ctx, Outcome::Skipped(skip));
        Ok(())
    }

    /// The run, without the record of its error.
    async fn deliver(&self, ctx: &JobContext) -> Result<(), JobError> {
        let notification: N =
            serde_json::from_value(self.notification.clone()).map_err(|error| {
                JobError::fatal(anyhow::anyhow!(
                    "notification {}: its value no longer reads: {error}",
                    N::NAME
                ))
            })?;
        let channel = self.channel.as_str();

        // 1. The opt-out again: who turned the channel off after the send does not get it.
        if !N::MANDATORY
            && let Some(user) = self.to.user_id()
        {
            let prefs = prefs::read(
                &ctx.state().db,
                &[user],
                N::NAME,
                N::options().renamed_from,
                &[channel],
            )
            .await?;
            if !prefs.enabled(user, channel) {
                return self.skip(ctx, Skip::OptedOut);
            }
        }

        // 2. The app's last word.
        let notify_ctx = NotifyContext {
            job: ctx,
            delivery: self.delivery,
            recipient: &self.to,
            channel,
        };
        if !notification.should_send(&self.to, &notify_ctx).await? {
            return self.skip(ctx, Skip::ShouldSend);
        }

        // 3. The channel.
        if channel == MAIL {
            self.mail(ctx, &notification).await
        } else {
            self.app_channel(ctx, &notification, &notify_ctx).await
        }
    }

    async fn mail(&self, ctx: &JobContext, notification: &N) -> Result<(), JobError> {
        let address = match self.to.address() {
            // The address fixed at the send, or one without an account: as it is.
            Some(address) => address.clone(),
            None => {
                let Some(user) = self.to.user_id() else {
                    return Err(fatal("a recipient without a user nor an address"));
                };
                let Some(found) = crate::auth::user_address(ctx.db(), user).await? else {
                    return self.skip(ctx, Skip::NoUser);
                };
                let required =
                    ctx.state().email_confirmation() == crate::auth::EmailConfirmation::Required;
                if required && !found.verified {
                    return self.skip(ctx, Skip::Unconfirmed);
                }
                let address = match &found.name {
                    Some(name) => Address::named(name.clone(), &found.email),
                    None => Address::new(&found.email),
                };
                address.map_err(|error| fatal(format!("the user's address: {error}")))?
            }
        };
        let to = MailTo {
            address: address.clone(),
            user: self.to.user_id(),
            locale: self.to.language().map(str::to_string),
        };
        let scope = mail_scope(ctx.scope());
        let state = ctx.state();
        let sent = match notification.to_mail(&to).kind {
            MailKind::Message(mut message) => {
                if let Some((label, path)) = message.action.take() {
                    let Some(path) = crate::flash::local_path(&path) else {
                        return Err(fatal(
                            "invalid_url: the action of the mail is not a path of the app",
                        ));
                    };
                    message.action = Some((label, path));
                }
                let mail = NotificationMail {
                    to: address,
                    notification: N::NAME.to_string(),
                    message,
                    locale: to.locale.clone(),
                };
                state
                    .mail
                    .send_in(ctx.db(), Delivery::new(mail).scope(scope))
                    .await
            }
            MailKind::Mailable(mail) => {
                let mut recipients = mail.recipients();
                recipients.sort();
                recipients.dedup();
                if recipients != [address.email().to_ascii_lowercase()] {
                    return Err(fatal(
                        "recipient_mismatch: the Mailable's envelope must go to to.address() alone",
                    ));
                }
                if N::options().sensitive && !mail.sensitive() {
                    return Err(fatal(
                        "not_sensitive: a sensitive notification needs a sensitive Mailable",
                    ));
                }
                mail.send(&state.mail, ctx.db(), scope).await
            }
        };
        match sent {
            Ok(id) => {
                self.record(ctx, Outcome::Queued(id));
                Ok(())
            }
            Err(
                error @ (MailSendError::NotConfigured
                | MailSendError::Invalid { .. }
                | MailSendError::NoSender(_)
                | MailSendError::Off { .. }),
            ) => Err(JobError::fatal(error)),
            Err(error) => Err(JobError::from(error)),
        }
    }

    async fn app_channel(
        &self,
        ctx: &JobContext,
        notification: &N,
        notify_ctx: &NotifyContext<'_>,
    ) -> Result<(), JobError> {
        let channel = self.channel.as_str();
        // The `via` again, only to find the channel's function: a deploy that took it out ends
        // the job here.
        let via = notification.via(&self.to);
        let Some(route) = via.channels.iter().find(|route| route.name == channel) else {
            return self.skip(ctx, Skip::ViaChanged);
        };
        let Some(entry) = ctx.state().notify.inner.channels.0.get(channel) else {
            return Err(fatal(format!(
                "the channel {channel} is not registered (RwfwApp::notification_channel)"
            )));
        };
        // No transaction of Postgres stays open through the channel's HTTP.
        ctx.db().commit().await?;
        match (route.send)(notification, &self.to, notify_ctx, entry.channel.as_ref()).await {
            Ok(true) => {
                self.record(ctx, Outcome::Sent);
                Ok(())
            }
            Ok(false) => self.skip(ctx, Skip::NoMessage),
            Err(failure) => Err(failure.into_job_error()),
        }
    }
}

/// The scope of the mail: the job's, or the empty one for an `unscoped` notification.
fn mail_scope(scope: &Scope) -> Scope {
    if scope.unscoped_reason().is_some() {
        Scope::new()
    } else {
        scope.clone()
    }
}

fn fatal(reason: impl std::fmt::Display + std::fmt::Debug + Send + Sync + 'static) -> JobError {
    JobError::fatal(anyhow::Error::msg(reason))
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
        let result = self.deliver(&ctx).await;
        if let Err(error) = &result {
            self.record(&ctx, Outcome::Failed(error.to_string()));
        }
        result
    }

    async fn on_dead(self, ctx: JobContext, failure: Failure) -> Result<(), JobError> {
        let _ = ctx;
        tracing::warn!(
            target: TARGET,
            notification = N::NAME,
            channel = %self.channel,
            delivery = %self.delivery,
            reason = failure.reason().as_str(),
            "notification died"
        );
        Ok(())
    }
}
