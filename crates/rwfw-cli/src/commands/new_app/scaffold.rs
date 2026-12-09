//! Scaffold (.tera) templates emitted into .rwfw/templates for `rwfw generate`.

pub(super) fn scaffold_model_template() -> String {
    crate::commands::generate::BUILTIN_MODEL_TEMPLATE.to_string()
}

pub(super) fn scaffold_migration_template() -> String {
    crate::commands::generate::BUILTIN_MIGRATION_TEMPLATE.to_string()
}

pub(super) fn scaffold_migration_down_template() -> String {
    crate::commands::generate::BUILTIN_MIGRATION_DOWN_TEMPLATE.to_string()
}

pub(super) fn scaffold_migration_sqlite_template() -> String {
    crate::commands::generate::BUILTIN_MIGRATION_SQLITE_TEMPLATE.to_string()
}

pub(super) fn scaffold_factory_template() -> String {
    crate::commands::generate::BUILTIN_FACTORY_TEMPLATE.to_string()
}

pub(super) fn scaffold_test_template() -> String {
    crate::commands::generate::BUILTIN_TEST_TEMPLATE.to_string()
}

pub(super) fn scaffold_repository_template() -> String {
    crate::commands::generate::BUILTIN_REPOSITORY_TEMPLATE.to_string()
}

pub(super) fn scaffold_use_case_create_template() -> String {
    crate::commands::generate::BUILTIN_USE_CASE_CREATE_TEMPLATE.to_string()
}

pub(super) fn scaffold_use_case_update_template() -> String {
    crate::commands::generate::BUILTIN_USE_CASE_UPDATE_TEMPLATE.to_string()
}

pub(super) fn scaffold_use_case_delete_template() -> String {
    crate::commands::generate::BUILTIN_USE_CASE_DELETE_TEMPLATE.to_string()
}

pub(super) fn scaffold_route_index_template() -> String {
    crate::commands::generate::BUILTIN_ROUTE_INDEX_TEMPLATE.to_string()
}

pub(super) fn scaffold_route_create_template() -> String {
    crate::commands::generate::BUILTIN_ROUTE_CREATE_TEMPLATE.to_string()
}

pub(super) fn scaffold_route_edit_template() -> String {
    crate::commands::generate::BUILTIN_ROUTE_EDIT_TEMPLATE.to_string()
}

pub(super) fn scaffold_route_item_template() -> String {
    crate::commands::generate::BUILTIN_ROUTE_ITEM_TEMPLATE.to_string()
}

pub(super) fn scaffold_page_index_template() -> String {
    crate::commands::generate::BUILTIN_PAGE_INDEX_TEMPLATE.to_string()
}

pub(super) fn scaffold_form_template() -> String {
    crate::commands::generate::BUILTIN_FORM_TEMPLATE.to_string()
}

pub(super) fn scaffold_page_create_template() -> String {
    crate::commands::generate::BUILTIN_PAGE_CREATE_TEMPLATE.to_string()
}

pub(super) fn scaffold_page_edit_template() -> String {
    crate::commands::generate::BUILTIN_PAGE_EDIT_TEMPLATE.to_string()
}

pub(super) fn scaffold_page_show_template() -> String {
    crate::commands::generate::BUILTIN_PAGE_SHOW_TEMPLATE.to_string()
}

// ---------------------------------------------------------------------------
// Ecommerce example — Hotwire `View` routes and `.html.j2` MiniJinja pages.
// All server-rendered.
// ---------------------------------------------------------------------------
