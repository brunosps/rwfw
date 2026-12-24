//! The field errors of a validation in the request's language (`docs/I18N.md`): the one place
//! that turns a message key, or a `validator` code, into a sentence.
//!
//! - A message that looks like a key (`^[a-z0-9_]+(\.[a-z0-9_]+)+$`) is a key of the catalog and
//!   never a text; any other message is a text and is not interpolated.
//! - A `validator` error without a message is `rwfw.validation.<code>`, and
//!   `rwfw.validation.invalid` for a code the catalogs do not have.
//! - `{field}` is the app's `fields.<field>`, or the field's name.

use std::collections::HashMap;
use std::fmt::Display;

use validator::ValidationError;

use super::{Locale, current};

/// The `params` of a `validator` error that a text may use. `value` and `other` are left out:
/// they are what the user typed, a password among them.
const PARAMS: [&str; 6] = [
    "min",
    "max",
    "equal",
    "exclusive_min",
    "exclusive_max",
    "needle",
];

/// Translate every message of `errors` that is a key, in the language of the running request.
/// Outside a request nothing changes. An answer of `AppError` and `#[input]` already do this;
/// call it for errors a page shows without going through them.
pub fn translate_errors(errors: &mut HashMap<String, Vec<String>>) {
    let Some(locale) = current() else {
        return;
    };
    for (field, messages) in errors {
        if !messages.iter().any(|message| is_key(message)) {
            continue;
        }
        let label = label(&locale, &[field]);
        for message in messages.iter_mut().filter(|message| is_key(message)) {
            *message = locale.t_with(message, &[("field", &label)]);
        }
    }
}

/// The sentence of one `validator` error of `field`.
pub(crate) fn validator_message(locale: &Locale, field: &str, error: &ValidationError) -> String {
    let key = match &error.message {
        Some(message) if !is_key(message) => return message.to_string(),
        Some(key) => key.to_string(),
        None => {
            let key = format!("rwfw.validation.{}", error.code);
            if has_text(locale, &key) {
                key
            } else {
                "rwfw.validation.invalid".to_string()
            }
        }
    };
    let label = label(locale, &[field]);
    let params: Vec<(&str, String)> = PARAMS
        .iter()
        .filter_map(|name| {
            let value = error.params.get(*name)?;
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_string);
            Some((*name, text))
        })
        .collect();
    let mut args: Vec<(&str, &dyn Display)> = vec![("field", &label)];
    args.extend(
        params
            .iter()
            .map(|(name, text)| (*name, text as &dyn Display)),
    );
    locale.t_with(&key, &args)
}

/// The name a sentence gives a field: `fields.<name>` of the first of `names` that has one, or
/// the last of them as it is.
pub(crate) fn label(locale: &Locale, names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("fields.{name}"))
        .find(|key| has_text(locale, key))
        .map_or_else(
            || names.last().copied().unwrap_or_default().to_string(),
            |key| locale.t(&key),
        )
}

/// Whether some catalog of the locale's chain has `key`: asking is not an incident.
fn has_text(locale: &Locale, key: &str) -> bool {
    locale.catalog().describe(locale.tag(), key).is_some()
}

/// `^[a-z0-9_]+(\.[a-z0-9_]+)+$`.
fn is_key(message: &str) -> bool {
    message.contains('.')
        && message.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_has_two_parts_or_more_and_no_space() {
        for key in ["auth.invalid", "rwfw.validation.email", "a_1.b_2"] {
            assert!(is_key(key), "{key}");
        }
        for text in [
            "Title is required",
            "invalid",
            "Auth.invalid",
            "auth.invalid.",
            ".auth",
            "a..b",
            "Invalid value for author.name",
            "",
        ] {
            assert!(!is_key(text), "{text}");
        }
    }
}
