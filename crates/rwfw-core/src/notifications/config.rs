//! The `notifications:` section of the config.

use serde::Deserialize;

/// The `notifications:` section (`docs/NOTIFICATIONS.md`). Every key has a default, and the
/// whole section is optional; a section that does not read is an error, not the defaults.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct NotificationsConfig {
    /// Days a bell's row is kept, read or not: 1 to 3650.
    pub keep_days: u32,
    /// The rows the bell shows: 1 to 50.
    pub bell_items: u32,
    /// The most recipients of one `send_in`: 1 to 5000.
    pub max_recipients: usize,
    /// The channels of the app send outside production and the tests: a staging with a copy of
    /// production's database must say so.
    pub deliver: bool,
    /// The zone of the hours the bell shows, an IANA name (`America/Sao_Paulo`). Absent, the one of
    /// `schedule.timezone`; without it, UTC.
    pub timezone: Option<String>,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            keep_days: 90,
            bell_items: 10,
            max_recipients: 1000,
            deliver: false,
            timezone: None,
        }
    }
}

impl NotificationsConfig {
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        if !(1..=3650).contains(&self.keep_days) {
            anyhow::bail!("notifications.keep_days must be from 1 to 3650");
        }
        if !(1..=50).contains(&self.bell_items) {
            anyhow::bail!("notifications.bell_items must be from 1 to 50");
        }
        if !(1..=5000).contains(&self.max_recipients) {
            anyhow::bail!("notifications.max_recipients must be from 1 to 5000");
        }
        if let Some(name) = &self.timezone
            && crate::schedule::when::zone(name).is_none()
        {
            anyhow::bail!("notifications.timezone `{name}` is not in the tz database");
        }
        Ok(())
    }
}
