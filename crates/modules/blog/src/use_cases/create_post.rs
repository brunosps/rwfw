use crate::models::post;
use crate::repositories::post_repo::{CreatePost, PostRepository};
use rwfw_core::error::AppError;
use validator::Validate;

/// The new post form. `#[input]` checks the permission and the rules below before the handler
/// runs; a form that fails goes back to its page with `errors` and `old`.
#[rwfw_macros::input(authorize = can("blog.posts.create"))]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct CreatePostInput {
    #[validate(length(min = 1, max = 200, message = "blog.validation.title_required"))]
    pub title: String,
    #[validate(length(min = 10, message = "blog.validation.body_too_short"))]
    pub body: String,
}

pub struct CreatePostOutput {
    pub post: post::Model,
}

pub struct CreatePostUseCase;

impl CreatePostUseCase {
    pub async fn execute(
        &self,
        repo: &PostRepository,
        author_id: uuid::Uuid,
        input: CreatePostInput,
    ) -> Result<CreatePostOutput, AppError> {
        input
            .validate()
            .map_err(rwfw_core::validation::into_app_error)?;

        let post = repo
            .create(CreatePost {
                title: input.title,
                body: input.body,
                author_id,
            })
            .await
            .map_err(AppError::Internal)?;

        tracing::info!(post_id = %post.id, "Post created");
        Ok(CreatePostOutput { post })
    }
}
