use crate::models::post;
use crate::repositories::post_repo::{PostRepository, UpdatePost};
use rwfw_core::error::AppError;
use validator::Validate;

/// The edit form. `#[input]` checks the permission and the rules below before the handler runs.
#[rwfw_macros::input(authorize = can("blog.posts.update"))]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct UpdatePostInput {
    // The edit form always sends both fields. An empty field arrives as `None`, so
    // `required` is what refuses an emptied title.
    #[validate(
        required(message = "blog.validation.title_required"),
        length(min = 1, max = 200, message = "blog.validation.title_required")
    )]
    pub title: Option<String>,
    #[validate(
        required(message = "blog.validation.body_too_short"),
        length(min = 10, message = "blog.validation.body_too_short")
    )]
    pub body: Option<String>,
    pub published: Option<bool>,
}

pub struct UpdatePostOutput {
    pub post: post::Model,
}

pub struct UpdatePostUseCase;

impl UpdatePostUseCase {
    pub async fn execute(
        &self,
        repo: &PostRepository,
        post_id: i32,
        input: UpdatePostInput,
    ) -> Result<UpdatePostOutput, AppError> {
        input
            .validate()
            .map_err(rwfw_core::validation::into_app_error)?;

        let post = repo
            .update(
                post_id,
                UpdatePost {
                    title: input.title,
                    body: input.body,
                    published: input.published,
                },
            )
            .await
            .map_err(AppError::Internal)?;

        tracing::info!(post_id = %post.id, "Post updated");
        Ok(UpdatePostOutput { post })
    }
}
