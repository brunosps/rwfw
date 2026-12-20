use rwfw_core::error::AppError;
use rwfw_core::events::{Event, EventContext};
use rwfw_core::jobs::{Job, JobContext, JobError, job};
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

#[listener(name = "shop.queued_by_ref", queued)]
async fn queued_by_ref(_event: &Ping, _ctx: JobContext) -> Result<(), JobError> {
    Ok(())
}

#[listener(name = "shop.queue_alone", queue = "mail")]
async fn queue_alone(_event: &Ping, _ctx: &EventContext<'_>) -> Result<(), AppError> {
    Ok(())
}

#[listener(name = "shop.bad_unique", queued, unique = "x")]
async fn bad_unique(_event: Ping, _ctx: JobContext) -> Result<(), JobError> {
    Ok(())
}

#[listener(name = "shop.unknown_key", queued, priority = 3)]
async fn unknown_key(_event: Ping, _ctx: JobContext) -> Result<(), JobError> {
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ByHand;

#[job(name = "listener:x")]
impl Job for ByHand {
    async fn run(self, _ctx: JobContext) -> Result<(), JobError> {
        Ok(())
    }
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
