use rwfw_core::events::Event;

#[derive(Event)]
#[event(broadcast = "shop.orders.{order}")]
struct NotAField {
    order_id: i64,
    carrier: String,
}

#[derive(Event)]
#[event(
    broadcast = "a.1",
    broadcast = "a.2",
    broadcast = "a.3",
    broadcast = "a.4",
    broadcast = "a.5",
    broadcast = "a.6",
    broadcast = "a.7",
    broadcast = "a.8",
    broadcast = "a.9"
)]
struct TooMany;

#[derive(Event)]
#[event(id = missing)]
struct NoIdField {
    order_id: i64,
}

#[derive(Event)]
enum AnEnum {
    A,
}

#[derive(Event)]
struct ATuple(i64);

#[derive(Event)]
struct Generic<T> {
    value: T,
}

#[derive(Event)]
#[event(color = "red")]
struct UnknownKey {
    order_id: i64,
}

#[derive(Event)]
#[event(broadcast = "shop.{a b}")]
struct BadPattern {
    order_id: i64,
}

struct Opaque;

#[derive(Event)]
#[event(broadcast = "shop.orders.{thing}")]
struct NotDisplay {
    thing: Opaque,
}

fn main() {}
