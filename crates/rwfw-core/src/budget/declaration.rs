//! A budget as declared: `l.budget("asaas").rate(1000, 1.hours()).concurrency(4)`.

use std::time::Duration;

/// The period of a spend limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendPeriod {
    Day,
    Month,
}

/// One outbound budget, as declared in `Module::limits` or `RwfwApp::limits`. Each control is
/// optional; a budget with none is refused at the boot.
#[derive(Debug, Clone)]
pub struct BudgetDeclaration {
    pub(crate) name: String,
    pub(crate) module: String,
    pub(crate) rate: Option<(u32, Duration)>,
    pub(crate) burst: Option<u32>,
    pub(crate) default_pause: Duration,
    pub(crate) max_pause: Duration,
    pub(crate) circuit: Option<(u32, Duration, Duration)>,
    pub(crate) concurrency: Option<u32>,
    pub(crate) lease: Duration,
    pub(crate) spend: Option<(SpendPeriod, u64)>,
    pub(crate) tz: Option<String>,
    pub(crate) reserve_for: Duration,
}

impl BudgetDeclaration {
    pub(crate) fn new(name: &str, module: &str) -> Self {
        Self {
            name: name.to_string(),
            module: module.to_string(),
            rate: None,
            burst: None,
            default_pause: Duration::from_secs(60),
            max_pause: Duration::from_secs(15 * 60),
            circuit: None,
            concurrency: None,
            lease: Duration::from_secs(120),
            spend: None,
            tz: None,
            reserve_for: Duration::from_secs(3600),
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn module(&self) -> &str {
        &self.module
    }

    /// At most `n` calls per `period` between all instances (GCRA), with a burst of 1 unless
    /// `.burst(..)` says more: the calls are spaced.
    pub fn rate(&mut self, n: u32, period: Duration) -> &mut Self {
        self.rate = Some((n, period));
        self
    }

    /// How many calls of the rate may go at once.
    pub fn burst(&mut self, burst: u32) -> &mut Self {
        self.burst = Some(burst);
        self
    }

    /// The pause of a 429 without `Retry-After` (60 s by default).
    pub fn default_pause(&mut self, pause: Duration) -> &mut Self {
        self.default_pause = pause;
        self
    }

    /// The longest pause a `Retry-After` gets (15 min by default).
    pub fn max_pause(&mut self, pause: Duration) -> &mut Self {
        self.max_pause = pause;
        self
    }

    /// `failures` failures in a row within `within` pause the budget for `open_for`; then one
    /// call, the probe, decides whether it closes.
    pub fn circuit(&mut self, failures: u32, within: Duration, open_for: Duration) -> &mut Self {
        self.circuit = Some((failures, within, open_for));
        self
    }

    /// At most `n` permits at once between all instances.
    pub fn concurrency(&mut self, n: u32) -> &mut Self {
        self.concurrency = Some(n);
        self
    }

    /// How long a concurrency slot lives without its renewal (2 min by default): longer than
    /// the HTTP client's timeout.
    pub fn lease(&mut self, lease: Duration) -> &mut Self {
        self.lease = lease;
        self
    }

    /// A spend limit per day of the budget's time zone, in the app's units.
    pub fn spend_per_day(&mut self, cap: u64) -> &mut Self {
        self.spend = Some((SpendPeriod::Day, cap));
        self
    }

    /// A spend limit per month of the budget's time zone, in the app's units.
    pub fn spend_per_month(&mut self, cap: u64) -> &mut Self {
        self.spend = Some((SpendPeriod::Month, cap));
        self
    }

    /// The IANA time zone of the spend limit's day or month: `America/Sao_Paulo`, or `UTC`.
    pub fn tz(&mut self, zone: &str) -> &mut Self {
        self.tz = Some(zone.to_string());
        self
    }

    /// How long a reservation of the spend limit lives before it is charged at its estimate
    /// (1 h by default).
    pub fn reserve_for(&mut self, duration: Duration) -> &mut Self {
        self.reserve_for = duration;
        self
    }
}
