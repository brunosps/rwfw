//! `app.events()`: the events the app dispatched, recorded with their outcome for a test's
//! asserts.

use std::any::TypeId;
use std::collections::BTreeMap;
use std::future::Future;
use std::panic::Location;

use super::{TestApp, TestJobs};
use crate::app::AppState;
use crate::events::{Event, Record};

/// The events of a [`TestApp`] ([`TestApp::events`]): each `state.dispatch` since the app was
/// built, with its outcome. A dispatch is *undone* when a listener of its own failed, when an
/// outer dispatch rolled back, or when the request's transaction did (Postgres; on SQLite a
/// request has no transaction, so its dispatches stay done). The asserts that count dispatches
/// leave the undone ones out; [`assert_dispatched_undone`](Self::assert_dispatched_undone)
/// looks only at them.
pub struct TestEvents {
    app: TestApp,
    state: AppState,
}

impl std::fmt::Debug for TestEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestEvents")
            .field("dispatched", &self.read(|records| records.len()))
            .finish()
    }
}

impl TestApp {
    /// The events the app dispatched, to assert on. Panics when the router did not come from
    /// `RwfwApp::build`.
    #[track_caller]
    pub fn events(&self) -> TestEvents {
        let Some(state) = self.inner.state.clone() else {
            panic!(
                "{}: the app has no events: its router did not come from RwfwApp::build",
                Location::caller()
            );
        };
        TestEvents {
            app: self.clone(),
            state,
        }
    }
}

impl TestEvents {
    fn read<R>(&self, read: impl FnOnce(&[Record]) -> R) -> R {
        self.state
            .events
            .with(read)
            .expect("rwfw: the harness builds the app with the event recorder on")
    }

    /// Of the records of `E` that are `undone` (or not): how many, and how many pass `check`.
    fn count<E: Event>(&self, undone: bool, check: impl Fn(&E) -> bool) -> (usize, usize) {
        self.read(|records| {
            let of_type = records
                .iter()
                .filter(|record| record.type_id == TypeId::of::<E>() && record.undone == undone);
            let total = of_type.clone().count();
            let matching = of_type
                .filter(|record| record.event.downcast_ref::<E>().is_some_and(&check))
                .count();
            (total, matching)
        })
    }

    /// `2 × tests::Ordered (1 undone), 1 × tests::Plain`, or that nothing was dispatched.
    fn describe(&self) -> String {
        self.read(|records| {
            if records.is_empty() {
                return "nothing was dispatched".to_string();
            }
            let mut by_name: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
            for record in records {
                let entry = by_name.entry(record.name).or_default();
                entry.0 += 1;
                entry.1 += usize::from(record.undone);
            }
            let list: Vec<String> = by_name
                .iter()
                .map(|(name, (total, undone))| {
                    if *undone == 0 {
                        format!("{total} × {name}")
                    } else {
                        format!("{total} × {name} ({undone} undone)")
                    }
                })
                .collect();
            format!("dispatched: {}", list.join(", "))
        })
    }

    /// Fails unless an event of type `E` was dispatched and kept (not undone).
    #[track_caller]
    pub fn assert_dispatched<E: Event>(&self) -> &Self {
        if self.count::<E>(false, |_| true).0 == 0 {
            panic!(
                "{}: no {} was dispatched; {}",
                Location::caller(),
                E::NAME,
                self.describe()
            );
        }
        self
    }

    /// Fails unless an event of type `E` for which `check` holds was dispatched and kept.
    #[track_caller]
    pub fn assert_dispatched_where<E: Event>(&self, check: impl Fn(&E) -> bool) -> &Self {
        let (total, matching) = self.count::<E>(false, check);
        if matching == 0 {
            panic!(
                "{}: no {} that matches was dispatched; {total} of that type were kept; {}",
                Location::caller(),
                E::NAME,
                self.describe()
            );
        }
        self
    }

    /// Fails unless exactly `times` events of type `E` were dispatched and kept.
    #[track_caller]
    pub fn assert_dispatched_times<E: Event>(&self, times: usize) -> &Self {
        let found = self.count::<E>(false, |_| true).0;
        if found != times {
            panic!(
                "{}: {found} {} were dispatched, not {times}; {}",
                Location::caller(),
                E::NAME,
                self.describe()
            );
        }
        self
    }

    /// Fails when an event of type `E` was dispatched and kept.
    #[track_caller]
    pub fn assert_not_dispatched<E: Event>(&self) -> &Self {
        let found = self.count::<E>(false, |_| true).0;
        if found != 0 {
            panic!(
                "{}: {found} {} were dispatched; {}",
                Location::caller(),
                E::NAME,
                self.describe()
            );
        }
        self
    }

    /// Fails when any event was dispatched and kept.
    #[track_caller]
    pub fn assert_nothing_dispatched(&self) -> &Self {
        if self.read(|records| records.iter().any(|record| !record.undone)) {
            panic!(
                "{}: events were dispatched; {}",
                Location::caller(),
                self.describe()
            );
        }
        self
    }

    /// Fails unless an event of type `E` was dispatched and then undone: a listener failed, an
    /// outer dispatch rolled back, or the request's transaction did.
    #[track_caller]
    pub fn assert_dispatched_undone<E: Event>(&self) -> &Self {
        if self.count::<E>(true, |_| true).0 == 0 {
            panic!(
                "{}: no {} was dispatched and undone; {}",
                Location::caller(),
                E::NAME,
                self.describe()
            );
        }
        self
    }

    /// Fails unless the job of the queued listener `name` (`shop.email_customer`) went in, in
    /// any state: its job is `listener:<name>`.
    #[track_caller]
    pub fn assert_listener_queued(&self, name: &str) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        let job = format!("listener:{name}");
        let jobs: TestJobs = self.app.jobs();
        async move { jobs.enqueued_named(caller, &job).await }
    }
}
