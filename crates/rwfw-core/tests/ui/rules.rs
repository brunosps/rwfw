use rwfw_core::error::AppError;
use rwfw_core::input::Authorize;
use rwfw_macros::input;
use validator::Validate;

#[input(authorize = anyone)]
#[derive(serde::Deserialize, Validate)]
pub struct Contact {
    pub name: String,
}

#[input(authorize = authenticated)]
#[derive(serde::Deserialize, Validate)]
pub struct Profile {
    pub name: String,
}

#[input(authorize = can("blog.posts.create"))]
#[derive(serde::Deserialize, Validate)]
pub struct CreatePost {
    pub title: String,
}

pub mod policies {
    use super::*;

    pub async fn owns_post(auth: &mut Authorize<'_>) -> Result<bool, AppError> {
        let id: i32 = auth.path().await?;
        Ok(auth.user().is_some() && id > 0)
    }
}

#[input(authorize = policies::owns_post)]
#[derive(serde::Deserialize, Validate)]
pub struct UpdatePost {
    pub title: String,
}

pub mod checks {
    use super::*;

    pub async fn email_is_free(input: &Signup, auth: &mut Authorize<'_>) -> Result<(), AppError> {
        let _ = (&input.email, auth.state(), auth.validates("email"));
        Ok(())
    }

    pub async fn title_is_free(_: &EditPost, _: &mut Authorize<'_>) -> Result<(), AppError> {
        Ok(())
    }
}

#[input(authorize = anyone, check = checks::email_is_free)]
#[derive(serde::Deserialize, Validate)]
pub struct Signup {
    pub email: String,
}

#[input(check = checks::title_is_free, authorize = policies::owns_post)]
#[derive(serde::Deserialize, Validate)]
pub struct EditPost {
    pub title: String,
}

async fn handler(_: Contact) {}

fn main() {
    let _ = axum::Router::<rwfw_core::app::AppState>::new()
        .route("/", axum::routing::post(handler))
        .route("/p", axum::routing::post(|_: Profile| async {}))
        .route("/c", axum::routing::post(|_: CreatePost| async {}))
        .route("/u/{id}", axum::routing::put(|_: UpdatePost| async {}))
        .route("/s", axum::routing::post(|_: Signup| async {}))
        .route("/e/{id}", axum::routing::put(|_: EditPost| async {}));
}
