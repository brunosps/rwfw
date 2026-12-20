//! The listeners linked into the binary, by event, and their check at boot.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Serialize;

use super::queued::QueuedListener;
use super::{Event, EventContext, ListenerFuture};

/// What `#[listener]` registers: a listener of the transaction.
pub type ListenerFn = for<'a> fn(&'a dyn Any, &'a EventContext<'a>) -> ListenerFuture<'a>;

/// The event as a job's args, for a queued listener.
pub(crate) type EncodeFn = fn(&dyn Any) -> Result<serde_json::Value, serde_json::Error>;

/// One `#[listener]` in the program. Not public API: the macro builds it.
pub struct ListenerRegistration {
    pub(crate) name: &'static str,
    pub(crate) event: fn() -> TypeId,
    pub(crate) event_name: &'static str,
    pub(crate) kind: ListenerKind,
    pub(crate) path: &'static str,
}

/// Where a listener runs.
pub(crate) enum ListenerKind {
    /// In the dispatch's transaction.
    InTransaction(ListenerFn),
    /// In the worker, after the commit: the dispatch enqueues `job` with the event `encode`
    /// gives.
    Queued { job: &'static str, encode: EncodeFn },
}

impl ListenerRegistration {
    /// A listener of the transaction of the event whose type id `event` gives.
    pub const fn in_transaction(
        name: &'static str,
        event: fn() -> TypeId,
        event_name: &'static str,
        run: ListenerFn,
        path: &'static str,
    ) -> Self {
        Self {
            name,
            event,
            event_name,
            kind: ListenerKind::InTransaction(run),
            path,
        }
    }

    /// A queued listener, whose job `JobRegistration::listener` registers.
    pub const fn queued<L: QueuedListener>(path: &'static str) -> Self {
        Self {
            name: L::NAME,
            event: TypeId::of::<L::Event> as fn() -> TypeId,
            event_name: <L::Event as Event>::NAME,
            kind: ListenerKind::Queued {
                job: L::JOB_NAME,
                encode: encode::<L::Event>,
            },
            path,
        }
    }
}

fn encode<E: Serialize + 'static>(event: &dyn Any) -> Result<serde_json::Value, serde_json::Error> {
    let event = event
        .downcast_ref::<E>()
        .expect("rwfw: a queued listener got an event of another type");
    serde_json::to_value(event)
}

inventory::collect!(ListenerRegistration);

fn by_event() -> &'static HashMap<TypeId, Vec<&'static ListenerRegistration>> {
    static BY_EVENT: OnceLock<HashMap<TypeId, Vec<&'static ListenerRegistration>>> =
        OnceLock::new();
    BY_EVENT.get_or_init(|| {
        let mut map: HashMap<TypeId, Vec<&'static ListenerRegistration>> = HashMap::new();
        for listener in inventory::iter::<ListenerRegistration> {
            map.entry((listener.event)()).or_default().push(listener);
        }
        for listeners in map.values_mut() {
            listeners.sort_by_key(|listener| listener.name);
        }
        map
    })
}

/// The listeners of the event `event`, in the order of their names.
pub(crate) fn listeners_of(event: TypeId) -> &'static [&'static ListenerRegistration] {
    by_event().get(&event).map_or(&[], Vec::as_slice)
}

/// The name of a listener: `[a-z0-9_.:-]`, 1 to 91 bytes, so the job of a queued one,
/// `listener:<name>`, keeps to the 100 bytes of a job's name. The macro checks it too.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 91
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':' | b'-')
        })
}

/// At boot: every listener's name is valid and no two have the same.
pub(crate) fn check() -> anyhow::Result<()> {
    check_list(inventory::iter::<ListenerRegistration>)
}

fn check_list<'a>(
    listeners: impl IntoIterator<Item = &'a ListenerRegistration>,
) -> anyhow::Result<()> {
    let mut problems: Vec<String> = Vec::new();
    let mut seen: HashMap<&'static str, &ListenerRegistration> = HashMap::new();
    for listener in listeners {
        if !valid_name(listener.name) {
            problems.push(format!(
                "listener {} of {}: the name \"{}\" is not lower-case letters, digits, `_`, `.`, \
                 `:` and `-`, 1 to 91 bytes",
                listener.path, listener.event_name, listener.name
            ));
        }
        if let Some(first) = seen.insert(listener.name, listener) {
            problems.push(format!(
                "two listeners are named \"{}\": {} and {}; rename one",
                listener.name, first.path, listener.path
            ));
        }
    }
    problems.sort();
    if problems.is_empty() {
        return Ok(());
    }
    let count = problems.len();
    let noun = if count == 1 { "problem" } else { "problems" };
    anyhow::bail!(
        "listener check failed: {count} {noun} to fix\n  {}",
        problems.join("\n  ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Event;

    struct Ping;

    impl Event for Ping {
        const NAME: &'static str = "tests::Ping";

        fn broadcasts(&self) -> Result<Vec<crate::bus::Message>, crate::streams::ChannelError> {
            Ok(Vec::new())
        }
    }

    fn nothing<'a>(_: &'a dyn Any, _: &'a EventContext<'a>) -> ListenerFuture<'a> {
        Box::pin(async { Ok(()) })
    }

    fn listener(name: &'static str, path: &'static str) -> ListenerRegistration {
        ListenerRegistration::in_transaction(
            name,
            TypeId::of::<Ping> as fn() -> TypeId,
            Ping::NAME,
            nothing,
            path,
        )
    }

    #[test]
    fn two_listeners_with_one_name_stop_the_boot() {
        let list = [listener("x", "a::f"), listener("x", "b::g")];
        let error = check_list(&list).unwrap_err().to_string();
        assert!(
            error.contains("two listeners are named \"x\": a::f and b::g; rename one"),
            "{error}"
        );
        assert!(check_list(&list[..1]).is_ok());
    }

    #[test]
    fn a_listener_with_an_invalid_name_stops_the_boot() {
        let list = [listener("Bad Name", "a::f")];
        let error = check_list(&list).unwrap_err().to_string();
        assert!(
            error.contains("listener a::f of tests::Ping: the name \"Bad Name\""),
            "{error}"
        );
    }

    #[test]
    fn a_name_is_lower_case_and_at_most_91_bytes() {
        assert!(valid_name("shop.record_shipment"));
        assert!(valid_name("a:b-c_1"));
        assert!(!valid_name(""));
        assert!(!valid_name("Shop.record"));
        assert!(!valid_name("shop record"));
        assert!(valid_name(&"a".repeat(91)));
        assert!(!valid_name(&"a".repeat(92)));
    }
}
