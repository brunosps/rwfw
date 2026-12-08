use rwfw_core::error::AppError;
use rwfw_macros::input;
use validator::Validate;

/// A check that does not take the input and the request.
async fn wrong_shape(_: &str) -> Result<(), AppError> {
    Ok(())
}

#[input(authorize = anyone, check = wrong_shape)]
#[derive(serde::Deserialize, Validate)]
pub struct Signup {
    pub email: String,
}

fn main() {}
