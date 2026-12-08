//! The current time, which a test can move.
//!
//! Code reads the time with [`now()`]. Outside a test it is the system time. A test app built
//! with [`crate::testing`] has its own [`Clock`]: the app captures the clock current when it
//! is built ([`AppState::clock`](crate::app::AppState::clock)), and a layer runs every request
//! inside it, so `travel` in one test never moves the time another test sees.
//!
//! The clock does not reach `chrono::Utc::now()` called directly, `NOW()` in SQL, code that
//! measures with `Instant`, or a task spawned without the clock: such a task can carry it with
//! [`Clock::scope`].

use std::future::Future;
use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use chrono::{DateTime, Duration, Utc};

tokio::task_local! {
    static CURRENT: Clock;
}

/// The current time: the clock of the running scope, or the system time outside one.
pub fn now() -> DateTime<Utc> {
    CURRENT.try_with(Clock::now).unwrap_or_else(|_| Utc::now())
}

/// A source of the current time: the system clock, or a test clock that can travel and
/// freeze. Clones share the same time.
#[derive(Clone, Default)]
pub struct Clock {
    control: Option<Arc<Mutex<Control>>>,
}

#[derive(Default)]
struct Control {
    /// Added to the system time while the clock runs.
    offset: Duration,
    /// The time the clock stopped at, after `freeze`.
    frozen: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.control {
            None => f.write_str("Clock::system"),
            Some(_) => write!(f, "Clock::controlled({})", self.now()),
        }
    }
}

impl Clock {
    /// The system clock. `travel` and `freeze` panic on it.
    pub fn system() -> Self {
        Self::default()
    }

    /// A clock that starts at the system time and runs with it until it travels or freezes.
    pub fn controlled() -> Self {
        Self {
            control: Some(Arc::default()),
        }
    }

    /// The clock of the running scope, or the system clock outside one.
    pub fn current() -> Self {
        CURRENT.try_with(Clone::clone).unwrap_or_default()
    }

    /// Whether this clock can travel and freeze.
    pub fn is_controlled(&self) -> bool {
        self.control.is_some()
    }

    /// The time on this clock.
    pub fn now(&self) -> DateTime<Utc> {
        match &self.control {
            None => Utc::now(),
            Some(control) => {
                let control = control.lock().unwrap_or_else(|e| e.into_inner());
                control
                    .frozen
                    .unwrap_or_else(|| Utc::now() + control.offset)
            }
        }
    }

    /// Run `future` with this clock as the current one: [`now()`] inside it reads this clock.
    pub async fn scope<F: Future>(self, future: F) -> F::Output {
        CURRENT.scope(self, future).await
    }

    /// Run `f` with this clock as the current one, for code that is not async.
    pub fn sync_scope<R>(self, f: impl FnOnce() -> R) -> R {
        CURRENT.sync_scope(self, f)
    }

    /// Move the clock by `by`; a negative duration moves it back. A frozen clock stays frozen
    /// at the new time.
    #[track_caller]
    pub fn travel(&self, by: Duration) {
        let mut control = self.control();
        match control.frozen.as_mut() {
            Some(frozen) => *frozen += by,
            None => control.offset += by,
        }
    }

    /// Move the clock to `at`. A frozen clock stays frozen there.
    #[track_caller]
    pub fn travel_to(&self, at: DateTime<Utc>) {
        let mut control = self.control();
        match control.frozen.as_mut() {
            Some(frozen) => *frozen = at,
            None => control.offset = at - Utc::now(),
        }
    }

    /// Stop the clock at its current time.
    #[track_caller]
    pub fn freeze(&self) {
        let now = self.now();
        self.control().frozen = Some(now);
    }

    /// Back to the system time, running.
    #[track_caller]
    pub fn travel_back(&self) {
        let mut control = self.control();
        control.offset = Duration::zero();
        control.frozen = None;
    }

    #[track_caller]
    fn control(&self) -> std::sync::MutexGuard<'_, Control> {
        self.control
            .as_ref()
            .expect("the system clock cannot travel or freeze; use Clock::controlled()")
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}

/// Layer: run the request inside the app's clock.
pub(crate) async fn clock_middleware(
    State(clock): State<Clock>,
    request: Request,
    next: Next,
) -> Response {
    clock.scope(next.run(request)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
        (a - b).num_milliseconds().abs() < 1_000
    }

    #[test]
    fn outside_a_scope_now_is_the_system_time() {
        assert!(close(now(), Utc::now()));
        assert!(!Clock::current().is_controlled());
    }

    #[test]
    fn travel_moves_and_travel_back_returns() {
        let clock = Clock::controlled();
        clock.travel(Duration::hours(25));
        assert!(close(clock.now(), Utc::now() + Duration::hours(25)));
        clock.travel(Duration::hours(-1));
        assert!(close(clock.now(), Utc::now() + Duration::hours(24)));
        clock.travel_back();
        assert!(close(clock.now(), Utc::now()));
    }

    #[test]
    fn travel_to_and_freeze() {
        let clock = Clock::controlled();
        let at = DateTime::parse_from_rfc3339("2030-01-02T03:04:05Z")
            .unwrap()
            .with_timezone(&Utc);
        clock.travel_to(at);
        assert!(close(clock.now(), at));

        clock.freeze();
        let frozen = clock.now();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(clock.now(), frozen);

        clock.travel(Duration::minutes(5));
        assert_eq!(clock.now(), frozen + Duration::minutes(5));
        clock.travel_to(at);
        assert_eq!(clock.now(), at);
    }

    #[test]
    #[should_panic(expected = "the system clock cannot travel")]
    fn the_system_clock_does_not_travel() {
        Clock::system().travel(Duration::hours(1));
    }

    #[tokio::test]
    async fn now_reads_the_clock_of_the_scope() {
        let clock = Clock::controlled();
        clock.travel(Duration::days(3));
        let inside = clock.clone().scope(async { now() }).await;
        assert!(close(inside, Utc::now() + Duration::days(3)));
        assert!(close(now(), Utc::now()));
    }

    #[tokio::test]
    async fn two_scopes_at_once_do_not_see_each_other() {
        let ahead = Clock::controlled();
        ahead.travel(Duration::days(10));
        let behind = Clock::controlled();
        behind.travel(Duration::days(-10));

        let (a, b) = tokio::join!(
            ahead.scope(async {
                tokio::task::yield_now().await;
                now()
            }),
            behind.scope(async {
                tokio::task::yield_now().await;
                now()
            }),
        );
        assert!(close(a, Utc::now() + Duration::days(10)));
        assert!(close(b, Utc::now() - Duration::days(10)));
    }
}
