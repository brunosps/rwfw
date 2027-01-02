//! The bus without a database: the checks of a message, the map of subscriptions, the gap and
//! the end. The drivers run against a database in `tests/bus.rs`.

use std::time::Duration;

use tokio_stream::StreamExt;

use super::registry::Phase;
use super::*;
use crate::error::AppError;

fn bus(buffer: usize) -> Bus {
    Bus::memory_for_test(buffer, Duration::ZERO)
}

/// The next delivery, failing if none is ready.
async fn next(sub: &mut Subscription) -> Delivery {
    tokio::time::timeout(Duration::from_secs(1), sub.recv())
        .await
        .expect("a delivery")
        .expect("the subscription is open")
}

/// Nothing is ready.
async fn nothing(sub: &mut Subscription) {
    let got = tokio::time::timeout(Duration::from_millis(20), sub.recv()).await;
    assert!(got.is_err(), "expected nothing, got {got:?}");
}

fn message(delivery: Delivery) -> Message {
    match delivery {
        Delivery::Message(message) => message,
        other => panic!("expected a message, got {other:?}"),
    }
}

fn gap(delivery: Delivery) -> GapReason {
    match delivery {
        Delivery::Gap(gap) => gap.reason(),
        other => panic!("expected a gap, got {other:?}"),
    }
}

#[test]
fn a_channel_is_ascii_letters_digits_and_four_signs() {
    for good in [
        "orders.42",
        "a",
        "t:9.orders-1_x",
        "rwfw.jobs",
        &"a".repeat(200),
    ] {
        assert!(Message::new(good, "1").check().is_ok(), "{good}");
    }
    for bad in ["", "orders 42", "pedidos.ação", "a/b", &"a".repeat(201)] {
        let error = Message::new(bad, "1").check().unwrap_err();
        assert!(
            matches!(error, BusError::InvalidChannel(_)),
            "{bad}: {error}"
        );
    }
    assert_eq!(
        Message::new("orders 42", "")
            .check()
            .unwrap_err()
            .to_string(),
        "bus channel `orders 42` is not valid: use ASCII letters, digits, `.`, `_`, `:` and \
         `-`, 1 to 200 bytes"
    );
}

#[test]
fn the_bus_channels_are_reserved() {
    let error = Message::new("rwfw.bus.ping", "1").check().unwrap_err();
    assert_eq!(
        error.to_string(),
        "bus channel `rwfw.bus.ping` is reserved for the bus itself"
    );
    assert!(Message::new("rwfw.busy", "1").check().is_ok());
}

#[test]
fn the_id_is_short_text_with_no_control_character() {
    assert!(Message::new("a", "").check().is_ok());
    assert!(Message::new("a", "é".repeat(100)).check().is_ok());
    assert_eq!(
        Message::new("a", "x".repeat(201))
            .check()
            .unwrap_err()
            .to_string(),
        "bus message id is longer than 200 bytes"
    );
    assert_eq!(
        Message::new("a", "a\nb").check().unwrap_err().to_string(),
        "bus message id has a control character"
    );
    assert_eq!(Message::new("a", 42).id(), "42");
}

#[test]
fn the_origin_is_a_request_id() {
    assert!(Message::new("a", "1").with_origin("Ab-1_z").check().is_ok());
    assert!(
        Message::new("a", "1")
            .with_origin("o".repeat(64))
            .check()
            .is_ok()
    );
    for bad in ["", "a b", "<x>", "\"", &"o".repeat(65)] {
        let error = Message::new("a", "1").with_origin(bad).check().unwrap_err();
        assert_eq!(
            error.to_string(),
            "bus message origin is not valid: use ASCII letters, digits, `_` and `-`, 1 to 64 \
             bytes",
            "{bad:?}"
        );
    }
}

#[tokio::test]
async fn a_subscription_gets_its_channels_only() {
    let bus = bus(8);
    let mut sub = bus.subscribe(["orders.1", "orders.2"]).await.unwrap();
    bus.publish(Message::new("orders.1", "a")).await.unwrap();
    bus.publish(Message::new("orders.3", "b")).await.unwrap();
    bus.publish(Message::new("orders.2", "c").with_origin("req"))
        .await
        .unwrap();
    assert_eq!(message(next(&mut sub).await), Message::new("orders.1", "a"));
    let second = message(next(&mut sub).await);
    assert_eq!((second.channel(), second.id()), ("orders.2", "c"));
    assert_eq!(second.origin(), Some("req"));
    nothing(&mut sub).await;
}

#[tokio::test]
async fn a_repeated_channel_counts_once() {
    let bus = bus(8);
    let mut sub = bus.subscribe(["a", "a", "b"]).await.unwrap();
    bus.publish(Message::new("a", "1")).await.unwrap();
    message(next(&mut sub).await);
    nothing(&mut sub).await;
}

#[tokio::test]
async fn subscribe_needs_a_channel_and_checks_each() {
    let bus = bus(8);
    let none: [&str; 0] = [];
    assert!(matches!(
        bus.subscribe(none).await.unwrap_err(),
        BusError::NoChannels
    ));
    assert!(matches!(
        bus.subscribe(["a", "b c"]).await.unwrap_err(),
        BusError::InvalidChannel(_)
    ));
    assert!(matches!(
        bus.subscribe(["rwfw.bus.settle"]).await.unwrap_err(),
        BusError::ReservedChannel(_)
    ));
}

#[tokio::test]
async fn every_subscription_of_a_channel_gets_the_message() {
    let bus = bus(8);
    let mut one = bus.subscribe(["a"]).await.unwrap();
    let mut two = bus.subscribe(["a"]).await.unwrap();
    bus.publish(Message::new("a", "1")).await.unwrap();
    message(next(&mut one).await);
    message(next(&mut two).await);
}

#[tokio::test]
async fn a_dropped_subscription_leaves_the_map() {
    let bus = bus(8);
    let one = bus.subscribe(["a", "b"]).await.unwrap();
    let two = bus.subscribe(["b"]).await.unwrap();
    assert_eq!(bus.registry_for_test().sizes(), (2, 2));
    drop(one);
    assert_eq!(bus.registry_for_test().sizes(), (1, 1));
    drop(two);
    assert_eq!(bus.registry_for_test().sizes(), (0, 0));
}

#[tokio::test]
async fn a_full_subscription_drops_and_marks_a_gap() {
    let bus = bus(2);
    let mut sub = bus.subscribe(["a"]).await.unwrap();
    for id in 1..=5 {
        bus.publish(Message::new("a", id)).await.unwrap();
    }
    assert_eq!(message(next(&mut sub).await).id(), "1");
    assert_eq!(message(next(&mut sub).await).id(), "2");
    assert_eq!(gap(next(&mut sub).await), GapReason::Overflow);
    nothing(&mut sub).await;
    // Read, it takes messages again.
    bus.publish(Message::new("a", 6)).await.unwrap();
    assert_eq!(message(next(&mut sub).await).id(), "6");
}

#[tokio::test]
async fn a_subscription_is_a_stream() {
    let bus = bus(8);
    let mut sub = bus.subscribe(["a"]).await.unwrap();
    bus.publish(Message::new("a", "1")).await.unwrap();
    let delivery = tokio::time::timeout(Duration::from_secs(1), sub.next())
        .await
        .unwrap();
    assert_eq!(delivery, Some(Delivery::Message(Message::new("a", "1"))));
}

#[tokio::test]
async fn close_ends_the_subscriptions() {
    let bus = bus(8);
    let mut sub = bus.subscribe(["a"]).await.unwrap();
    bus.publish(Message::new("a", "1")).await.unwrap();
    let waiting = tokio::spawn({
        let bus = bus.clone();
        async move {
            let mut other = bus.subscribe(["b"]).await.unwrap();
            other.recv().await
        }
    });
    tokio::task::yield_now().await;
    bus.close();
    bus.close();
    // What was queued is still read, then the end.
    message(next(&mut sub).await);
    assert_eq!(sub.recv().await, None);
    assert_eq!(waiting.await.unwrap(), None);
    assert!(matches!(
        bus.subscribe(["a"]).await.unwrap_err(),
        BusError::Closed
    ));
    assert!(!bus.is_listening());
    // Publishing still works.
    bus.publish(Message::new("a", "2")).await.unwrap();
}

#[tokio::test]
async fn the_return_to_listening_is_one_gap_for_the_returned_subscriptions() {
    let registry = registry::Registry::new(8, Phase::Starting);
    let waiting = registry.register(vec!["a".into()]).unwrap();
    let mut returned = registry.register(vec!["a".into()]).unwrap();
    returned.mark_returned();

    // The first listening: a gap for the one that returned before it (it gave up waiting).
    registry.set_phase(Phase::Listening);
    assert_eq!(gap(next(&mut returned).await), GapReason::Resumed);
    // The one still inside `subscribe` gets none: it reads the state after.
    waiting.mark_returned();
    let mut waiting = waiting;
    nothing(&mut waiting).await;

    // An outage with retries that fail is one gap, when the bus listens again.
    registry.set_phase(Phase::Out);
    registry.set_phase(Phase::Out);
    registry.dispatch(Message::new("a", "during"));
    registry.set_phase(Phase::Starting);
    registry.set_phase(Phase::Listening);
    registry.set_phase(Phase::Listening);
    for sub in [&mut returned, &mut waiting] {
        assert_eq!(message(next(sub).await).id(), "during");
        assert_eq!(gap(next(sub).await), GapReason::Resumed);
        nothing(sub).await;
    }
}

#[tokio::test]
async fn subscribe_waits_for_the_bus_to_listen() {
    let registry = registry::Registry::new(8, Phase::Starting);
    let bus = Bus::with(
        registry.clone(),
        Driver::Memory,
        DatabaseConnection::Disconnected,
        Duration::ZERO,
    );
    let subscribing = tokio::spawn({
        let bus = bus.clone();
        async move { bus.subscribe(["a"]).await }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!subscribing.is_finished());
    registry.set_phase(Phase::Listening);
    let mut sub = subscribing.await.unwrap().unwrap();
    nothing(&mut sub).await;
}

#[tokio::test]
async fn subscribe_gives_up_after_5s_and_gets_the_gap_later() {
    let registry = registry::Registry::new(8, Phase::Out);
    let bus = Bus::with(
        registry.clone(),
        Driver::Memory,
        DatabaseConnection::Disconnected,
        Duration::ZERO,
    );
    let mut sub = bus.subscribe(["a"]).await.unwrap();
    nothing(&mut sub).await;
    registry.set_phase(Phase::Listening);
    assert_eq!(gap(next(&mut sub).await), GapReason::Resumed);
}

/// A `settle` waits for its own marker: another instance's, on the same channel, does not wake it.
#[cfg(feature = "testing")]
#[tokio::test]
async fn a_settle_waits_for_its_own_marker() {
    let registry = registry::Registry::new(8, Phase::Listening);
    let mut mine = registry.settle_wait("mine");
    registry.dispatch(Message::new(SETTLE_CHANNEL, "theirs"));
    assert!(
        mine.try_recv().is_err(),
        "another instance's marker woke it"
    );
    registry.dispatch(Message::new(SETTLE_CHANNEL, "mine"));
    assert!(mine.try_recv().is_ok());
    // A marker reaches neither a subscription nor the recorder.
    let tap = registry.add_tap();
    let mut sub = registry.register(vec!["a".into()]).unwrap();
    sub.mark_returned();
    registry.dispatch(Message::new(SETTLE_CHANNEL, "x"));
    assert!(tap.messages().is_empty());
    nothing(&mut sub).await;
}

#[tokio::test]
async fn the_refresh_delay_is_random_up_to_the_jitter() {
    assert_eq!(bus(1).refresh_delay(), Duration::ZERO);
    let bus = Bus::memory_for_test(1, Duration::from_millis(100));
    let delays: Vec<Duration> = (0..200).map(|_| bus.refresh_delay()).collect();
    assert!(delays.iter().all(|d| *d <= Duration::from_millis(100)));
    assert!(delays.iter().any(|d| *d != delays[0]), "{delays:?}");
}

#[test]
fn a_bus_error_becomes_an_app_error() {
    let database = AppError::from(BusError::Database(sea_orm::DbErr::Custom(
        "new row violates row-level security policy for table \"t\"".into(),
    )));
    assert!(matches!(database, AppError::NotFound(_)), "{database:?}");
    let plain = AppError::from(BusError::Database(sea_orm::DbErr::Custom("boom".into())));
    assert!(matches!(plain, AppError::Internal(_)), "{plain:?}");
    let invalid = AppError::from(BusError::InvalidChannel("a b".into()));
    assert!(matches!(invalid, AppError::Internal(_)), "{invalid:?}");
    assert!(invalid.to_string().contains("a b"), "{invalid}");
}

#[test]
fn a_full_queue_at_commit_is_recognized() {
    use crate::db_errors::{answered, is_notify_queue_full};
    assert!(is_notify_queue_full(&answered(
        "54000",
        "too many notifications in the NOTIFY queue"
    )));
    assert!(!is_notify_queue_full(&answered(
        "40P01",
        "deadlock detected"
    )));
    assert!(QUEUE_FULL.contains("application_name rwfw_bus"));
}

#[test]
fn the_memory_says_what_changed_since() {
    use registry::{Freshness, SLACK_MS};
    let registry = registry::Registry::with_history(8, Phase::Listening, 60, 3);
    let start = crate::streams::now_ms();
    // Nothing is known before the bus listened.
    assert_eq!(
        registry.freshness(["a"], start - 10_000, start),
        Freshness::Unknown { old: false }
    );
    // Past the slack, a page with nothing new is fresh.
    assert_eq!(
        registry.freshness(["a"], start + 3_000, start + 5_000),
        Freshness::Fresh
    );
    // A message on `a` changes the pages that knew of things before it, with the slack.
    registry.dispatch(Message::new("a", "1"));
    let at = crate::streams::now_ms();
    assert_eq!(
        registry.freshness(["b", "a"], at, at + 10_000),
        Freshness::Changed
    );
    assert_eq!(
        registry.freshness(["b"], at + SLACK_MS + 500, at + 10_000),
        Freshness::Fresh
    );
    // Older than the window: unknown, and old.
    assert_eq!(
        registry.freshness(["b"], at, at + 70_000),
        Freshness::Unknown { old: true }
    );
    assert!(registry.known_since(at + 70_000) >= at + 10_000);
}

#[test]
fn a_full_memory_and_an_outage_move_the_edge() {
    let registry = registry::Registry::with_history(8, Phase::Listening, 600, 2);
    std::thread::sleep(Duration::from_millis(10));
    let before = crate::streams::now_ms();
    for channel in ["a", "b", "c"] {
        registry.dispatch(Message::new(channel, "1"));
    }
    // `a` was dropped to keep two channels: the edge moved to it.
    let now = crate::streams::now_ms();
    assert!(registry.known_since(now) >= before);
    // Out of listening, nothing is known; back, the edge is the return.
    registry.set_phase(Phase::Out);
    let out = crate::streams::now_ms() + 30_000;
    assert_eq!(registry.known_since(out), out);
    let back = crate::streams::now_ms();
    registry.set_phase(Phase::Listening);
    assert!(registry.known_since(back + 30_000) >= back);
    assert_eq!(registry.subscribers("a"), 0);
    let _sub = registry.register(vec!["a".into()]).unwrap();
    assert_eq!(registry.subscribers("a"), 1);
}
