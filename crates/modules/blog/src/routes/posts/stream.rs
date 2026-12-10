//! GET /blog/posts/stream: the list's live updates, over Server-Sent Events.
//!
//! The bus carries only the id of a new post (`blog.posts`); this stream loads the post and
//! renders its card for whoever watches. The pattern, which `docs/BUS.md` explains:
//! 1. subscribe before the response, so nothing published after it is lost without a gap;
//! 2. send first an event with a name, an id and data: Turbo ignores a named event, and every
//!    browser keeps its id, so a reconnection comes with `Last-Event-ID`;
//! 3. a reconnection may have missed posts: refresh the page;
//! 4. on the first connection, the page says how many posts it shows (`?total=`), and a
//!    different count now means it missed one: refresh at once;
//! 5. a gap of the bus refreshes too. The refresh of a gap or of a reconnection waits a random
//!    time first (`bus.refresh_jitter_ms`), since a gap reaches every connection at once.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::bus::{Delivery, Message};
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use rwfw_core::view::turbo::{self, TurboAction, TurboStream};
use serde::Deserialize;
use tokio_stream::{Stream, StreamExt};

use crate::repositories::post_repo::PostRepository;

/// The id of every event: the browser sends it back as `Last-Event-ID` when it reconnects.
const EVENT_ID: &str = "0";

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

#[derive(Deserialize)]
struct StreamQuery {
    /// How many posts the page shows.
    total: Option<u64>,
}

/// What the stream sends, in order.
enum Step {
    Open,
    Refresh(Duration),
    Delivery(Delivery),
}

async fn get(
    State(state): State<AppState>,
    v: View,
    headers: HeaderMap,
    Query(query): Query<StreamQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, AppError> {
    let subscription = state.bus.subscribe([crate::POSTS_CHANNEL]).await?;

    let refresh = if headers.contains_key("last-event-id") {
        Some(state.bus.refresh_delay())
    } else {
        match query.total {
            Some(total) if PostRepository::new(state.db.clone()).count().await? != total => {
                Some(Duration::ZERO)
            }
            _ => None,
        }
    };

    let head = tokio_stream::iter(
        [Some(Step::Open), refresh.map(Step::Refresh)]
            .into_iter()
            .flatten(),
    );
    let stream = head
        .chain(subscription.map(Step::Delivery))
        .then(move |step| {
            let state = state.clone();
            let v = v.clone();
            async move { event(step, &state, &v).await }
        })
        .filter_map(|event| event.map(Ok));
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

async fn event(step: Step, state: &AppState, v: &View) -> Option<Event> {
    match step {
        Step::Open => Some(Event::default().event("rwfw-open").id(EVENT_ID).data("0")),
        Step::Refresh(delay) => {
            tokio::time::sleep(delay).await;
            Some(refresh_event())
        }
        Step::Delivery(Delivery::Message(message)) => card(&message, state, v).await,
        Step::Delivery(Delivery::Gap(_)) => {
            tokio::time::sleep(state.bus.refresh_delay()).await;
            Some(refresh_event())
        }
        Step::Delivery(_) => None,
    }
}

fn refresh_event() -> Event {
    Event::default().id(EVENT_ID).data(turbo::refresh())
}

/// The card of the post a message names. The id comes from outside the app (anyone on the
/// database can publish): one that is not a post's is skipped.
async fn card(message: &Message, state: &AppState, v: &View) -> Option<Event> {
    let id: i32 = message.id().parse().ok()?;
    let post = PostRepository::new(state.db.clone())
        .find_by_id(id)
        .await
        .ok()??;
    let card = v.render_fragment("blog/posts/_card", serde_json::json!({ "post": post }));
    let html = TurboStream::new(TurboAction::Prepend, "posts", card).render();
    Some(Event::default().id(EVENT_ID).data(html))
}
