//! What a test of the app checks in its catalogs.

use super::Catalog;

/// Every key of each locale in `locales` is in the others, with the same `{names}` and the
/// plural forms its language needs; panics with the list of what differs.
///
/// ```ignore
/// rwfw_core::i18n::testing::assert_catalog_complete(app.state().catalog(), &["en", "pt-BR"]);
/// ```
pub fn assert_catalog_complete(catalog: &Catalog, locales: &[&str]) {
    let _ = (catalog, locales);
    todo!("R38 stage A: the completeness check")
}
