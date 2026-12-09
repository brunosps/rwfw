# Scaffold Template Contract

Generated apps include editable scaffold templates in `.rwfw/templates`.

The generator reads project templates first and falls back to built-in CLI templates only when a local template is missing. Existing generated files are not overwritten.

## Template Files

- `model.rs.tera`: SeaORM entity model, on the table `table_name`.
- `migration.sql.tera`: module-owned SQL migration file (Postgres).
- `migration.sqlite.sql.tera`: the same migration for SQLite (`.sqlite.sql`, listed with
  `Migration::with_sqlite`). A project with its own `migration.sql.tera` and no
  `migration.sqlite.sql.tera` gets the Postgres file only, with a warning: its template may still name a
  schema, which SQLite has not.
- `migration.down.sql.tera`: what undoes the migration (`.down.sql`, listed with `.down(..)`), which
  `rwfw migrate rollback` runs. A project with its own `migration.sql.tera` and no
  `migration.down.sql.tera` gets no down, with a warning: its template may name a schema, which the built-in
  down would miss.
- `factory.rs.tera`: the model's factory, `src/factories/<name_snake>.rs` (TESTING.md, "Factories").
- `test.rs.tera`: the scaffold's test, `crates/app/tests/<module>_<table>.rs`. A test file already there
  is left alone.
- `repository.rs.tera`: SeaORM repository.
- `use_case_create.rs.tera`: create input (`#[rwfw_macros::input]`), validation, parsing, and use-case.
- `use_case_update.rs.tera`: update input (`#[rwfw_macros::input]`), validation, parsing, and use-case.
- `use_case_delete.rs.tera`: delete use-case.
- `route_index.rs.tera`: index and create POST routes.
- `route_create.rs.tera`: create page route.
- `route_edit.rs.tera`: edit page route.
- `route_item.rs.tera`: show, update (`PUT`) and delete routes.
- `page_index.html.j2.tera`: MiniJinja index page template.
- `form.html.j2.tera`: reusable MiniJinja form partial template. It posts to `action`, and adds a hidden
  `_method` field when the page sets `method` (the edit page sets `put`).
- `page_create.html.j2.tera`: MiniJinja create page template.
- `page_edit.html.j2.tera`: MiniJinja edit page template.
- `page_show.html.j2.tera`: MiniJinja show page template.

## Context

- `module`: module name, for example `blog`.
- `module_crate`: the module's crate as Rust names it, for example `mod_blog`.
- `table`: plural resource name in URLs and permissions, for example `products`.
- `table_name`: the table in the database, with the module's prefix and no schema, for example
  `blog_products` (MODULES.md, "Migrations").
- `name_snake`: singular snake_case name, for example `product`.
- `name_pascal`: singular PascalCase name, for example `Product`.
- `migration_version`: generated migration version.
- `fields`: field list.
- `fields_len`: number of fields, minimum `1`.
- `fields_colspan`: number of fields plus action column, minimum `2`.
- `has_number`, `has_decimal`, `has_uuid`, `has_date`, `has_datetime`: true when any field uses that type family.
- `has_optional`, `has_optional_number`, `has_optional_decimal`, `has_optional_uuid`, `has_optional_date`, `has_optional_datetime`: true when optional fields need helpers.
- `has_searchable`: true when any field is `string` or `text`.
- `display_field`: the first required `string` or `text` field, which the test looks for on the pages;
  absent when there is none.
- `required_field`: the first required field that is not a `bool`, which the test leaves empty to see
  its error; absent when there is none.
- `factory_sentence`, `factory_paragraph`: true when the factory uses that faker.

Each field exposes:

- `name`, `kind`, `title`, `column_variant`.
- `rust_type`, `owned_rust_type`, `input_rust_type`, `sql_type`, `sqlite_type`.
- `factory_attr`: the field's `#[factory(..)]` in the factory, empty for none.
- `form_value`, `changed_value`: a valid form value for the test's create and update.
- `input_type`, `input_step`, `has_input_step`.
- `optional`, `is_searchable`.
- `is_text`, `is_bool`, `is_number`, `is_decimal`, `is_uuid`, `is_date`, `is_datetime`.

## Default Behavior

- String and text fields participate in the generated search query.
- Index pages receive `items`, `filters`, and `pagination`.
- Optional fields generate nullable SQL columns and `Option<T>` model/repository types.
- The create and update inputs carry `#[rwfw_macros::input(authorize = can("<module>.<table>.create"))]`
  (`.update` for the update), so the permission and the rules run before the handler. Required
  non-boolean fields use `rwfw_core::validation::not_blank`; parsing errors (a bad date or number) come
  from the use case. Either way a form with errors goes back to its page with `errors` and `old`
  (FRONTEND.md, "Forms & validation").
- The form fills each field from `old` first (`old.name | default(item.name)`); a checkbox reads `old` only
  after a submit with errors.
- The form validates live (`data-controller="precognition"`): each field has its error element
  (`data-precognition-error-for`), hidden when empty, and the input carries `aria-invalid`,
  `aria-describedby` and the border classes to swap (FRONTEND.md, "Live validation").
- Create/update/delete routes redirect with flash confirmations.
- Update is `PUT /<module>/<table>/{id}` and delete is `DELETE /<module>/<table>/{id}`. The edit form and
  the delete buttons post with a `_method` field (FRONTEND.md, "PUT, PATCH and DELETE from a form").
- Links and form actions use `route('/<module>/<table>/{id}', id=item.id)`, and redirects use
  `route!("/<module>/<table>")`, so the boot checks them against the route table (FRONTEND.md, "Links and
  redirects"). The edit page sets `action` with `route(..)`, and pagination passes `page` and `q` to
  `route(..)`, which leaves out an empty search.
