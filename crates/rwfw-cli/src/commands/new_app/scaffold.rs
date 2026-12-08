//! Scaffold (.tera) templates emitted into .rwfw/templates for `rwfw generate`.

pub(super) fn scaffold_model_template() -> String {
    r#"use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "{{ table }}", schema_name = "{{ module }}")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
{% for field in fields %}{% if field.is_text %}    #[sea_orm(column_type = "Text")]
{% endif %}    pub {{ field.name }}: {{ field.rust_type }},
{% endfor %}    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

pub type {{ name_pascal }} = Model;
"#
    .to_string()
}

pub(super) fn scaffold_migration_template() -> String {
    r#"CREATE SCHEMA IF NOT EXISTS {{ module }};

CREATE TABLE IF NOT EXISTS {{ module }}.{{ table }} (
    id SERIAL PRIMARY KEY,
{% for field in fields %}    {{ field.name }} {{ field.sql_type }},
{% endfor %}    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
"#
    .to_string()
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
