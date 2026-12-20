use rwfw_core::error::AppError;
use rwfw_core::events::{Event, EventContext};
use rwfw_core::listener;

#[derive(Event)]
struct Ping;

#[listener]
async fn no_name(_event: &Ping, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Ok(())
}

#[listener(name = "Shop.Bad Name")]
async fn bad_name(_event: &Ping, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Ok(())
}

#[listener(name = "shop.by_value")]
async fn by_value(_event: Ping, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Ok(())
}

#[listener(name = "shop.three_args")]
async fn three_args(_event: &Ping, _ctx: &EventContext<'_>, _more: u8) -> Result<(), AppError> {
    Ok(())
}

#[listener(name = "shop.not_async")]
fn not_async(_event: &Ping, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Ok(())
}

#[listener(name = "shop.queued", queued)]
async fn queued(_event: &Ping, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Ok(())
}

#[listener(name = "shop.generic")]
async fn generic<T>(_event: &Ping, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Ok(())
}

struct NoEvent;

#[listener(name = "shop.not_an_event")]
async fn not_an_event(_event: &NoEvent, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Ok(())
}

fn main() {}
