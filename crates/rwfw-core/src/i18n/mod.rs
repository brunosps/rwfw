//! Messages by locale: the catalogs of the framework, the modules and the app, `t()` in the
//! templates and [`Locale`] in Rust (`docs/I18N.md`).
//!
//! - **The files.** One YAML per locale and layer: the framework's `rwfw.*` keys
//!   (`crates/rwfw-core/locales/<locale>/*.yaml`), a module's `<module>.*` keys
//!   ([`Module::locales`](crate::module::Module::locales)) and the app's `web/locales/<locale>.yaml`,
//!   which may override any key.
//! - **The lookup** goes language by language and, inside a language, layer by layer: for
//!   `pt-BR`, the app's, the module's and the framework's `pt-BR`, then the same for `pt`, then
//!   for `en`. A text found only in `en` for another locale is a *fallback*; a key found nowhere
//!   is *missing*. Both are incidents: an error in a test, a warning or an error in the log.
//! - **The locale** of a request is [`Locale`], an extension and an extractor: `app.locale`, or
//!   what the app's [`LocaleResolver`] chose. Code that has no request reads it with
//!   [`current()`].
//!
//! The files are `yaml` (the YAML reader), `catalog` (the layers, the lookup, the text and the
//! reaction), `plural`, `function` (`t()` in the templates), `layer` (the locale of a request),
//! `check` (the boot's check), `validation` (the field errors) and `testing`.

mod catalog;
mod check;
mod framework;
mod function;
mod layer;
mod locale;
mod plural;
pub mod testing;
mod validation;
mod yaml;

pub use catalog::{Catalog, CatalogError};
pub use check::{KeyCheckError, KeyProblem};
pub use locale::{ForUser, Locale, LocaleResolver, current};
pub use validation::translate_errors;

pub(crate) use catalog::{ModuleSource, Policy, Sources};
pub(crate) use check::check;
pub(crate) use function::{CatalogCell, t_function};
pub(crate) use layer::{
    RefusedRequest, chosen, finish, first_phase, host_phase, locale_of_refusal, refine,
    second_phase, warn_if_prop_differs,
};
pub(crate) use locale::I18n;
pub(crate) use validation::{label, validator_message};

/// The framework's own catalogs, for [`Sources`](catalog::Sources).
pub(crate) fn framework_files() -> Vec<catalog::RawFile> {
    framework::files()
}

/// The reaction to a key that is missing or falls back, by environment.
pub(crate) fn mode_of(config: &crate::config::AppConfig) -> catalog::Mode {
    if config.is_test_harness() {
        catalog::Mode::Test
    } else if config.is_development() {
        catalog::Mode::Dev
    } else {
        catalog::Mode::Prod
    }
}

/// A BCP 47 tag in its canonical case, `pt_br` → `pt-BR`, or `None` when it is not one.
pub fn locale_tag(tag: &str) -> Option<String> {
    let tag = tag.trim().replace('_', "-");
    let mut subtags = tag.split('-');
    let language = subtags.next()?;
    if !(2..=3).contains(&language.len()) || !language.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut out = language.to_ascii_lowercase();
    for subtag in subtags {
        if !(2..=8).contains(&subtag.len()) || !subtag.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        out.push('-');
        let alphabetic = subtag.chars().all(|c| c.is_ascii_alphabetic());
        if (subtag.len() == 2 && alphabetic)
            || (subtag.len() == 3 && subtag.chars().all(|c| c.is_ascii_digit()))
        {
            out.push_str(&subtag.to_ascii_uppercase());
        } else if subtag.len() == 4 && alphabetic {
            let lower = subtag.to_ascii_lowercase();
            out.push_str(&lower[..1].to_ascii_uppercase());
            out.push_str(&lower[1..]);
        } else {
            out.push_str(&subtag.to_ascii_lowercase());
        }
    }
    Some(out)
}

/// A key the Rust code uses, registered by [`key!`](crate::i18n_key) so the boot checks it is in
/// the catalogs, as it checks the `t("literal")` of the templates.
#[doc(hidden)]
#[derive(Debug)]
pub struct KeyUse {
    pub key: &'static str,
    pub file: &'static str,
    pub line: u32,
}

inventory::collect!(KeyUse);

/// Every `i18n::key!` linked into the binary.
pub fn key_uses() -> impl Iterator<Item = &'static KeyUse> {
    inventory::iter::<KeyUse>.into_iter()
}

/// A key of the catalog used from Rust: the literal itself, registered for the boot's check.
///
/// ```ignore
/// redirect.with_success(locale.t_with(i18n::key!("auth.flash.sent"), &[("email", &email)]))
/// ```
#[macro_export]
#[doc(hidden)]
macro_rules! i18n_key {
    ($key:literal) => {{
        $crate::__private::inventory::submit! {
            $crate::i18n::KeyUse { key: $key, file: ::core::file!(), line: ::core::line!() }
        }
        $key
    }};
}

#[doc(inline)]
pub use crate::i18n_key as key;

/// The title and the text of the error page for `code`, in `locale`: the app's `errors.<code>`,
/// then the framework's `rwfw.errors.<code>`, then the text of the status. Each of the two is
/// looked up by itself, and a code of the app without texts is not a missing key.
pub(crate) fn error_text(locale: &Locale, code: &str, status: u16) -> (String, String) {
    let part = |name: &str| {
        let key = [
            format!("errors.{code}.{name}"),
            format!("rwfw.errors.{code}.{name}"),
        ]
        .into_iter()
        .find(|key| locale.catalog().describe(locale.tag(), key).is_some())
        .unwrap_or_else(|| format!("rwfw.errors.{}.{name}", status_code(status)));
        locale.t(&key)
    };
    (part("title"), part("text"))
}

/// The framework's code for a status without one of its own.
pub(crate) fn status_code(status: u16) -> &'static str {
    match status {
        400 => "bad_request",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        413 => "too_large",
        415 => "unsupported_media_type",
        422 => "validation",
        429 => "rate_limited",
        502 => "bad_gateway",
        503 => "unavailable",
        _ => "internal",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_comes_back_in_its_canonical_case() {
        assert_eq!(locale_tag("pt_br").as_deref(), Some("pt-BR"));
        assert_eq!(locale_tag(" EN ").as_deref(), Some("en"));
        assert_eq!(locale_tag("zh-hant-tw").as_deref(), Some("zh-Hant-TW"));
        assert_eq!(locale_tag("es-419").as_deref(), Some("es-419"));
        for bad in ["", "p", "pt-", "português", "pt-BR\r\nX: y", "../en"] {
            assert_eq!(locale_tag(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_key_of_the_rust_code_is_registered() {
        // A key the framework has: every app this binary boots checks the keys it registers.
        let key = crate::i18n::key!("rwfw.locale.name");
        assert_eq!(key, "rwfw.locale.name");
        assert!(key_uses().any(|used| used.key == "rwfw.locale.name"));
    }

    #[test]
    fn an_app_code_without_texts_takes_its_status() {
        let sources = Sources {
            framework: framework_files(),
            ..Sources::default()
        };
        let catalog = Catalog::load(sources, Policy::default()).unwrap();
        let locale = Locale::new("en", catalog);
        assert_eq!(
            error_text(&locale, "project_archived", 409),
            error_text(&locale, "conflict", 409)
        );
    }
}
