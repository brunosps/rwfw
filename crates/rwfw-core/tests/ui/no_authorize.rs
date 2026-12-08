use rwfw_macros::input;
use validator::Validate;

#[input]
#[derive(serde::Deserialize, Validate)]
pub struct Contact {
    pub name: String,
}

fn main() {}
