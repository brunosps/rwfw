use crate::repositories::post_repo::PostRepository;
use crate::use_cases::delete_post::DeletePostUseCase;
use crate::use_cases::update_post::{UpdatePostInput, UpdatePostUseCase};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use rwfw_macros::route;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).put(put).delete(delete)
}

/// GET /blog/posts/{id} - Show a post.
async fn get(
    State(state): State<AppState>,
    user: CurrentUser,
    v: View,
    Path(id): Path<i32>,
) -> Response {
    if !user.can("blog.posts.view") {
        return AppError::Forbidden("Missing permission: blog.posts.view".into()).into_response();
    }

    let repo = PostRepository::new(state.db.clone());
    let post = match repo.find_by_id(id).await {
        Ok(Some(post)) => post,
        Ok(None) => return AppError::NotFound(format!("Post not found: {id}")).into_response(),
        Err(error) => return AppError::Internal(error).into_response(),
    };

    v.render("blog/posts/show", serde_json::json!({ "post": post }))
}

/// DELETE /blog/posts/{id} - Delete a post: the form on the post page posts
/// with `_method=delete`.
async fn delete(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<i32>,
) -> Response {
    if !user.can("blog.posts.delete") {
        return AppError::Forbidden("Missing permission: blog.posts.delete".into()).into_response();
    }

    let repo = PostRepository::new(state.db.clone());
    let use_case = DeletePostUseCase;

    match use_case.execute(&repo, id).await {
        Ok(()) => Redirect::to(&route!("/blog/posts")).into_response(),
        Err(error) => error.into_response(),
    }
}

/// PUT /blog/posts/{id} - Update a post. The edit form posts with
/// `_method=put` (`rwfw_core::method_override`); `UpdatePostInput` has already
/// checked `blog.posts.update` and validated the form.
async fn put(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    input: UpdatePostInput,
) -> Result<Response, AppError> {
    let repo = PostRepository::new(state.db.clone());
    let output = UpdatePostUseCase.execute(&repo, id, input).await?;
    Ok(Redirect::to(&route!("/blog/posts/{id}", id = output.post.id)).into_response())
}
