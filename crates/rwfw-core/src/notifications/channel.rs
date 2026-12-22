//! The channels of the app: a type with `impl Channel`, registered with
//! `RwfwApp::notification_channel`, and the notifications that go to it with `impl To<C>`.

use std::any::Any;
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{Notification, Recipient};
use crate::app::AppState;
use crate::jobs::{JobContext, MissingService};
use crate::scope::ScopedDb;

/// A channel of the app: push, the team's Slack. The worker calls [`send`](Self::send) once
/// per recipient, after the opt-out and `should_send`, with the job's transaction closed.
///
/// It delivers at least once: a `send` that worked and a job that then failed to finish sends
/// again. Pass [`NotifyContext::idempotency_key`] to the provider when it takes one.
pub trait Channel: Send + Sync + 'static {
    /// `[a-z0-9_]`; neither `database` nor `mail`.
    const NAME: &'static str;
    type Message: Send;

    fn send(
        &self,
        ctx: &NotifyContext<'_>,
        to: &Recipient,
        message: Self::Message,
    ) -> impl Future<Output = Result<(), NotifyFailure>> + Send;
}

/// What a notification sends through the channel `C`: `None` skips this recipient.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not go to the channel `{C}`",
    label = "`.to::<{C}>()` needs `impl To<{C}> for {Self}`"
)]
pub trait To<C: Channel> {
    fn to(&self, to: &Recipient) -> Option<C::Message>;
}

type SendFuture<'a> = Pin<Box<dyn Future<Output = Result<bool, NotifyFailure>> + Send + 'a>>;

/// `To<C>::to` and `C::send` of one notification type: `Ok(false)` when `to` gave nothing.
pub(crate) type SendFn<N> = for<'a> fn(
    &'a N,
    &'a Recipient,
    &'a NotifyContext<'a>,
    &'a (dyn Any + Send + Sync),
) -> SendFuture<'a>;

/// A channel of the app in a `Via`: its name and how to send to it.
pub(crate) struct Route<N: ?Sized> {
    pub(crate) name: &'static str,
    pub(crate) send: SendFn<N>,
}

impl<N: Notification> Route<N> {
    pub(crate) fn of<C: Channel>() -> Self
    where
        N: To<C>,
    {
        Self {
            name: C::NAME,
            send: send_erased::<N, C>,
        }
    }
}

fn send_erased<'a, N, C>(
    notification: &'a N,
    to: &'a Recipient,
    ctx: &'a NotifyContext<'a>,
    channel: &'a (dyn Any + Send + Sync),
) -> SendFuture<'a>
where
    N: Notification + To<C>,
    C: Channel,
{
    Box::pin(async move {
        let Some(channel) = channel.downcast_ref::<C>() else {
            return Err(NotifyFailure::fatal(anyhow::anyhow!(
                "the channel {} is registered with another type",
                C::NAME
            )));
        };
        let Some(message) = <N as To<C>>::to(notification, to) else {
            return Ok(false);
        };
        channel.send(ctx, to, message).await?;
        Ok(true)
    })
}

/// The channels the app registered, by name.
#[derive(Clone, Default)]
pub(crate) struct Channels(pub(crate) Arc<std::collections::HashMap<&'static str, ChannelEntry>>);

#[derive(Clone)]
pub(crate) struct ChannelEntry {
    pub(crate) type_name: &'static str,
    pub(crate) channel: Arc<dyn Any + Send + Sync>,
}

/// A channel as `RwfwApp::notification_channel` keeps it, before the boot checks it.
pub(crate) struct Registered {
    pub(crate) name: &'static str,
    pub(crate) type_name: &'static str,
    pub(crate) channel: Arc<dyn Any + Send + Sync>,
}

impl Registered {
    pub(crate) fn of<C: Channel>(channel: C) -> Self {
        Self {
            name: C::NAME,
            type_name: std::any::type_name::<C>(),
            channel: Arc::new(channel),
        }
    }
}

impl Channels {
    /// The channels the app registered, checked: the name, the repeats, and outside production
    /// and the tests, `notifications.deliver`.
    pub(crate) fn build(
        registered: Vec<Registered>,
        app: &crate::config::AppConfig,
        config: &super::NotificationsConfig,
    ) -> anyhow::Result<Self> {
        let tests = app.is_test_harness() || app.is_test();
        Self::build_with(registered, &app.env(), tests, config.deliver)
    }

    fn build_with(
        registered: Vec<Registered>,
        env: &str,
        tests: bool,
        deliver: bool,
    ) -> anyhow::Result<Self> {
        let mut map = std::collections::HashMap::new();
        for entry in registered {
            let name = entry.name;
            let valid = !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if !valid {
                anyhow::bail!(
                    "notification channel `{name}` ({}): a channel's name is lower-case letters, \
                     digits and `_`, 1 to 64 bytes",
                    entry.type_name
                );
            }
            if name == super::DATABASE || name == super::MAIL {
                anyhow::bail!(
                    "notification channel `{name}` ({}): `database` and `mail` are the \
                     framework's channels",
                    entry.type_name
                );
            }
            if let Some(other) = map.get(name).map(|other: &ChannelEntry| other.type_name) {
                anyhow::bail!(
                    "notification channel `{name}` is registered twice ({other}, {})",
                    entry.type_name
                );
            }
            map.insert(
                name,
                ChannelEntry {
                    type_name: entry.type_name,
                    channel: entry.channel,
                },
            );
        }
        if !map.is_empty() && env != "production" && !tests && !deliver {
            let mut names: Vec<&str> = map.keys().copied().collect();
            names.sort();
            anyhow::bail!(
                "notifications: the environment {env} sends through the channel {}; set \
                 notifications.deliver: true to mean it",
                names.join(", ")
            );
        }
        Ok(Self(Arc::new(map)))
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.0.keys().copied()
    }
}

/// What the worker gives a channel and `should_send`.
pub struct NotifyContext<'a> {
    pub(crate) job: &'a JobContext,
    pub(crate) delivery: Uuid,
    pub(crate) recipient: &'a Recipient,
    pub(crate) channel: &'a str,
}

impl NotifyContext<'_> {
    /// The job's connection, with the scope of the sender.
    pub fn db(&self) -> &ScopedDb {
        self.job.db()
    }

    pub fn state(&self) -> &AppState {
        self.job.state()
    }

    /// A service the app gave with `RwfwApp::provide`.
    pub fn get<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, MissingService> {
        self.job.get::<T>()
    }

    /// The id of the delivery: one `send_in`, the same in its rows and jobs.
    pub fn delivery(&self) -> Uuid {
        self.delivery
    }

    /// The channel this job sends through.
    pub fn channel(&self) -> &str {
        self.channel
    }

    pub fn attempt(&self) -> u32 {
        self.job.attempt()
    }

    pub fn is_last_attempt(&self) -> bool {
        self.job.is_last_attempt()
    }

    /// `{delivery}:{recipient}:{channel}`, the same in every attempt: for the provider's
    /// idempotency header. The recipient is the user's id, or a hash of the address.
    pub fn idempotency_key(&self) -> String {
        idempotency_key(self.delivery, self.recipient, self.channel)
    }
}

pub(crate) fn idempotency_key(delivery: Uuid, recipient: &Recipient, channel: &str) -> String {
    let who = match recipient.user_id() {
        Some(user) => user.to_string(),
        None => {
            let email = recipient
                .address()
                .map(|address| address.email().to_ascii_lowercase())
                .unwrap_or_default();
            let digest = Sha256::digest(email.as_bytes());
            digest[..8]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        }
    };
    format!("{delivery}:{who}:{channel}")
}

/// Why a channel did not send. `?` keeps the error's chain: a budget refused with `?` waits
/// without spending an attempt, as in the mail.
pub struct NotifyFailure {
    pub(crate) error: anyhow::Error,
    pub(crate) kind: FailureKind,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum FailureKind {
    Retry,
    RetryIn(Duration),
    Fatal,
}

impl NotifyFailure {
    /// Dead now, without another attempt.
    pub fn fatal(error: impl Into<anyhow::Error>) -> Self {
        Self {
            error: error.into(),
            kind: FailureKind::Fatal,
        }
    }

    /// Again after `delay`, not the backoff: for a `Retry-After`. It spends an attempt.
    pub fn retry_in(delay: Duration, error: impl Into<anyhow::Error>) -> Self {
        Self {
            error: error.into(),
            kind: FailureKind::RetryIn(delay),
        }
    }
}

impl NotifyFailure {
    pub(crate) fn into_job_error(self) -> crate::jobs::JobError {
        use crate::jobs::JobError;
        match self.kind {
            // `from` keeps the chain: a budget refused is a wait, not an attempt.
            FailureKind::Retry => JobError::from(self.error),
            FailureKind::RetryIn(delay) => JobError::retry_in(delay, self.error),
            FailureKind::Fatal => JobError::fatal(self.error),
        }
    }
}

impl<E: Into<anyhow::Error>> From<E> for NotifyFailure {
    fn from(error: E) -> Self {
        Self {
            error: error.into(),
            kind: FailureKind::Retry,
        }
    }
}

impl fmt::Debug for NotifyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NotifyFailure::{:?}({:?})", self.kind, self.error)
    }
}

impl fmt::Display for NotifyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}", self.error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Push;

    impl Channel for Push {
        const NAME: &'static str = "push";
        type Message = String;

        async fn send(
            &self,
            _ctx: &NotifyContext<'_>,
            _to: &Recipient,
            _message: String,
        ) -> Result<(), NotifyFailure> {
            Ok(())
        }
    }

    /// A channel by its name alone: the boot checks the name before it calls anything.
    fn named(name: &'static str) -> Registered {
        Registered {
            name,
            type_name: "tests::Named",
            channel: Arc::new(()),
        }
    }

    fn refusal(registered: Vec<Registered>, env: &str, tests: bool, deliver: bool) -> String {
        match Channels::build_with(registered, env, tests, deliver) {
            Ok(_) => panic!("the boot took the channels"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn outside_production_and_the_tests_a_channel_needs_deliver() {
        let error = refusal(vec![Registered::of(Push)], "staging", false, false);
        assert_eq!(
            error,
            "notifications: the environment staging sends through the channel push; set \
             notifications.deliver: true to mean it"
        );
        for (env, tests, deliver) in [
            ("production", false, false),
            ("development", true, false),
            ("staging", false, true),
        ] {
            let channels = Channels::build_with(vec![Registered::of(Push)], env, tests, deliver)
                .unwrap_or_else(|error| panic!("{env}: {error}"));
            assert!(channels.has("push"));
        }
        // Without a channel of the app, nothing to mean.
        assert!(Channels::build_with(Vec::new(), "staging", false, false).is_ok());
    }

    #[test]
    fn the_names_of_the_channels_are_checked() {
        for name in ["database", "mail"] {
            let error = refusal(vec![named(name)], "production", false, false);
            assert!(error.contains("the framework's channels"), "{error}");
        }
        for name in ["", "Push", "push-mobile", "push.mobile"] {
            let error = refusal(vec![named(name)], "production", false, false);
            assert!(error.contains("lower-case letters"), "{name}: {error}");
        }
        let long: &'static str = Box::leak("p".repeat(65).into_boxed_str());
        let error = refusal(vec![named(long)], "production", false, false);
        assert!(error.contains("1 to 64 bytes"), "{error}");
        let error = refusal(
            vec![Registered::of(Push), named("push")],
            "production",
            false,
            false,
        );
        assert!(error.contains("registered twice"), "{error}");
    }
}
