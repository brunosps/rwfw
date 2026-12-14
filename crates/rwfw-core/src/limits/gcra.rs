//! The generic cell rate algorithm, in microseconds: "N per period P, burst B" gives the
//! interval `T = P/N`, and each key keeps only the theoretical time of its next slot (`tat`).
//!
//! A hit of weight `n` passes if `max(tat, now) + n·T ≤ now + B·T`, and then
//! `tat ← max(tat, now) + n·T`. Refused, the wait is `tat + n·T − B·T − now`. A key with
//! `tat ≤ now` is the same as an absent one. The SQL of the drivers does the same sums.

/// The numbers of one limit, in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Params {
    /// `T`: at least 1 µs.
    pub(crate) interval: i64,
    /// `B`: at least 1.
    pub(crate) burst: i64,
}

impl Params {
    /// `limit` per `period_us`, with `burst`.
    pub(crate) fn new(limit: u32, period_us: i64, burst: u32) -> Self {
        let interval = (period_us as f64 / f64::from(limit.max(1))).round() as i64;
        Self {
            interval: interval.max(1),
            burst: i64::from(burst.max(1)),
        }
    }

    /// The same limit `factor` times larger: the shared key of the unknown clients.
    pub(crate) fn times(self, factor: i64) -> Self {
        Self {
            interval: (self.interval / factor).max(1),
            burst: self.burst.saturating_mul(factor),
        }
    }

    /// `n·T`.
    pub(crate) fn cost(self, n: u32) -> i64 {
        self.interval.saturating_mul(i64::from(n))
    }

    /// `B·T`.
    pub(crate) fn tolerance(self) -> i64 {
        self.interval.saturating_mul(self.burst)
    }
}

/// What a hit decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// It passed; the key's `tat` is now this.
    Allowed { tat: i64 },
    /// It did not; it would pass after this many microseconds.
    Refused { retry_after: i64 },
}

/// A hit of weight `n` on a key whose `tat` is `tat` (`None`: absent).
pub(crate) fn hit(tat: Option<i64>, now: i64, n: u32, params: Params) -> Decision {
    let base = tat.map_or(now, |tat| tat.max(now));
    let next = base.saturating_add(params.cost(n));
    if next <= now.saturating_add(params.tolerance()) {
        Decision::Allowed { tat: next }
    } else {
        Decision::Refused {
            retry_after: retry_after(base, now, n, params),
        }
    }
}

/// The wait of a refused hit: `tat + n·T − B·T − now`, never below zero.
pub(crate) fn retry_after(tat: i64, now: i64, n: u32, params: Params) -> i64 {
    tat.saturating_add(params.cost(n))
        .saturating_sub(params.tolerance())
        .saturating_sub(now)
        .max(0)
}

/// What an undo takes off the key's `tat`: this hit's `n·T`, but only the part still ahead of the
/// clock, so that a late undo never frees the slot of a hit that came after.
pub(crate) fn give_back(taken_tat: i64, now: i64, n: u32, params: Params) -> i64 {
    params.cost(n).min(taken_tat.saturating_sub(now).max(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: i64 = 1_000_000;

    #[test]
    fn a_burst_passes_and_then_one_per_interval() {
        // 6 per minute, burst 3: T = 10 s.
        let params = Params::new(6, 60 * SECOND, 3);
        assert_eq!(params.interval, 10 * SECOND);
        let mut tat = None;
        for _ in 0..3 {
            match hit(tat, 0, 1, params) {
                Decision::Allowed { tat: next } => tat = Some(next),
                refused => panic!("{refused:?}"),
            }
        }
        assert_eq!(
            hit(tat, 0, 1, params),
            Decision::Refused {
                retry_after: 10 * SECOND
            }
        );
        assert!(matches!(
            hit(tat, 10 * SECOND, 1, params),
            Decision::Allowed { .. }
        ));
    }

    #[test]
    fn a_weight_above_the_burst_never_passes() {
        let params = Params::new(10, 60 * SECOND, 5);
        assert!(matches!(hit(None, 0, 6, params), Decision::Refused { .. }));
        assert!(matches!(hit(None, 0, 5, params), Decision::Allowed { .. }));
    }

    #[test]
    fn a_past_tat_is_an_absent_key() {
        let params = Params::new(1, 60 * SECOND, 1);
        assert_eq!(hit(Some(-5), 100, 1, params), hit(None, 100, 1, params));
    }

    #[test]
    fn a_late_undo_gives_back_only_what_is_ahead_of_the_clock() {
        let params = Params::new(1, 60 * SECOND, 1);
        // Taken at 0: tat 60 s. At 50 s, only 10 s are still ahead.
        assert_eq!(give_back(60 * SECOND, 50 * SECOND, 1, params), 10 * SECOND);
        assert_eq!(give_back(60 * SECOND, 0, 1, params), 60 * SECOND);
        assert_eq!(give_back(60 * SECOND, 70 * SECOND, 1, params), 0);
    }

    #[test]
    fn the_unknown_clients_get_thirty_times_the_limit() {
        let params = Params::new(20, 60 * SECOND, 20).times(30);
        assert_eq!(params.burst, 600);
        assert_eq!(params.interval, 100_000);
        // Never below a microsecond.
        assert_eq!(Params::new(1_000_000, SECOND, 1).times(30).interval, 1);
    }
}
