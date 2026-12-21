//! `app.streams()`: the presence of R25 in a test. The actor does not start by itself in the
//! harness: the test runs its rounds with [`TestStreams::sweep`], after the `travel` it wants.

use std::panic::Location;

use super::TestApp;

/// The streams of a [`TestApp`]: the rounds of the presence and their asserts.
pub struct TestStreams<'a> {
    app: &'a TestApp,
}

impl TestApp {
    /// The streams of the app: `app.streams().sweep().await`,
    /// `app.streams().assert_online("device:7").await`.
    pub fn streams(&self) -> TestStreams<'_> {
        TestStreams { app: self }
    }
}

impl TestStreams<'_> {
    /// One round of the presence actor now, all of it: the entries, the renewal, the channels
    /// that changed, the departures and the sweep, each with its notices. Panics when it fails.
    #[track_caller]
    pub fn sweep(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            if let Err(error) = self.try_sweep().await {
                panic!("{caller}: the presence round failed: {error}");
            }
        }
    }

    /// [`sweep`](Self::sweep), with its error: the round that fails.
    pub async fn try_sweep(&self) -> Result<(), sea_orm::DbErr> {
        let state = self.app.state();
        state.streams.presence().sweep(&state.db, &state.bus).await
    }

    /// The key is online: a connection keeps it, or one closed within the grace.
    #[track_caller]
    pub fn assert_online<'k>(&'k self, key: &'k str) -> impl Future<Output = ()> + 'k {
        let caller = Location::caller();
        async move {
            assert!(
                self.online(key, false).await,
                "{caller}: {key} is not online"
            );
        }
    }

    /// The key has a connection that is not closing.
    #[track_caller]
    pub fn assert_connected<'k>(&'k self, key: &'k str) -> impl Future<Output = ()> + 'k {
        let caller = Location::caller();
        async move {
            assert!(
                self.online(key, true).await,
                "{caller}: {key} is not connected"
            );
        }
    }

    /// The key is not online.
    #[track_caller]
    pub fn assert_offline<'k>(&'k self, key: &'k str) -> impl Future<Output = ()> + 'k {
        let caller = Location::caller();
        async move {
            assert!(!self.online(key, false).await, "{caller}: {key} is online");
        }
    }

    async fn online(&self, key: &str, connected: bool) -> bool {
        let state = self.app.state();
        let found = if connected {
            state.streams.connected(&state.db, key).await
        } else {
            state.streams.online(&state.db, key).await
        };
        found.unwrap_or_else(|error| panic!("reading the presence of {key}: {error}"))
    }
}
