use rwfw_core::bus::Message;
use rwfw_core::error::AppError;
use rwfw_core::events::{Event, EventContext};
use rwfw_core::jobs::{JobContext, JobError};
use rwfw_core::listener;
use serde::{Deserialize, Serialize};

#[derive(Event)]
#[event(broadcast = "shop.orders.{order_id}", id = order_id)]
#[event(broadcast = "shop.board", name = "shop.order_shipped")]
struct OrderShipped {
    order_id: i64,
    #[allow(dead_code)]
    carrier: String,
}

#[derive(Event)]
struct Ping;

#[listener(name = "shop.record_shipment")]
async fn record_shipment(event: &OrderShipped, ctx: &EventContext<'_>) -> Result<(), AppError> {
    let _ = (event.order_id, ctx.scope());
    Ok(())
}

#[listener(name = "shop.on_ping")]
async fn on_ping(_: &Ping, _ctx: &EventContext<'_>) -> Result<(), anyhow::Error> {
    Ok(())
}

#[derive(Event, Serialize, Deserialize)]
struct Shipped {
    order_id: i64,
}

fn mail_is_on(_config: &rwfw_core::config::AppConfig) -> bool {
    true
}

#[listener(
    queued,
    name = "shop.email_customer",
    queue = "mail",
    attempts = 5,
    backoff = "30s",
    timeout = "1m",
    unique = "pending",
    sensitive,
    when = mail_is_on
)]
async fn email_customer(event: Shipped, ctx: JobContext) -> Result<(), JobError> {
    let _ = (event.order_id, ctx.attempt());
    Ok(())
}

#[listener(name = "shop.plain_queued", queued)]
async fn plain_queued(_event: Shipped, _ctx: JobContext) -> Result<(), anyhow::Error> {
    Ok(())
}

fn main() {
    assert_eq!(<OrderShipped as Event>::NAME, "shop.order_shipped");
    assert!(<Ping as Event>::NAME.ends_with("::Ping"));
    let event = OrderShipped { order_id: 7, carrier: "dhl".into() };
    let messages: Vec<Message> = event.broadcasts().unwrap();
    assert_eq!(messages.len(), 2);
    assert!(Ping.broadcasts().unwrap().is_empty());
}
