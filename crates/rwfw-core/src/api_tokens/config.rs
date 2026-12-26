//! The `api_tokens:` section.

use serde::Deserialize;

/// The `api_tokens:` section (`docs/API_TOKENS.md`). Every key but `prefix` has a default, and the
/// whole section is optional; a section that does not read is an error, not the defaults.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct ApiTokensConfig {
    /// Off by default: a `Bearer` is then nobody's, and `.tokens()` does nothing.
    pub enabled: bool,
    /// What the app's tokens start with, before a `_`: 2 to 12 of `[a-z0-9]`. Required once on.
    pub prefix: Option<String>,
    /// How long a token lasts when nobody says: 1 to `max_ttl_days`.
    pub ttl_days: u32,
    /// The most a token lasts: 1 to 3650.
    pub max_ttl_days: u32,
    /// The calls of one token in a minute, up to 1000000. `0` counts none: a server of MCP counts
    /// each tool instead.
    pub per_token: u32,
}

impl Default for ApiTokensConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            prefix: None,
            ttl_days: 90,
            max_ttl_days: 365,
            per_token: 120,
        }
    }
}

impl ApiTokensConfig {
    pub(crate) fn check(&self) -> anyhow::Result<()> {
        match &self.prefix {
            None if self.enabled => anyhow::bail!(
                "api_tokens.prefix is missing: what the app's tokens start with, such as `cs`"
            ),
            Some(prefix) if !is_prefix(prefix) => anyhow::bail!(
                "api_tokens.prefix `{prefix}` is invalid: use 2 to 12 lower-case letters or digits"
            ),
            _ => {}
        }
        if !(1..=3650).contains(&self.max_ttl_days) {
            anyhow::bail!("api_tokens.max_ttl_days must be 1 to 3650");
        }
        if !(1..=self.max_ttl_days).contains(&self.ttl_days) {
            anyhow::bail!("api_tokens.ttl_days must be 1 to max_ttl_days");
        }
        if self.per_token > 1_000_000 {
            anyhow::bail!("api_tokens.per_token must be 0 to 1000000");
        }
        Ok(())
    }

    pub(crate) fn prefix(&self) -> &str {
        self.prefix.as_deref().unwrap_or_default()
    }
}

fn is_prefix(prefix: &str) -> bool {
    (2..=12).contains(&prefix.len())
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(prefix: Option<&str>) -> ApiTokensConfig {
        ApiTokensConfig {
            enabled: true,
            prefix: prefix.map(str::to_string),
            ..ApiTokensConfig::default()
        }
    }

    #[test]
    fn the_numbers_and_the_prefix_have_ranges() {
        assert!(ApiTokensConfig::default().check().is_ok());
        assert!(on(Some("cs")).check().is_ok());
        assert!(on(None).check().is_err());
        for bad in ["c", "Cs", "c_s", "c-s", "abcdefghijklm", ""] {
            assert!(on(Some(bad)).check().is_err(), "{bad}");
        }
        for (ttl, max) in [(0, 365), (366, 365), (1, 0), (1, 3651)] {
            let config = ApiTokensConfig {
                ttl_days: ttl,
                max_ttl_days: max,
                ..on(Some("cs"))
            };
            assert!(config.check().is_err(), "{ttl} {max}");
        }
    }
}
