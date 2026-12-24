//! The catalogs: loaded from the YAML of each layer, looked up language by language.
//!
//! **Stage 0 of R38:** the type and its API, with `todo!()`. Stage A writes the loading (the
//! `yaml-rust2` event parser, with the line of every refusal), the lookup, the plural, the
//! interpolation and the escape; this file is stage A's.

use std::sync::Arc;

/// Every message of the app, by layer and locale. Cheap to clone; in `rwfw dev` it reloads with
/// the templates, and every clone sees the new catalog.
#[derive(Clone, Default)]
pub struct Catalog {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog").finish_non_exhaustive()
    }
}

/// What a lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// In the locale asked for, or in its base language.
    Found,
    /// Only in `en`, for another locale.
    Fallback,
    /// Nowhere: the text is the key.
    Missing,
}

impl Catalog {
    /// A catalog without messages: every key is missing.
    pub fn empty() -> Self {
        Self::default()
    }

    /// The text of `key` in `locale`, with `count` choosing the plural form and `args` filling
    /// `{name}`; `escape` escapes the arguments for HTML, never the catalog's own text.
    pub(crate) fn text(
        &self,
        locale: &str,
        key: &str,
        count: Option<i64>,
        args: &[(&str, &dyn std::fmt::Display)],
        escape: bool,
    ) -> (String, Outcome) {
        let _ = (&self.inner, locale, key, count, args, escape);
        todo!("R38 stage A: the lookup")
    }

    /// Whether some layer has `key` in some locale.
    pub fn contains(&self, key: &str) -> bool {
        let _ = key;
        todo!("R38 stage A: the lookup")
    }

    /// The locales some layer has a catalog for.
    pub fn locales(&self) -> Vec<String> {
        todo!("R38 stage A: the lookup")
    }
}
