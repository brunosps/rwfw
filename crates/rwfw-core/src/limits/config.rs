//! The `limits:` section, and the flattening of the names of `limits.rates` and
//! `limits.budgets`.
//!
//! The `config` crate splits every key at each `.`, in the environment and in an override; only
//! YAML keeps a quoted key whole. So `"auth.login.ip": {enabled: false}`, `auth: {login: {ip:
//! {enabled: false}}}` and `RWFW__LIMITS__RATES__AUTH__LOGIN__IP__ENABLED=false` arrive as
//! different trees. The reading flattens them back: a node whose keys are all fields is a limit,
//! and the path to it is its name. When the two forms set the same field of the same name, the
//! nested one (the environment's, an override's) wins.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::config::StoreDriver;

/// The fields of a rate limit in `limits.rates.<name>`.
pub(crate) const RATE_FIELDS: [&str; 4] = ["enabled", "limit", "period_secs", "burst"];

/// The fields of a budget in `limits.budgets.<name>`.
pub(crate) const BUDGET_FIELDS: [&str; 15] = [
    "enabled",
    "rate",
    "period_secs",
    "burst",
    "concurrency",
    "lease_secs",
    "circuit_failures",
    "circuit_within_secs",
    "circuit_open_secs",
    "spend_per_day",
    "spend_per_month",
    "tz",
    "reserve_for_secs",
    "default_pause_secs",
    "max_pause_secs",
];

/// Whether `segment` is a field name, which no segment of a limit's name may be.
pub(crate) fn is_field(segment: &str) -> bool {
    RATE_FIELDS.contains(&segment) || BUDGET_FIELDS.contains(&segment)
}

/// The `limits:` section (`docs/LIMITS.md`).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct LimitsConfig {
    /// Where the rate limits count; the budgets are always in the database.
    pub driver: StoreDriver,
    /// The most keys the `memory` driver keeps per limit.
    pub memory_keys: usize,
    /// How many leading bits of an IPv6 address make the key of `ClientIp::key`.
    pub ipv6_prefix: u8,
    /// The numbers of declared rate limits, by name.
    pub rates: BTreeMap<String, RateOverride>,
    /// The numbers of declared budgets, by name.
    pub budgets: BTreeMap<String, BudgetOverride>,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            driver: StoreDriver::Auto,
            memory_keys: 100_000,
            ipv6_prefix: 56,
            rates: BTreeMap::new(),
            budgets: BTreeMap::new(),
        }
    }
}

/// What `limits.rates.<name>` changes in a declared rate limit.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct RateOverride {
    pub enabled: Option<bool>,
    pub limit: Option<u32>,
    pub period_secs: Option<u64>,
    pub burst: Option<u32>,
}

/// What `limits.budgets.<name>` changes in a declared budget.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct BudgetOverride {
    pub enabled: Option<bool>,
    pub rate: Option<u32>,
    pub period_secs: Option<u64>,
    pub burst: Option<u32>,
    pub concurrency: Option<u32>,
    pub lease_secs: Option<u64>,
    pub circuit_failures: Option<u32>,
    pub circuit_within_secs: Option<u64>,
    pub circuit_open_secs: Option<u64>,
    pub spend_per_day: Option<u64>,
    pub spend_per_month: Option<u64>,
    pub tz: Option<String>,
    pub reserve_for_secs: Option<u64>,
    pub default_pause_secs: Option<u64>,
    pub max_pause_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Base {
    driver: StoreDriver,
    memory_keys: usize,
    ipv6_prefix: u8,
}

impl Default for Base {
    fn default() -> Self {
        let defaults = LimitsConfig::default();
        Self {
            driver: defaults.driver,
            memory_keys: defaults.memory_keys,
            ipv6_prefix: defaults.ipv6_prefix,
        }
    }
}

/// Read the `limits` value of the config.
pub(crate) fn read(value: config::Value) -> anyhow::Result<LimitsConfig> {
    let mut table = value
        .into_table()
        .map_err(|error| anyhow::anyhow!("config `limits` is invalid: {error}"))?;
    let rates = table.remove("rates");
    let budgets = table.remove("budgets");
    let base: Base = deserialize(
        config::Value::new(None, config::ValueKind::Table(table)),
        "limits",
    )?;
    if base.memory_keys < 1 {
        anyhow::bail!("limits.memory_keys must be at least 1");
    }
    if !(32..=128).contains(&base.ipv6_prefix) {
        anyhow::bail!("limits.ipv6_prefix must be 32 to 128");
    }
    Ok(LimitsConfig {
        driver: base.driver,
        memory_keys: base.memory_keys,
        ipv6_prefix: base.ipv6_prefix,
        rates: by_name(rates, "limits.rates", &RATE_FIELDS)?,
        budgets: by_name(budgets, "limits.budgets", &BUDGET_FIELDS)?,
    })
}

fn deserialize<T: serde::de::DeserializeOwned>(
    value: config::Value,
    at: &str,
) -> anyhow::Result<T> {
    serde_path_to_error::deserialize(value).map_err(|error| {
        let path = error.path().to_string();
        if path == "." {
            anyhow::anyhow!("config `{at}` is invalid: {}", error.inner())
        } else {
            anyhow::anyhow!("config `{at}` is invalid: `{path}`: {}", error.inner())
        }
    })
}

/// The flattened entries of `limits.rates` or `limits.budgets`.
fn by_name<T: serde::de::DeserializeOwned>(
    value: Option<config::Value>,
    at: &str,
    fields: &[&str],
) -> anyhow::Result<BTreeMap<String, T>> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    if matches!(value.kind, config::ValueKind::Nil) {
        return Ok(BTreeMap::new());
    }
    let mut found: Vec<Found> = Vec::new();
    walk(value, at, "", false, fields, &mut found)?;
    // The quoted form first, then the nested one over it, field by field.
    found.sort_by_key(|entry| !entry.quoted);
    let mut merged: BTreeMap<String, config::Map<String, config::Value>> = BTreeMap::new();
    for entry in found {
        merged.entry(entry.name).or_default().extend(entry.fields);
    }
    merged
        .into_iter()
        .map(|(name, fields)| {
            let value = config::Value::new(None, config::ValueKind::Table(fields));
            let read = deserialize(value, &format!("{at}.{name}"))?;
            Ok((name, read))
        })
        .collect()
}

struct Found {
    name: String,
    quoted: bool,
    fields: config::Map<String, config::Value>,
}

fn walk(
    value: config::Value,
    at: &str,
    path: &str,
    quoted: bool,
    fields: &[&str],
    found: &mut Vec<Found>,
) -> anyhow::Result<()> {
    let where_ = if path.is_empty() {
        at.to_string()
    } else {
        format!("{at}.{path}")
    };
    let table = match value.kind {
        config::ValueKind::Table(table) => table,
        config::ValueKind::Nil if !path.is_empty() => config::Map::new(),
        _ => anyhow::bail!("config `{where_}` is invalid: expected a map"),
    };
    if table.is_empty() {
        if !path.is_empty() {
            found.push(Found {
                name: path.to_string(),
                quoted,
                fields: config::Map::new(),
            });
        }
        return Ok(());
    }
    let field_keys = table
        .keys()
        .filter(|key| fields.contains(&key.as_str()))
        .count();
    if field_keys == table.len() {
        if path.is_empty() {
            anyhow::bail!("config `{where_}` is invalid: expected limits by name, not fields");
        }
        found.push(Found {
            name: path.to_string(),
            quoted,
            fields: table,
        });
        return Ok(());
    }
    if field_keys > 0 {
        anyhow::bail!("{where_}: mixes field names and limit names");
    }
    for (key, child) in table {
        let child_path = if path.is_empty() {
            key.clone()
        } else {
            format!("{path}.{key}")
        };
        walk(
            child,
            at,
            &child_path,
            quoted || key.contains('.'),
            fields,
            found,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(yaml: &str, overrides: &[(&str, &str)]) -> anyhow::Result<LimitsConfig> {
        let mut builder = config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml));
        for (key, value) in overrides {
            builder = builder.set_override(*key, *value).unwrap();
        }
        let config = builder.build().unwrap();
        read(config.get::<config::Value>("limits").unwrap())
    }

    #[test]
    fn the_three_forms_give_the_same_name() {
        let quoted = limits(
            "limits:\n  rates:\n    \"auth.login.ip\": {enabled: false}\n",
            &[],
        )
        .unwrap();
        let nested = limits(
            "limits:\n  rates:\n    auth:\n      login:\n        ip: {enabled: false}\n",
            &[],
        )
        .unwrap();
        let overridden = limits(
            "limits: {}\n",
            &[("limits.rates.auth.login.ip.enabled", "false")],
        )
        .unwrap();
        for config in [quoted, nested, overridden] {
            assert_eq!(config.rates.keys().collect::<Vec<_>>(), ["auth.login.ip"]);
            assert_eq!(config.rates["auth.login.ip"].enabled, Some(false));
        }
    }

    #[test]
    fn the_nested_form_wins_over_the_quoted_one() {
        let config = limits(
            "limits:\n  rates:\n    \"auth.login.ip\": {limit: 50, burst: 5}\n",
            &[("limits.rates.auth.login.ip.limit", "80")],
        )
        .unwrap();
        let rate = &config.rates["auth.login.ip"];
        assert_eq!(rate.limit, Some(80));
        assert_eq!(rate.burst, Some(5));
    }

    #[test]
    fn a_node_that_mixes_fields_and_names_is_refused() {
        let error = limits(
            "limits:\n  rates:\n    auth:\n      limit: 5\n      login: {limit: 3}\n",
            &[],
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "limits.rates.auth: mixes field names and limit names"
        );
    }

    #[test]
    fn an_unknown_field_and_bad_values_are_refused_with_the_name() {
        let error = limits("limits:\n  rates:\n    x: {limit: many}\n", &[]).unwrap_err();
        assert!(error.to_string().contains("limits.rates.x"), "{error}");
        let error = limits("limits:\n  ipv6_prefix: 12\n", &[]).unwrap_err();
        assert_eq!(error.to_string(), "limits.ipv6_prefix must be 32 to 128");
        let error = limits("limits:\n  drivr: memory\n", &[]).unwrap_err();
        assert!(error.to_string().contains("drivr"), "{error}");
    }

    #[test]
    fn budgets_read_their_own_fields() {
        let config = limits(
            "limits:\n  budgets:\n    asaas: {rate: 2000, period_secs: 3600, tz: UTC}\n",
            &[("limits.budgets.asaas.concurrency", "2")],
        )
        .unwrap();
        let budget = &config.budgets["asaas"];
        assert_eq!(budget.rate, Some(2000));
        assert_eq!(budget.concurrency, Some(2));
        assert_eq!(budget.tz.as_deref(), Some("UTC"));
    }
}
