//! `channel!("shop.orders.{id}", id = order.id)`: the name to publish on, checked.

use std::collections::BTreeMap;
use std::fmt;

use super::channels::{ChannelPattern, ValueProblem, encode};

/// A channel's name made by `channel!`, its values encoded: what `Message::new` and
/// `streams::Data` take. [`ChannelName::unchecked`] takes any text, for the rare name no
/// declaration covers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChannelName(String);

impl ChannelName {
    /// A name as written, with no check: a data stream that reads it from the client lets it
    /// listen to any channel, so prefer `channel!`.
    pub fn unchecked(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChannelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ChannelName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<ChannelName> for String {
    fn from(name: ChannelName) -> Self {
        name.0
    }
}

/// Why `channel!` could not make a name: a value that is empty or too long, or a name over the
/// bus's 200 bytes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChannelError {
    #[error("channel `{pattern}`: parameter `{param}` {problem}")]
    Value {
        pattern: String,
        param: String,
        problem: String,
    },
    #[error("channel `{pattern}`: the name is over 200 bytes")]
    TooLong { pattern: String },
    #[error("channel `{pattern}`: {problem}")]
    Pattern { pattern: String, problem: String },
}

impl From<ChannelError> for crate::error::AppError {
    fn from(error: ChannelError) -> Self {
        crate::error::AppError::Internal(anyhow::Error::new(error))
    }
}

impl From<ChannelError> for crate::bus::BusError {
    fn from(error: ChannelError) -> Self {
        crate::bus::BusError::InvalidChannel(error.to_string())
    }
}

/// One `channel!`, or one `broadcast` of a `#[derive(Event)]`, in the program: its pattern and
/// where it is. The check at boot reads every one linked into the binary.
#[derive(Debug)]
pub struct ChannelUse {
    pub pattern: &'static str,
    pub file: &'static str,
    pub line: u32,
    /// The event whose `broadcast` this is; `None` for a `channel!`.
    pub owner: Option<&'static str>,
}

impl ChannelUse {
    pub const fn new(pattern: &'static str, file: &'static str, line: u32) -> Self {
        Self {
            pattern,
            file,
            line,
            owner: None,
        }
    }

    /// A `broadcast` of the event `owner`.
    pub const fn event(
        pattern: &'static str,
        owner: &'static str,
        file: &'static str,
        line: u32,
    ) -> Self {
        Self {
            pattern,
            file,
            line,
            owner: Some(owner),
        }
    }
}

inventory::collect!(ChannelUse);

/// Every `channel!` linked into the binary.
pub fn channel_uses() -> impl Iterator<Item = &'static ChannelUse> {
    inventory::iter::<ChannelUse>.into_iter()
}

/// The name of `pattern` with `values`: what `channel!` expands to. The macro has already
/// checked the pattern and the parameters' names.
#[doc(hidden)]
pub fn __channel(
    pattern: &str,
    values: &[(&str, &dyn fmt::Display)],
) -> Result<ChannelName, ChannelError> {
    let parsed = ChannelPattern::parse(pattern).map_err(|problem| ChannelError::Pattern {
        pattern: pattern.to_string(),
        problem,
    })?;
    let mut encoded: BTreeMap<&str, String> = BTreeMap::new();
    for (param, value) in values {
        let text =
            encode(&value.to_string()).map_err(|problem: ValueProblem| ChannelError::Value {
                pattern: pattern.to_string(),
                param: (*param).to_string(),
                problem: problem.to_string(),
            })?;
        encoded.insert(param, text);
    }
    let name = parsed.name(&encoded).ok_or_else(|| ChannelError::Value {
        pattern: pattern.to_string(),
        param: parsed
            .params()
            .find(|p| !encoded.contains_key(p))
            .unwrap_or("?")
            .to_string(),
        problem: "is missing".to_string(),
    })?;
    if name.len() > super::channels::MAX_NAME {
        return Err(ChannelError::TooLong {
            pattern: pattern.to_string(),
        });
    }
    Ok(ChannelName(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_is_encoded() {
        let name = __channel("accounts.{account}.mailboxes", &[("account", &"acme.com")]).unwrap();
        assert_eq!(name.as_str(), "accounts.acme:2Ecom.mailboxes");
        let name = __channel("shop.orders.{id}", &[("id", &42)]).unwrap();
        assert_eq!(name.as_str(), "shop.orders.42");
        let error = __channel("shop.orders.{id}", &[("id", &"")]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "channel `shop.orders.{id}`: parameter `id` is empty"
        );
    }
}
