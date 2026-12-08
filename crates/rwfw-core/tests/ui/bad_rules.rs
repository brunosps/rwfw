use rwfw_macros::input;
use validator::Validate;

#[input(authorise = anyone)]
#[derive(serde::Deserialize, Validate)]
pub struct Misspelled {
    pub name: String,
}

#[input(authorize = can)]
#[derive(serde::Deserialize, Validate)]
pub struct NoPermission {
    pub name: String,
}

#[input(authorize = can(permission))]
#[derive(serde::Deserialize, Validate)]
pub struct NotALiteral {
    pub name: String,
}

#[input(authorize = "anyone")]
#[derive(serde::Deserialize, Validate)]
pub struct AString {
    pub name: String,
}

#[input(authorize = anyone)]
#[derive(serde::Deserialize, Validate)]
pub struct Generic<T> {
    pub value: T,
}

#[input(authorize = anyone, check)]
#[derive(serde::Deserialize, Validate)]
pub struct CheckWithoutRule {
    pub name: String,
}

#[input(authorize = anyone, check = "email_is_free")]
#[derive(serde::Deserialize, Validate)]
pub struct CheckAString {
    pub name: String,
}

fn main() {}
