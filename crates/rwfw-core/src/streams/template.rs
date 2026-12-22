//! `channel('shop.orders.{id}', id=order.id)` in a page, and its check at boot.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use minijinja::value::{Kwargs, Object, Value, ValueKind};
use minijinja::{Error, ErrorKind, State};

use super::Streams;
use super::channels::{ChannelTable, encode};
use super::uses::ChannelUse;
use crate::routes::TemplateSource;

/// The hidden variable of a page's render: when its request arrived and whose session it is.
pub(crate) const PAGE: &str = "__rwfw_stream";

/// What `channel()` reads from the page: only a `View` puts it, so a component rendered on its
/// own, a mail or a job cannot sign a token for the wrong user.
#[derive(Debug)]
pub(crate) struct PageStream {
    /// When the request arrived, in ms of the system clock.
    pub(crate) t: u64,
    /// The session's user, pending or not.
    pub(crate) user: Option<uuid::Uuid>,
    /// The session's user when admitted: the bell's.
    pub(crate) admitted: Option<uuid::Uuid>,
    used: AtomicBool,
    /// `rwfw_bell()` answered once: a second `<x-bell>` of the page gets nothing.
    bell: AtomicBool,
}

impl Object for PageStream {}

impl PageStream {
    pub(crate) fn new(t: u64, user: Option<uuid::Uuid>, admitted: Option<uuid::Uuid>) -> Self {
        Self {
            t,
            user,
            admitted,
            used: AtomicBool::new(false),
            bell: AtomicBool::new(false),
        }
    }

    /// Whether the render signed a channel: the response is then `Cache-Control: private`.
    pub(crate) fn used(&self) -> bool {
        self.used.load(Ordering::Relaxed)
    }
}

/// The streams `channel()` signs with: set at the boot.
pub(crate) type StreamsCell = Arc<RwLock<Option<Streams>>>;

fn error(pattern: &str, problem: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorKind::InvalidOperation,
        format!("channel('{pattern}'): {problem}"),
    )
}

/// The text of a scalar value.
fn scalar(value: &Value) -> Option<String> {
    match value.kind() {
        ValueKind::String | ValueKind::Number | ValueKind::Bool => Some(
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string),
        ),
        _ => None,
    }
}

/// `rwfw_asset('stream.js')`: the URL of a file of the framework, with its version, for
/// `/__rwfw/assets/{file}`.
pub(crate) fn rwfw_asset(state: &State, name: String) -> Result<Value, Error> {
    let file = crate::view::framework::file(&name).ok_or_else(|| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("rwfw_asset('{name}'): rwfw has no such file"),
        )
    })?;
    let url = format!("/__rwfw/assets/{name}?v={}", file.version);
    Ok(
        if matches!(state.auto_escape(), minijinja::AutoEscape::Html) {
            Value::from_safe_string(url)
        } else {
            Value::from(url)
        },
    )
}

/// `channel('shop.orders.{id}', id=order.id)`: the token of the channel for this page.
pub(crate) fn channel_function(
    cell: StreamsCell,
) -> impl Fn(&State, String, Kwargs) -> Result<Value, Error> + Send + Sync + 'static {
    move |state: &State, pattern: String, kwargs: Kwargs| {
        let streams = cell
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| {
                error(
                    &pattern,
                    "no channels: the renderer was made outside RwfwApp",
                )
            })?;
        let table = streams.table();
        let entry = table
            .get(&pattern)
            .ok_or_else(|| error(&pattern, no_such_channel(table, &pattern)))?;
        if entry.rule.is_nobody() {
            return Err(error(
                &pattern,
                "the rule is nobody, so no page can listen to it",
            ));
        }
        let mut values: BTreeMap<&str, String> = BTreeMap::new();
        for name in entry.pattern.params() {
            if !kwargs.has(name) {
                return Err(error(
                    &pattern,
                    format_args!("missing parameter \"{name}\""),
                ));
            }
            let value: Value = kwargs.peek(name)?;
            let text = if value.is_undefined() {
                return Err(error(
                    &pattern,
                    format_args!("parameter \"{name}\" is undefined"),
                ));
            } else if value.is_none() {
                return Err(error(
                    &pattern,
                    format_args!("parameter \"{name}\" is none"),
                ));
            } else {
                scalar(&value).ok_or_else(|| {
                    error(
                        &pattern,
                        format_args!("parameter \"{name}\" must be a string or a number"),
                    )
                })?
            };
            let encoded = encode(&text).map_err(|problem| {
                error(&pattern, format_args!("parameter \"{name}\" {problem}"))
            })?;
            values.insert(name, encoded);
        }
        if let Some(extra) = kwargs.args().find(|name| !values.contains_key(name)) {
            return Err(error(
                &pattern,
                format_args!("unknown parameter \"{extra}\""),
            ));
        }
        let name = entry
            .pattern
            .name(&values)
            .ok_or_else(|| error(&pattern, "a parameter has no value"))?;
        if name.len() > super::channels::MAX_NAME {
            return Err(error(&pattern, "the name is over 200 bytes"));
        }
        let page = state
            .lookup(PAGE)
            .and_then(|value| value.downcast_object::<PageStream>())
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    "channel() needs a page request",
                )
            })?;
        let key = streams
            .key()
            .ok_or_else(|| error(&pattern, "this process has no key for the streams"))?;
        let u = super::token::user_tag(key, page.user);
        page.used.store(true, Ordering::Relaxed);
        // Letters, digits, `.`, `_`, `:` and `-`: safe in an attribute and in a URL.
        Ok(Value::from_safe_string(super::token::sign(
            key, page.t, &u, &name,
        )))
    }
}

/// `rwfw_bell()`: the id of the bell's frame and the token of the user's channel, for the
/// component `<x-bell>`; none without a notification in the bell, without an admitted user, and
/// in a second `<x-bell>` of the page.
pub(crate) fn bell_function(
    cell: StreamsCell,
) -> impl Fn(&State) -> Result<Value, Error> + Send + Sync + 'static {
    move |state: &State| {
        let Some(streams) = cell.read().unwrap_or_else(|e| e.into_inner()).clone() else {
            return Ok(Value::from(()));
        };
        if streams
            .table()
            .get(crate::notifications::BELL_CHANNEL)
            .is_none()
        {
            return Ok(Value::from(()));
        }
        let Some(page) = state
            .lookup(PAGE)
            .and_then(|value| value.downcast_object::<PageStream>())
        else {
            return Ok(Value::from(()));
        };
        let Some(user) = page.admitted else {
            return Ok(Value::from(()));
        };
        if page.bell.swap(true, Ordering::Relaxed) {
            return Ok(Value::from(()));
        }
        let key = streams.key().ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidOperation,
                "rwfw_bell(): this process has no key for the streams",
            )
        })?;
        let u = super::token::user_tag(key, page.user);
        page.used.store(true, Ordering::Relaxed);
        let channel = crate::notifications::user_channel(user);
        let token = super::token::sign(key, page.t, &u, &channel);
        Ok(minijinja::context! {
            frame => crate::notifications::bell::frame_id(key, user),
            channel => Value::from_safe_string(token),
        })
    }
}

fn no_such_channel(table: &ChannelTable, pattern: &str) -> String {
    match table.suggest(pattern) {
        Some(known) => format!("no such channel; did you mean \"{known}\"?"),
        None => "no such channel".to_string(),
    }
}

/// Check every `channel('…')` with a literal pattern in `templates` and every `channel!` in
/// `uses`, and give every problem in one message.
pub(crate) fn check<'a>(
    table: &ChannelTable,
    templates: &[TemplateSource],
    uses: impl IntoIterator<Item = &'a ChannelUse>,
) -> anyhow::Result<()> {
    let mut problems: Vec<String> = Vec::new();
    for template in templates {
        for call in crate::routes::scan_template(&template.source, "channel") {
            let at = format!(
                "template {}:{}: channel('{}')",
                template.location, call.line, call.pattern
            );
            let Some(entry) = table.get(&call.pattern) else {
                problems.push(format!("{at}: {}", no_such_channel(table, &call.pattern)));
                continue;
            };
            if entry.rule.is_nobody() {
                problems.push(format!(
                    "{at}: the rule is nobody, so no page can listen to it"
                ));
                continue;
            }
            let Some(given) = call.kwargs else {
                continue;
            };
            for param in entry.pattern.params() {
                if !given.iter().any(|kwarg| kwarg == param) {
                    problems.push(format!("{at}: missing parameter \"{param}\""));
                }
            }
            for kwarg in &given {
                if !entry.pattern.params().any(|param| param == kwarg) {
                    problems.push(format!("{at}: unknown parameter \"{kwarg}\""));
                }
            }
        }
    }
    for found in uses {
        if table.get(found.pattern).is_none() {
            let what = match found.owner {
                Some(event) => format!("event {event} broadcasts on \"{}\"", found.pattern),
                None => format!("channel!(\"{}\")", found.pattern),
            };
            problems.push(format!(
                "{}:{}: {what}: {}",
                found.file,
                found.line,
                no_such_channel(table, found.pattern)
            ));
        }
    }
    problems.sort();
    problems.dedup();
    if problems.is_empty() {
        return Ok(());
    }
    let count = problems.len();
    let noun = if count == 1 { "problem" } else { "problems" };
    anyhow::bail!(
        "channel check failed: {count} {noun} to fix\n  {}",
        problems.join("\n  ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streams::channels::Channels;
    use crate::streams::rules;

    #[test]
    fn the_check_reads_the_uses_of_channel_bang() {
        let mut channels = Channels::new();
        channels.channel("shop.orders.{id}", rules::anyone);
        let table = ChannelTable::build(channels).unwrap();
        let uses = [
            ChannelUse::new("shop.orders.{id}", "src/a.rs", 3),
            ChannelUse::new("shop.order.{id}", "src/b.rs", 9),
        ];
        let error = check(&table, &[], uses.iter()).unwrap_err().to_string();
        assert_eq!(
            error,
            "channel check failed: 1 problem to fix\n  src/b.rs:9: channel!(\"shop.order.{id}\"): \
             no such channel; did you mean \"shop.orders.{id}\"?"
        );
        assert!(check(&table, &[], uses[..1].iter()).is_ok());
    }

    #[test]
    fn the_check_reads_the_broadcasts_of_an_event() {
        let mut channels = Channels::new();
        channels.channel("shop.orders.{id}", rules::anyone);
        let table = ChannelTable::build(channels).unwrap();
        let uses = [ChannelUse::event(
            "shop.orders.{order_id}",
            "shop::events::OrderShipped",
            "src/events.rs",
            4,
        )];
        let error = check(&table, &[], uses.iter()).unwrap_err().to_string();
        assert!(
            error.contains(
                "src/events.rs:4: event shop::events::OrderShipped broadcasts on \
                 \"shop.orders.{order_id}\""
            ),
            "{error}"
        );
        assert!(error.contains("did you mean"), "{error}");
    }
}
