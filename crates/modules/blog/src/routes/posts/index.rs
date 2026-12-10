use crate::repositories::post_repo::PostRepository;
use crate::use_cases::create_post::{CreatePostInput, CreatePostUseCase};
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::bus::Message;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use rwfw_macros::route;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).post(post)
}

/// GET /blog/posts - public list of posts.
async fn get(State(state): State<AppState>, v: View) -> Response {
    let repo = PostRepository::new(state.db.clone());
    let (posts, total) = match repo.find_all(1, 20).await {
        Ok(result) => result,
        Err(error) => return AppError::Internal(error).into_response(),
    };

    v.render(
        "blog/posts/index",
        serde_json::json!({
            "posts": posts,
            "pagination": {
                "page": 1,
                "per_page": 20,
                "total": total,
                "total_pages": if total == 0 { 1 } else { total.div_ceil(20) }
            }
        }),
    )
}

/// POST /blog/posts - create a new post. `CreatePostInput` has already checked
/// `blog.posts.create` and validated the form; a form with errors went back to its page.
async fn post(
    State(state): State<AppState>,
    user: CurrentUser,
    input: CreatePostInput,
) -> Result<Response, AppError> {
    let repo = PostRepository::new(state.db.clone());
    let output = CreatePostUseCase.execute(&repo, user.id, input).await?;
    let post_id = output.post.id;

    // Tell every instance that there is a new post: the bus carries its id, and each stream
    // renders the card for whoever watches (`posts/stream.rs`). The post was written through
    // `state.db`, outside a transaction, so `publish` goes out now, after it. It is saved
    // already: a failure to publish goes to the log and does not fail the request.
    if let Err(error) = state
        .bus
        .publish(Message::new(crate::POSTS_CHANNEL, post_id))
        .await
    {
        tracing::error!(%error, post_id, "could not publish the new post on the bus");
    }

    Ok(Redirect::to(&route!("/blog/posts/{id}", id = post_id)).into_response())
}
