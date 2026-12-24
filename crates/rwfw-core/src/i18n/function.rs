//! `t()` in the templates: `{{ t("auth.login.title") }}`, `{{ t("app.invites.sent", count=n) }}`.
//!
//! - **The locale** is the first of: the template's `locale` (normalized, and only when some
//!   catalog has it), the request's ([`current`]) and `app.locale`.
//! - **The arguments** are the keywords. `count` chooses the plural form and also fills
//!   `{count}`. An argument that is undefined is as if it were not given; `none` is empty.
//! - **The escape.** In an HTML template the text of the catalog is the author's markup, so it
//!   comes out safe, and only the arguments are escaped (one that is already safe is not
//!   escaped twice). In a `.txt.j2` nothing is.
//! - **A key that is missing** is an `Err` in a test, so the page is a visible 500 and never a
//!   panic inside MiniJinja; in dev and in production, the same as in Rust.

use std::borrow::Cow;
use std::sync::{Arc, PoisonError, RwLock};

use minijinja::value::{Kwargs, Value};
use minijinja::{AutoEscape, Error, ErrorKind, State};

use super::catalog::{Arg, Catalog, Count};
use super::{current, locale_tag};

/// The catalog the renderer's `t()` reads, set at the boot and read at each call, so the catalog
/// is the one `rwfw dev` reloaded.
pub(crate) type CatalogCell = Arc<RwLock<Option<Catalog>>>;

/// The locale tag `t()` translates in, for a template's `state`.
fn locale_of(state: &State, catalog: &Catalog) -> String {
    if let Some(value) = state.lookup("locale")
        && let Some(raw) = value.as_str()
        && let Some(tag) = locale_tag(raw)
        && catalog.has_catalog(&tag)
    {
        return tag;
    }
    match current() {
        Some(locale) => locale.tag().to_string(),
        None => catalog.policy().default.clone(),
    }
}

/// An argument of a call, with its text already made.
struct Given {
    name: String,
    text: String,
    safe: bool,
}

pub(crate) fn t_function(
    cell: CatalogCell,
) -> impl Fn(&State, String, Kwargs) -> Result<Value, Error> + Send + Sync + 'static {
    move |state: &State, key: String, kwargs: Kwargs| {
        let catalog = cell
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_default();
        let tag = locale_of(state, &catalog);
        let escape = matches!(state.auto_escape(), AutoEscape::Html);

        let mut count = Count::None;
        let mut given = Vec::new();
        for name in kwargs.args() {
            let value: Value = kwargs.peek(name)?;
            if name == "count" {
                count = match value.as_i64() {
                    Some(n) if !value.is_undefined() => Count::Int(n),
                    _ => Count::Bad,
                };
            }
            if value.is_undefined() {
                continue;
            }
            let text = if value.is_none() {
                String::new()
            } else {
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string)
            };
            given.push(Given {
                name: name.to_string(),
                text,
                safe: value.is_safe(),
            });
        }
        let args: Vec<Arg<'_>> = given
            .iter()
            .map(|arg| Arg {
                name: &arg.name,
                text: Cow::Borrowed(&arg.text),
                safe: arg.safe,
            })
            .collect();

        let found = catalog.lookup(&tag, &key, count, &args, escape);
        match catalog.react(&tag, &key, found) {
            Ok(text) if escape => Ok(Value::from_safe_string(text)),
            Ok(text) => Ok(Value::from(text)),
            Err(problem) => Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("t(\"{key}\"): {problem}"),
            )),
        }
    }
}
