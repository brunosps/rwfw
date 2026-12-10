//! `app.bus()`: what the app's bus delivers, recorded for a test's asserts.

use std::future::Future;
use std::panic::Location;
use std::sync::Arc;
use std::time::Duration;

use crate::bus::{Bus, Message, Tap};

/// How long [`TestBus::wait_for`] waits.
const WAIT: Duration = Duration::from_secs(5);

/// The app's bus in a test ([`TestApp::bus`](super::TestApp::bus)): it records every message
/// the bus delivers from the moment it was asked for, with no limit. It uses the driver of the
/// test's database: on Postgres it records only what committed, on SQLite what was published.
/// Assert on which channels got a message, never on how many: Postgres folds identical
/// messages of a transaction into one, and the memory bus does not.
pub struct TestBus {
    bus: Bus,
    tap: Arc<Tap>,
}

impl std::fmt::Debug for TestBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestBus")
            .field("bus", &self.bus)
            .field("delivered", &self.tap.messages().len())
            .finish()
    }
}

impl TestBus {
    pub(crate) async fn new(bus: Bus) -> Result<Self, String> {
        let tap = bus.tap().await?;
        Ok(Self { bus, tap })
    }

    /// The app's bus itself, to subscribe or publish from the test.
    pub fn app_bus(&self) -> &Bus {
        &self.bus
    }

    /// Every message recorded so far, in the order the bus delivered them.
    pub fn delivered(&self) -> Vec<Message> {
        self.tap.messages()
    }

    /// Wait up to 5 s for a message on `channel`, and return the first one; fails the test
    /// with what did arrive.
    #[track_caller]
    pub fn wait_for<'a>(&'a self, channel: &'a str) -> impl Future<Output = Message> + 'a {
        let caller = Location::caller();
        async move {
            if self.tap.wait_for(channel, WAIT).await
                && let Some(message) = self.first(channel)
            {
                return message;
            }
            panic!(
                "{caller}: no bus message on `{channel}` in {}s; delivered: {}",
                WAIT.as_secs(),
                self.describe()
            );
        }
    }

    /// Fails unless a message on `channel` was recorded. After a request, a message that comes
    /// through Postgres may still be on its way: [`wait_for`](Self::wait_for) or
    /// [`settle`](Self::settle) first.
    #[track_caller]
    pub fn assert_delivered(&self, channel: &str) -> &Self {
        assert!(
            self.first(channel).is_some(),
            "{}: no bus message on `{channel}`; delivered: {}",
            Location::caller(),
            self.describe()
        );
        self
    }

    /// Fails if a message on `channel` was recorded. Call [`settle`](Self::settle) first, so
    /// what committed has arrived.
    #[track_caller]
    pub fn assert_not_delivered(&self, channel: &str) -> &Self {
        let on_channel: Vec<String> = self
            .tap
            .messages()
            .iter()
            .filter(|m| m.channel() == channel)
            .map(describe_one)
            .collect();
        assert!(
            on_channel.is_empty(),
            "{}: {} bus message(s) on `{channel}`: {}",
            Location::caller(),
            on_channel.len(),
            on_channel.join(", ")
        );
        self
    }

    /// Wait until everything committed so far has reached the recorder and the subscriptions:
    /// publish a marker through the app's pool and wait for it (the order is the commit's).
    /// It does not cover what a consumer, such as a handler of SSE, does after it receives.
    /// Fails the test, with the state of the bus, when the bus does not listen within 5 s or
    /// the marker does not come back within 5 s more.
    #[track_caller]
    pub fn settle(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            if let Err(error) = self.bus.settle().await {
                panic!("{caller}: settle: {error}");
            }
        }
    }

    /// A gap to every subscription of the app, as when the bus loses its connection.
    pub async fn gap(&self) {
        self.bus.inject_gap();
    }

    fn first(&self, channel: &str) -> Option<Message> {
        self.tap
            .messages()
            .into_iter()
            .find(|m| m.channel() == channel)
    }

    fn describe(&self) -> String {
        let messages = self.tap.messages();
        if messages.is_empty() {
            return "nothing".into();
        }
        messages
            .iter()
            .map(describe_one)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn describe_one(message: &Message) -> String {
    format!("`{}` ({:?})", message.channel(), message.id())
}
