//! `app.schedule()`: the scheduler's rounds, on the app's clock, by the same code as the
//! worker's loop. The scheduler never runs on its own in a test: the test moves the clock and
//! calls `run_due()`.

use std::future::Future;
use std::panic::Location;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::app::AppState;
use crate::jobs::{Enqueued, JobId};
use crate::schedule::driver::dispatch;
use crate::schedule::scheduler::{Report, Scheduler, start_of};

use super::TestApp;

/// The schedules of a [`TestApp`]: `app.schedule()`. See `docs/TESTING.md`.
pub struct TestSchedule {
    app: TestApp,
    state: AppState,
    scheduler: Arc<Scheduler>,
}

/// What a [`TestSchedule::run_due`] did, schedule by schedule.
#[derive(Debug, Clone)]
pub struct Fired {
    reports: Vec<Report>,
}

impl TestApp {
    /// The app's schedules, to run their due times and assert. Panics when the router did not
    /// come from `RwfwApp::build`.
    #[track_caller]
    pub fn schedule(&self) -> TestSchedule {
        let caller = Location::caller();
        let Some(state) = self.inner.state.clone() else {
            panic!(
                "{caller}: the app has no schedules: its router did not come from RwfwApp::build"
            );
        };
        let scheduler = Scheduler::new(
            state.jobs.clone(),
            state.db.clone(),
            state.jobs.schedules(),
        );
        TestSchedule {
            app: self.clone(),
            state,
            scheduler: Arc::new(scheduler),
        }
    }
}

impl TestSchedule {
    /// Register the rows (always: it changes nothing in a row that is there), then a round of
    /// every schedule that is due on the app's clock. A new row starts at the clock's time, so
    /// a `travel` afterwards makes its times fall due.
    #[track_caller]
    pub fn run_due(&self) -> impl Future<Output = Fired> + '_ {
        let caller = Location::caller();
        async move {
            let reports = self
                .scheduler
                .run_due()
                .await
                .unwrap_or_else(|error| panic!("{caller}: run_due: {error}"));
            Fired { reports }
        }
    }

    /// Move the app's clock to the next time of `name` after its mark: exact, so `Missed::Skip`
    /// and the schedules of seconds are deterministic. Registers the rows first. The time.
    #[track_caller]
    pub fn travel_to_next<'a>(&'a self, name: &'a str) -> impl Future<Output = DateTime<Utc>> + 'a {
        let caller = Location::caller();
        async move {
            let declarations = self.scheduler.declarations();
            let Some(declared) = declarations.get(name) else {
                panic!("{caller}: no schedule `{name}` in this app");
            };
            let _held = self
                .scheduler
                .register(&declarations.all())
                .await
                .unwrap_or_else(|error| panic!("{caller}: travel_to_next: {error}"));
            let db = &self.state.db;
            let names = [name.to_string()];
            let rows = dispatch!(db, rows(db, Some(&names[..])))
                .unwrap_or_else(|error| panic!("{caller}: travel_to_next: {error}"));
            let row = rows
                .first()
                .unwrap_or_else(|| panic!("{caller}: schedule `{name}` has no row"));
            let now = self.app.now();
            let start = start_of(declared, &row.definition, row.defined_at, row.through, now);
            let next = declared
                .when
                .next_after(start)
                .unwrap_or_else(|| panic!("{caller}: schedule `{name}` has no next time"));
            self.app.travel_to(next);
            next
        }
    }

    /// Enqueue `name`'s job now, as `rwfw schedule run`: the overlap is ignored, the type's
    /// unique is not, and the mark does not move.
    #[track_caller]
    pub fn fire<'a>(&'a self, name: &'a str) -> impl Future<Output = Enqueued> + 'a {
        let caller = Location::caller();
        async move {
            let _held = self
                .scheduler
                .register(&self.scheduler.declarations().all())
                .await
                .unwrap_or_else(|error| panic!("{caller}: fire: {error}"));
            crate::schedule::scheduler::run_now(&self.state.jobs, &self.state.db, name)
                .await
                .unwrap_or_else(|error| panic!("{caller}: fire: {error:#}"))
        }
    }

    /// The next `count` times of `name`'s definition after the app's clock, without the
    /// database: it looks at neither the mark nor the pause.
    #[track_caller]
    pub fn upcoming(&self, name: &str, count: usize) -> Vec<DateTime<Utc>> {
        let caller = Location::caller();
        let declarations = self.scheduler.declarations();
        let Some(declared) = declarations.get(name) else {
            panic!("{caller}: no schedule `{name}` in this app");
        };
        let mut times = Vec::with_capacity(count);
        let mut cursor = self.app.now();
        while times.len() < count {
            let Some(next) = declared.when.next_after(cursor) else {
                break;
            };
            times.push(next);
            cursor = next;
        }
        times
    }
}

impl Fired {
    fn report(&self, name: &str) -> Option<&Report> {
        self.reports.iter().find(|report| report.name == name)
    }

    fn summary(&self) -> String {
        if self.reports.is_empty() {
            return "no schedule was due".to_string();
        }
        self.reports
            .iter()
            .map(|report| match &report.error {
                Some(error) => format!("{}: failed: {error}", report.name),
                None => format!("{}: {}", report.name, report.outcome.unwrap_or("nothing")),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// `name` enqueued a job (new, or the one of its key).
    #[track_caller]
    pub fn assert_fired(&self, name: &str) -> &Self {
        let fired = self
            .report(name)
            .is_some_and(|report| !report.fired.is_empty());
        assert!(
            fired,
            "{}: schedule `{name}` did not fire ({})",
            Location::caller(),
            self.summary()
        );
        self
    }

    /// `name` enqueued nothing: not due, skipped, missed, or failed.
    #[track_caller]
    pub fn assert_not_fired(&self, name: &str) -> &Self {
        let fired = self
            .report(name)
            .is_some_and(|report| !report.fired.is_empty());
        assert!(
            !fired,
            "{}: schedule `{name}` fired ({})",
            Location::caller(),
            self.summary()
        );
        self
    }

    /// `name`'s time came while its previous job still waited or ran (`Overlap::Skip`).
    #[track_caller]
    pub fn assert_skipped(&self, name: &str) -> &Self {
        let skipped = self
            .report(name)
            .is_some_and(|report| report.skipped.is_some());
        assert!(
            skipped,
            "{}: schedule `{name}` was not skipped ({})",
            Location::caller(),
            self.summary()
        );
        self
    }

    /// `name`'s previous job waited for a retry and runs now instead of a new one.
    #[track_caller]
    pub fn assert_advanced(&self, name: &str) -> &Self {
        let advanced = self
            .report(name)
            .is_some_and(|report| report.advanced.is_some());
        assert!(
            advanced,
            "{}: schedule `{name}` did not advance its waiting retry ({})",
            Location::caller(),
            self.summary()
        );
        self
    }

    /// No schedule enqueued a job (none was due, or each was skipped or missed).
    #[track_caller]
    pub fn assert_nothing_fired(&self) -> &Self {
        let fired: Vec<&str> = self
            .reports
            .iter()
            .filter(|report| !report.fired.is_empty())
            .map(|report| report.name.as_str())
            .collect();
        assert!(
            fired.is_empty(),
            "{}: schedules fired: {}",
            Location::caller(),
            fired.join(", ")
        );
        self
    }

    /// The times `name` missed in this round (0 when it was not due).
    pub fn missed(&self, name: &str) -> u64 {
        self.report(name).map_or(0, |report| report.missed)
    }

    /// The times `name` enqueued jobs for, oldest first.
    pub fn times(&self, name: &str) -> Vec<DateTime<Utc>> {
        self.report(name)
            .map(|report| report.fired.iter().map(|(at, _)| *at).collect())
            .unwrap_or_default()
    }

    /// The ids of the jobs `name` enqueued or joined, oldest first.
    pub fn jobs(&self, name: &str) -> Vec<JobId> {
        self.report(name)
            .map(|report| {
                report
                    .fired
                    .iter()
                    .filter_map(|(_, enqueued)| enqueued.id())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `name`'s round failed and was rolled back: the job and the mark, as the worker's loop
    /// would, which then tries again after a backoff. The error.
    #[track_caller]
    pub fn assert_failed(&self, name: &str) -> String {
        match self.report(name).and_then(|report| report.error.clone()) {
            Some(error) => error,
            None => panic!(
                "{}: schedule `{name}`'s round did not fail ({})",
                Location::caller(),
                self.summary()
            ),
        }
    }

    /// What `name`'s round gave: `enqueued`, `duplicate`, `overlap`, `advanced`, `missed`…
    pub fn outcome(&self, name: &str) -> Option<&'static str> {
        self.report(name).and_then(|report| report.outcome)
    }
}
