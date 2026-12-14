//! `app.budgets()`: the state of a budget, a pause by hand, and the budgets themselves to
//! acquire from a test. See `docs/TESTING.md`.

use std::future::Future;
use std::panic::Location;
use std::time::Duration;

use crate::app::AppState;
use crate::budget::{Budget, BudgetState, Budgets};

use super::TestApp;

/// The outbound budgets of a [`TestApp`]: `app.budgets()`.
pub struct TestBudgets {
    state: AppState,
}

impl TestApp {
    /// The app's budgets. Panics when the router did not come from `RwfwApp::build`.
    #[track_caller]
    pub fn budgets(&self) -> TestBudgets {
        let caller = Location::caller();
        let Some(state) = self.inner.state.clone() else {
            panic!("{caller}: the app has no budgets: its router did not come from RwfwApp::build");
        };
        TestBudgets { state }
    }
}

impl TestBudgets {
    /// The budget `name`, to acquire from the test as the app would.
    pub fn get(&self, name: &str) -> Budget {
        self.state.budgets.get(name)
    }

    /// `state.budgets`, for `acquire_all`.
    pub fn all(&self) -> Budgets {
        self.state.budgets.clone()
    }

    /// The pause, the failures, the slots held and the spend of the current period of `name`,
    /// once what the budgets do in the background ended (a dropped permit, an acquire dropped
    /// part-way give back in a task of their own).
    pub async fn show(&self, name: &str) -> BudgetState {
        self.show_partition(name, "").await
    }

    /// [`show`](Self::show) of one partition.
    pub async fn show_partition(&self, name: &str, partition: &str) -> BudgetState {
        self.idle().await;
        self.state
            .budgets
            .show(name, partition)
            .await
            .unwrap_or_else(|error| panic!("budget `{name}`: {error}"))
    }

    /// Wait (in real time, up to 10 s) for the budgets' background tasks to end.
    pub async fn idle(&self) {
        for _ in 0..1000 {
            if self.state.budgets.idle() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the budgets' background tasks did not end in 10 s");
    }

    /// Pause `name` for `pause`, as the provider's `Retry-After` would.
    pub async fn pause(&self, name: &str, pause: Duration) {
        self.state
            .budgets
            .pause_for(name, pause)
            .await
            .unwrap_or_else(|error| panic!("budget `{name}`: {error}"));
    }

    /// Charge the expired reservations at their estimate, as `maintain` does.
    pub async fn charge_expired(&self) {
        self.state
            .budgets
            .charge_expired()
            .await
            .unwrap_or_else(|error| panic!("budgets: {error}"));
    }

    /// Fails unless `name` is paused now.
    #[track_caller]
    pub fn assert_paused<'a>(&'a self, name: &'a str) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            if self.show(name).await.paused_until.is_none() {
                panic!("{caller}: budget `{name}` is not paused");
            }
        }
    }

    /// Fails if `name` is paused now.
    #[track_caller]
    pub fn assert_not_paused<'a>(&'a self, name: &'a str) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        async move {
            if let Some(until) = self.show(name).await.paused_until {
                panic!("{caller}: budget `{name}` is paused until {until}");
            }
        }
    }
}
