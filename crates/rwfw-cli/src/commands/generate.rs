use anyhow::Context;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use tera::{Context as TeraContext, Tera};

const PROJECT_TEMPLATES_DIR: &str = ".rwfw/templates";

#[derive(Debug, Clone, Serialize)]
struct Field {
    name: String,
    kind: String,
    rust_type: String,
    sql_type: String,
    input_type: String,
    input_rust_type: String,
    owned_rust_type: String,
    title: String,
    column_variant: String,
    optional: bool,
    is_text: bool,
    is_bool: bool,
    is_datetime: bool,
    is_date: bool,
    is_decimal: bool,
    is_number: bool,
    is_uuid: bool,
    is_searchable: bool,
    input_step: String,
    has_input_step: bool,
    /// The column type of the SQLite migration.
    sqlite_type: String,
    /// The `#[factory(..)]` of the field in the generated factory; empty for none.
    factory_attr: String,
    /// A valid value for the forms of the generated test, and another for the update.
    form_value: String,
    changed_value: String,
}

pub async fn run_model(name: &str, module: &str, fields: Option<&str>) -> anyhow::Result<()> {
    let parsed_fields = parse_fields(fields.unwrap_or_default())?;
    generate_model_files(name, module, &parsed_fields)?;
    println!("Generated model `{name}` in module `{module}`.");
    Ok(())
}

pub async fn run_scaffold(name: &str, module: &str, fields: &[String]) -> anyhow::Result<()> {
    let parsed_fields = parse_fields(&fields.join(" "))?;
    let context = generate_model_files(name, module, &parsed_fields)?;
    generate_scaffold_files(&context, &parsed_fields)?;
    println!("Generated scaffold `{name}` in module `{module}`.");
    Ok(())
}

struct ResourceContext {
    module: String,
    module_dir: PathBuf,
    snake: String,
    pascal: String,
    /// The name in the URL: `products`.
    table: String,
    /// The name in the database, with the module's prefix (`docs/MODULES.md`):
    /// `blog_products`.
    table_name: String,
}

impl ResourceContext {
    /// The module's crate as Rust names it: `mod_blog`.
    fn module_crate(&self) -> String {
        format!("mod_{}", self.module.replace('-', "_"))
    }
}

fn generate_model_files(
    name: &str,
    module: &str,
    fields: &[Field],
) -> anyhow::Result<ResourceContext> {
    let module = to_kebab(module);
    let module_dir = Path::new("crates/modules").join(&module);
    if !module_dir.exists() {
        anyhow::bail!("Module does not exist: {}", module_dir.display());
    }

    let snake = to_snake(name);
    let pascal = to_pascal(&snake);
    let table = pluralize(&snake);
    let table_name = format!("{}_{table}", module.replace('-', "_"));
    let migration_version = migration_version(&module_dir);
    let context = ResourceContext {
        module,
        module_dir,
        snake,
        pascal,
        table,
        table_name,
    };

    fs::create_dir_all(context.module_dir.join("src/models"))?;
    fs::create_dir_all(context.module_dir.join("src/migrations"))?;

    add_module_decl(&context.module_dir.join("src/lib.rs"), "models")?;
    upsert_models_mod(
        &context.module_dir.join("src/models/mod.rs"),
        &context.snake,
        &context.pascal,
    )?;
    ensure_module_dependency(
        &context.module_dir.join("Cargo.toml"),
        "sea-orm = { workspace = true }\n",
    )?;
    ensure_module_dependency(
        &context.module_dir.join("Cargo.toml"),
        "serde = { workspace = true }\n",
    )?;
    ensure_module_dependency(
        &context.module_dir.join("Cargo.toml"),
        "chrono = { workspace = true }\n",
    )?;
    if fields.iter().any(|field| field.kind == "uuid") {
        ensure_module_dependency(
            &context.module_dir.join("Cargo.toml"),
            "uuid = { workspace = true }\n",
        )?;
    }

    let model_content = render_resource_template(
        "model.rs.tera",
        &context,
        Some(&migration_version),
        fields,
        render_builtin_resource_template(
            "model.rs.tera",
            &context,
            Some(&migration_version),
            fields,
            BUILTIN_MODEL_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/models/{}.rs", context.snake)),
        &model_content,
    )?;

    let migration_file = format!("{}_create_{}.sql", migration_version, context.table);
    let migration_content = render_resource_template(
        "migration.sql.tera",
        &context,
        Some(&migration_version),
        fields,
        render_builtin_resource_template(
            "migration.sql.tera",
            &context,
            Some(&migration_version),
            fields,
            BUILTIN_MIGRATION_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/migrations/{migration_file}")),
        &migration_content,
    )?;
    let sqlite_file = if writes_sqlite_migration(Path::new(PROJECT_TEMPLATES_DIR)) {
        let file = format!("{}_create_{}.sqlite.sql", migration_version, context.table);
        let content = render_resource_template(
            "migration.sqlite.sql.tera",
            &context,
            Some(&migration_version),
            fields,
            render_builtin_resource_template(
                "migration.sqlite.sql.tera",
                &context,
                Some(&migration_version),
                fields,
                BUILTIN_MIGRATION_SQLITE_TEMPLATE,
            )?,
        )?;
        write_new(
            &context.module_dir.join(format!("src/migrations/{file}")),
            &content,
        )?;
        Some(file)
    } else {
        eprintln!(
            "warning: {PROJECT_TEMPLATES_DIR}/migration.sql.tera has no SQLite twin \
             (migration.sqlite.sql.tera), so the migration runs on Postgres only. \
             UPGRADING.md shows how to take the new templates."
        );
        None
    };
    let down_file = if writes_down_migration(Path::new(PROJECT_TEMPLATES_DIR)) {
        let file = format!("{}_create_{}.down.sql", migration_version, context.table);
        let content = render_resource_template(
            "migration.down.sql.tera",
            &context,
            Some(&migration_version),
            fields,
            render_builtin_resource_template(
                "migration.down.sql.tera",
                &context,
                Some(&migration_version),
                fields,
                BUILTIN_MIGRATION_DOWN_TEMPLATE,
            )?,
        )?;
        write_new(
            &context.module_dir.join(format!("src/migrations/{file}")),
            &content,
        )?;
        Some(file)
    } else {
        eprintln!(
            "warning: {PROJECT_TEMPLATES_DIR}/migration.sql.tera has no down \
             (migration.down.sql.tera), so `rwfw migrate rollback` cannot undo this migration. \
             UPGRADING.md shows how to take the new templates."
        );
        None
    };
    upsert_migrations_mod(
        &context.module_dir.join("src/migrations/mod.rs"),
        &migration_version,
        &format!("create_{}_table", context.table),
        &migration_file,
        sqlite_file.as_deref(),
        down_file.as_deref(),
    )?;

    generate_factory(&context, fields)?;

    Ok(context)
}

/// A project's own `migration.sql.tera` may name a schema, so the built-in down, which drops
/// `table_name`, would miss its table: the down is written only next to a template of its own.
fn writes_down_migration(templates: &Path) -> bool {
    !templates.join("migration.sql.tera").exists()
        || templates.join("migration.down.sql.tera").exists()
}

/// `rwfw generate migration <name> --module <module>`: an empty migration, with its SQLite twin
/// and its down, at the end of the module's list.
pub fn run_migration(name: &str, module: &str) -> anyhow::Result<()> {
    for path in generate_migration(Path::new("."), name, module)? {
        println!("  {}", path.display());
    }
    Ok(())
}

/// The files of `rwfw generate migration`, under the app at `root`. Returns their paths.
fn generate_migration(root: &Path, name: &str, module: &str) -> anyhow::Result<Vec<PathBuf>> {
    let name = name.trim();
    let snake_case = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit() || c == '_');
    if !snake_case {
        anyhow::bail!("A migration name is snake_case, such as add_due_date, not `{name}`");
    }
    let module = to_kebab(module);
    let module_dir = root.join("crates/modules").join(&module);
    if !module_dir.exists() {
        anyhow::bail!("Module does not exist: {}", module_dir.display());
    }
    let migrations = module_dir.join("src/migrations");
    let mod_rs = migrations.join("mod.rs");
    if !mod_rs.exists() {
        anyhow::bail!(
            "{} does not exist; `rwfw new module` writes it, with `migrations()`",
            mod_rs.display()
        );
    }
    if fs::read_to_string(&mod_rs)?.contains(&format!("\"{name}\"")) {
        anyhow::bail!("Module {module} already has a migration named {name}");
    }

    let version = migration_version(&module_dir);
    let prefix = format!("{}_", module.replace('-', "_"));
    let files = [
        (
            format!("{version}_{name}.sql"),
            format!(
                "-- {name}: the change, for Postgres. A new table takes the module's prefix\n\
                 -- ({prefix}...) and no schema, so the same SQL works on SQLite (docs/MODULES.md).\n"
            ),
        ),
        (
            format!("{version}_{name}.sqlite.sql"),
            format!("-- {name}: the same change, for SQLite.\n"),
        ),
        (
            format!("{version}_{name}.down.sql"),
            format!(
                "-- {name}: what undoes it, which `rwfw migrate rollback` runs. When SQLite needs\n\
                 -- other SQL, add a .down.sqlite.sql with `.down_sqlite(include_str!(..))`. A change\n\
                 -- that cannot be undone (data that goes away) has no down: remove this file and\n\
                 -- the `.down(..)`.\n"
            ),
        ),
    ];
    for (file, content) in &files {
        write_new(&migrations.join(file), content)?;
    }
    upsert_migrations_mod(
        &mod_rs,
        &version,
        name,
        &files[0].0,
        Some(&files[1].0),
        Some(&files[2].0),
    )?;
    println!("Generated migration `{name}` in module `{module}`:");
    Ok(files
        .iter()
        .map(|(file, _)| migrations.join(file))
        .collect())
}

/// A project's own `migration.sql.tera` predates the SQLite twin: its model may still name a
/// schema, which SQLite has not, so the twin is written only next to a template of its own.
fn writes_sqlite_migration(templates: &Path) -> bool {
    !templates.join("migration.sql.tera").exists()
        || templates.join("migration.sqlite.sql.tera").exists()
}

/// The factory of the model (R14a): `src/factories/<name>.rs`, behind the module's `testing`
/// feature, which the app turns on in its dev-dependencies.
fn generate_factory(context: &ResourceContext, fields: &[Field]) -> anyhow::Result<()> {
    let factories = context.module_dir.join("src/factories");
    fs::create_dir_all(&factories)?;
    let content = render_resource_template(
        "factory.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "factory.rs.tera",
            context,
            None,
            fields,
            BUILTIN_FACTORY_TEMPLATE,
        )?,
    )?;
    write_new(&factories.join(format!("{}.rs", context.snake)), &content)?;
    upsert_factories_mod(&factories.join("mod.rs"), &context.snake, &context.pascal)?;
    add_cfg_module_decl(
        &context.module_dir.join("src/lib.rs"),
        "factories",
        "testing",
    )?;
    crate::commands::manifest::add_feature(
        &context.module_dir.join("Cargo.toml"),
        "testing",
        "testing = [\"rwfw-core/testing\"]\n",
    )?;

    let app_dir = crate::commands::app::crate_dir();
    let crate_name = format!("mod-{}", context.module);
    let path = crate::commands::new_module::relative_path(&app_dir, &context.module_dir);
    crate::commands::manifest::add_dev_dependency(
        &app_dir.join("Cargo.toml"),
        &crate_name,
        &format!(
            "{crate_name} = {{ path = \"{}\", features = [\"testing\"] }}\n",
            crate::commands::new_module::path_for_toml(&path)
        ),
    )?;
    Ok(())
}

/// The test of a scaffold: its pages and forms, on the factory. A test file already there is
/// the app's, so it stays.
fn generate_scaffold_test(context: &ResourceContext, fields: &[Field]) -> anyhow::Result<()> {
    let tests = crate::commands::app::crate_dir().join("tests");
    fs::create_dir_all(&tests)?;
    let path = tests.join(format!(
        "{}_{}.rs",
        context.module.replace('-', "_"),
        context.table
    ));
    if path.exists() {
        eprintln!(
            "warning: {} exists; the scaffold left it alone",
            path.display()
        );
        return Ok(());
    }
    let content = render_resource_template(
        "test.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "test.rs.tera",
            context,
            None,
            fields,
            BUILTIN_TEST_TEMPLATE,
        )?,
    )?;
    fs::write(&path, content)?;
    Ok(())
}

fn generate_scaffold_files(context: &ResourceContext, fields: &[Field]) -> anyhow::Result<()> {
    generate_scaffold_pages(context, fields)?;
    generate_scaffold_test(context, fields)
}

fn generate_scaffold_pages(context: &ResourceContext, fields: &[Field]) -> anyhow::Result<()> {
    fs::create_dir_all(
        context
            .module_dir
            .join(format!("src/routes/{}", context.table)),
    )?;
    fs::create_dir_all(
        context
            .module_dir
            .join(format!("src/routes/{}/[id]", context.table)),
    )?;
    fs::create_dir_all(
        context
            .module_dir
            .join(format!("web/templates/{}", context.table)),
    )?;
    fs::create_dir_all(context.module_dir.join("src/repositories"))?;
    fs::create_dir_all(context.module_dir.join("src/use_cases"))?;
    add_module_decl(&context.module_dir.join("src/lib.rs"), "repositories")?;
    add_module_decl(&context.module_dir.join("src/lib.rs"), "use_cases")?;
    upsert_mod_decl(
        &context.module_dir.join("src/repositories/mod.rs"),
        &format!("{}_repo", context.snake),
    )?;
    upsert_mod_decl(
        &context.module_dir.join("src/use_cases/mod.rs"),
        &format!("create_{}", context.snake),
    )?;
    upsert_mod_decl(
        &context.module_dir.join("src/use_cases/mod.rs"),
        &format!("update_{}", context.snake),
    )?;
    upsert_mod_decl(
        &context.module_dir.join("src/use_cases/mod.rs"),
        &format!("delete_{}", context.snake),
    )?;
    ensure_module_dependency(
        &context.module_dir.join("Cargo.toml"),
        "anyhow = { workspace = true }\n",
    )?;
    ensure_module_dependency(
        &context.module_dir.join("Cargo.toml"),
        "tracing = { workspace = true }\n",
    )?;
    // `#[input]` on the generated inputs: the rules are `validator` derives.
    ensure_module_dependency(
        &context.module_dir.join("Cargo.toml"),
        "validator = { version = \"0.20\", features = [\"derive\"] }\n",
    )?;
    upsert_resource_permissions(&context.module_dir.join("src/lib.rs"), context)?;

    let repository_content = render_resource_template(
        "repository.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "repository.rs.tera",
            context,
            None,
            fields,
            BUILTIN_REPOSITORY_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/repositories/{}_repo.rs", context.snake)),
        &repository_content,
    )?;
    let create_use_case_content = render_resource_template(
        "use_case_create.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "use_case_create.rs.tera",
            context,
            None,
            fields,
            BUILTIN_USE_CASE_CREATE_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/use_cases/create_{}.rs", context.snake)),
        &create_use_case_content,
    )?;
    let update_use_case_content = render_resource_template(
        "use_case_update.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "use_case_update.rs.tera",
            context,
            None,
            fields,
            BUILTIN_USE_CASE_UPDATE_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/use_cases/update_{}.rs", context.snake)),
        &update_use_case_content,
    )?;
    let delete_use_case_content = render_resource_template(
        "use_case_delete.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "use_case_delete.rs.tera",
            context,
            None,
            fields,
            BUILTIN_USE_CASE_DELETE_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/use_cases/delete_{}.rs", context.snake)),
        &delete_use_case_content,
    )?;

    let route_content = render_resource_template(
        "route_index.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "route_index.rs.tera",
            context,
            None,
            fields,
            BUILTIN_ROUTE_INDEX_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/routes/{}/index.rs", context.table)),
        &route_content,
    )?;
    let create_route_content = render_resource_template(
        "route_create.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "route_create.rs.tera",
            context,
            None,
            fields,
            BUILTIN_ROUTE_CREATE_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/routes/{}/create.rs", context.table)),
        &create_route_content,
    )?;
    let edit_route_content = render_resource_template(
        "route_edit.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "route_edit.rs.tera",
            context,
            None,
            fields,
            BUILTIN_ROUTE_EDIT_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/routes/{}/[id]/edit.rs", context.table)),
        &edit_route_content,
    )?;
    let item_route_content = render_resource_template(
        "route_item.rs.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "route_item.rs.tera",
            context,
            None,
            fields,
            BUILTIN_ROUTE_ITEM_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("src/routes/{}/[id].rs", context.table)),
        &item_route_content,
    )?;
    let page_content = render_resource_template(
        "page_index.html.j2.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "page_index.html.j2.tera",
            context,
            None,
            fields,
            BUILTIN_PAGE_INDEX_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("web/templates/{}/index.html.j2", context.table)),
        &page_content,
    )?;
    let form_content = render_resource_template(
        "form.html.j2.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "form.html.j2.tera",
            context,
            None,
            fields,
            BUILTIN_FORM_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("web/templates/{}/_form.html.j2", context.table)),
        &form_content,
    )?;
    let create_page_content = render_resource_template(
        "page_create.html.j2.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "page_create.html.j2.tera",
            context,
            None,
            fields,
            BUILTIN_PAGE_CREATE_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("web/templates/{}/create.html.j2", context.table)),
        &create_page_content,
    )?;
    let edit_page_content = render_resource_template(
        "page_edit.html.j2.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "page_edit.html.j2.tera",
            context,
            None,
            fields,
            BUILTIN_PAGE_EDIT_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("web/templates/{}/edit.html.j2", context.table)),
        &edit_page_content,
    )?;
    let show_page_content = render_resource_template(
        "page_show.html.j2.tera",
        context,
        None,
        fields,
        render_builtin_resource_template(
            "page_show.html.j2.tera",
            context,
            None,
            fields,
            BUILTIN_PAGE_SHOW_TEMPLATE,
        )?,
    )?;
    write_new(
        &context
            .module_dir
            .join(format!("web/templates/{}/show.html.j2", context.table)),
        &show_page_content,
    )?;

    upsert_scaffold_locales(context, fields)?;
    if let Some(warning) = missing_locales_warning(&context.module_dir) {
        eprintln!("{warning}");
    }
    Ok(())
}

/// The texts of the scaffold's pages, as `(key, en, pt-BR)`: the key goes under
/// `<module>.<table>.`, `PASCAL` and `TABLE` are the resource's names. The labels of the fields,
/// `fields.<name>`, come on top of these.
const SCAFFOLD_MESSAGES: [(&str, &str, &str); 26] = [
    ("index.title", "PASCAL", "PASCAL"),
    ("index.new", "New PASCAL", "Novo registro"),
    ("index.search_placeholder", "Search TABLE...", "Buscar..."),
    ("index.search", "Search", "Buscar"),
    ("index.clear", "Clear", "Limpar"),
    ("index.actions", "Actions", "Ações"),
    ("index.view", "View", "Ver"),
    ("index.edit", "Edit", "Editar"),
    ("index.delete", "Delete", "Excluir"),
    (
        "index.delete_confirm",
        "Delete this PASCAL?",
        "Excluir este registro?",
    ),
    ("index.empty", "No records yet.", "Nenhum registro ainda."),
    ("index.previous", "Previous", "Anterior"),
    ("index.next", "Next", "Próxima"),
    (
        "index.page",
        "Page {page} of {pages}",
        "Página {page} de {pages}",
    ),
    ("form.optional", "(optional)", "(opcional)"),
    ("form.submitting", "Saving...", "Salvando..."),
    ("form.cancel", "Cancel", "Cancelar"),
    ("create.title", "New PASCAL", "Novo registro"),
    ("create.submit", "Create PASCAL", "Salvar"),
    ("edit.title", "Edit PASCAL", "Editar registro"),
    ("edit.submit", "Save PASCAL", "Salvar"),
    ("show.title", "PASCAL #{id}", "PASCAL #{id}"),
    ("show.back", "Back", "Voltar"),
    ("show.edit", "Edit", "Editar"),
    ("show.delete", "Delete PASCAL", "Excluir"),
    (
        "show.delete_confirm",
        "Delete this PASCAL?",
        "Excluir este registro?",
    ),
];

/// Append to the module's `en.yaml` and `pt-BR.yaml` the keys the scaffold's pages use and the
/// files do not have yet, one dotted line each, beside what they already hold: a key written
/// twice would stop the app's boot.
fn upsert_scaffold_locales(context: &ResourceContext, fields: &[Field]) -> anyhow::Result<()> {
    let prefix = format!("{}.{}.", context.module, context.table);
    let locales = context.module_dir.join("web/locales");
    fs::create_dir_all(&locales)?;
    for (file, portuguese) in [("en.yaml", false), ("pt-BR.yaml", true)] {
        let pages: Vec<(String, String)> = SCAFFOLD_MESSAGES
            .iter()
            .map(|(key, en, pt)| {
                let text = if portuguese { pt } else { en };
                let text = text
                    .replace("PASCAL", &context.pascal)
                    .replace("TABLE", &context.table);
                (format!("{prefix}{key}"), text)
            })
            .collect();
        let labels: Vec<(String, String)> = fields
            .iter()
            .map(|field| {
                (
                    format!("{prefix}fields.{}", field.name),
                    field.title.clone(),
                )
            })
            .collect();

        let path = locales.join(file);
        let mut content = if path.exists() {
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?
        } else {
            format!("# The texts of the {} module.\n", context.module)
        };
        let existing: serde_yaml::Value = serde_yaml::from_str(&content)
            .with_context(|| format!("parsing {}", path.display()))?;
        let mut keys = HashSet::new();
        catalog_keys(&existing, "", &mut keys);
        let lines = |messages: &[(String, String)]| -> String {
            messages
                .iter()
                .filter(|(key, _)| !keys.contains(key))
                .map(|(key, text)| {
                    let text = text.replace('\\', "\\\\").replace('"', "\\\"");
                    format!("{key}: \"{text}\"\n")
                })
                .collect()
        };
        let (pages, labels) = (lines(&pages), lines(&labels));
        if pages.is_empty() && labels.is_empty() {
            continue;
        }

        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&format!(
            "\n# The pages of {} (rwfw generate scaffold).\n{pages}",
            context.pascal
        ));
        if portuguese && !labels.is_empty() {
            content.push_str("# The labels of the fields are not translated yet, nor the resource's name above.\n");
        }
        content.push_str(&labels);
        fs::write(&path, content).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// Every key of a catalog, nested or dotted, the groups included.
pub(crate) fn catalog_keys(value: &serde_yaml::Value, prefix: &str, keys: &mut HashSet<String>) {
    let Some(map) = value.as_mapping() else {
        return;
    };
    for (name, value) in map {
        // A number or a boolean as a key is text, as the framework reads it.
        let name = match name {
            serde_yaml::Value::String(name) => name.clone(),
            serde_yaml::Value::Number(number) => number.to_string(),
            serde_yaml::Value::Bool(flag) => flag.to_string(),
            _ => continue,
        };
        let key = format!("{prefix}{name}");
        catalog_keys(value, &format!("{key}."), keys);
        keys.insert(key);
    }
}

/// What to say of a module from before the catalogs: the pages just written use `t()`, and
/// without `Module::locales()` a binary that runs without the module's `web/` has no texts.
fn missing_locales_warning(module_dir: &Path) -> Option<String> {
    let lib = module_dir.join("src/lib.rs");
    if fs::read_to_string(&lib).is_ok_and(|source| source.contains("fn locales(")) {
        return None;
    }
    let mut warning = format!(
        "warning: {} has no `Module::locales()`, so the catalogs in web/locales are not in the \
         binary. Add to its `impl Module`:\n\n    \
         fn locales(&self) -> &'static [(&'static str, &'static str)] {{\n        \
         rwfw_macros::embed_locales!(\"web/locales\")\n    }}\n",
        lib.display()
    );
    let build = module_dir.join("build.rs");
    if !fs::read_to_string(&build).is_ok_and(|source| source.contains("web/locales")) {
        warning.push_str(&format!(
            "\nand to the `main` of {}:\n\n    \
             println!(\"cargo:rerun-if-changed=web/locales\");\n",
            build.display()
        ));
    }
    Some(warning)
}

fn render_resource_template(
    template_name: &str,
    resource: &ResourceContext,
    migration_version: Option<&str>,
    fields: &[Field],
    fallback: String,
) -> anyhow::Result<String> {
    let template_path = Path::new(PROJECT_TEMPLATES_DIR).join(template_name);
    if !template_path.exists() {
        return Ok(fallback);
    }

    let template = fs::read_to_string(&template_path)
        .with_context(|| format!("reading template {}", template_path.display()))?;
    render_template_source(
        template_name,
        &template,
        &template_path.display().to_string(),
        resource,
        migration_version,
        fields,
    )
}

fn render_builtin_resource_template(
    template_name: &str,
    resource: &ResourceContext,
    migration_version: Option<&str>,
    fields: &[Field],
    template: &str,
) -> anyhow::Result<String> {
    render_template_source(
        template_name,
        template,
        &format!("built-in template {template_name}"),
        resource,
        migration_version,
        fields,
    )
}

fn render_template_source(
    template_name: &str,
    template: &str,
    source: &str,
    resource: &ResourceContext,
    migration_version: Option<&str>,
    fields: &[Field],
) -> anyhow::Result<String> {
    let mut tera = Tera::default();
    tera.add_raw_template(template_name, &template)
        .with_context(|| format!("parsing template {source}"))?;

    let mut context = TeraContext::new();
    context.insert("module", &resource.module);
    context.insert("module_crate", &resource.module_crate());
    context.insert("table", &resource.table);
    context.insert("table_name", &resource.table_name);
    // The generated test reads the first required text field on the pages, and leaves the
    // first required field empty to see its error.
    context.insert(
        "display_field",
        &fields
            .iter()
            .find(|field| field.is_searchable && !field.optional),
    );
    context.insert(
        "required_field",
        &fields
            .iter()
            .find(|field| !field.optional && !field.is_bool),
    );
    context.insert(
        "factory_sentence",
        &fields
            .iter()
            .any(|field| field.factory_attr.contains("Sentence(")),
    );
    context.insert(
        "factory_paragraph",
        &fields
            .iter()
            .any(|field| field.factory_attr.contains("Paragraph(")),
    );
    context.insert("name_snake", &resource.snake);
    context.insert("name_pascal", &resource.pascal);
    context.insert("migration_version", &migration_version.unwrap_or_default());
    context.insert("fields", fields);
    context.insert("fields_len", &fields.len().max(1));
    context.insert("fields_colspan", &(fields.len().max(1) + 1));
    context.insert("has_number", &fields.iter().any(|field| field.is_number));
    context.insert("has_uuid", &fields.iter().any(|field| field.is_uuid));
    context.insert(
        "has_datetime",
        &fields.iter().any(|field| field.is_datetime),
    );
    context.insert("has_date", &fields.iter().any(|field| field.is_date));
    context.insert("has_decimal", &fields.iter().any(|field| field.is_decimal));
    context.insert("has_optional", &fields.iter().any(|field| field.optional));
    context.insert(
        "has_optional_number",
        &fields.iter().any(|field| field.optional && field.is_number),
    );
    context.insert(
        "has_optional_decimal",
        &fields
            .iter()
            .any(|field| field.optional && field.is_decimal),
    );
    context.insert(
        "has_optional_uuid",
        &fields.iter().any(|field| field.optional && field.is_uuid),
    );
    context.insert(
        "has_optional_date",
        &fields.iter().any(|field| field.optional && field.is_date),
    );
    context.insert(
        "has_optional_datetime",
        &fields
            .iter()
            .any(|field| field.optional && field.is_datetime),
    );
    context.insert(
        "has_searchable",
        &fields.iter().any(|field| field.is_searchable),
    );

    tera.render(template_name, &context)
        .with_context(|| format!("rendering template {source}"))
}

pub(crate) const BUILTIN_REPOSITORY_TEMPLATE: &str = r#"use crate::models::{{ name_snake }}::{self, ActiveModel, Column, Entity as {{ name_pascal }}Entity};
use sea_orm::*;

pub struct {{ name_pascal }}Repository {
    db: DatabaseConnection,
}

#[derive(Debug)]
pub struct Create{{ name_pascal }} {
{% for field in fields %}    pub {{ field.name }}: {{ field.owned_rust_type }},
{% endfor %}}

#[derive(Debug)]
pub struct Update{{ name_pascal }} {
{% for field in fields %}    pub {{ field.name }}: {{ field.owned_rust_type }},
{% endfor %}}

impl {{ name_pascal }}Repository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }

    pub async fn find_by_id(&self, id: i32) -> anyhow::Result<Option<{{ name_snake }}::Model>> {
        Ok({{ name_pascal }}Entity::find_by_id(id).one(&self.db).await?)
    }

    pub async fn find_all(
        &self,
        page: u64,
        per_page: u64,
        search: Option<&str>,
    ) -> anyhow::Result<(Vec<{{ name_snake }}::Model>, u64)> {
        let mut query = {{ name_pascal }}Entity::find().order_by_desc(Column::CreatedAt);
{% if has_searchable %}
        if let Some(search) = search.map(str::trim).filter(|value| !value.is_empty()) {
            let mut conditions = Condition::any();
{% for field in fields %}{% if field.is_searchable %}            conditions = conditions.add(Column::{{ field.column_variant }}.contains(search));
{% endif %}{% endfor %}            query = query.filter(conditions);
        }
{% else %}
        let _ = search;
{% endif %}
        let paginator = query.paginate(&self.db, per_page);

        let total = paginator.num_items().await?;
        let items = paginator.fetch_page(page.saturating_sub(1)).await?;
        Ok((items, total))
    }

    pub async fn create(&self, data: Create{{ name_pascal }}) -> anyhow::Result<{{ name_snake }}::Model> {
        let now = rwfw_core::clock::now().fixed_offset();
        let model = ActiveModel {
{% for field in fields %}            {{ field.name }}: Set(data.{{ field.name }}),
{% endfor %}            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        };
        Ok(model.insert(&self.db).await?)
    }

    pub async fn update(&self, id: i32, data: Update{{ name_pascal }}) -> anyhow::Result<{{ name_snake }}::Model> {
        let item = {{ name_pascal }}Entity::find_by_id(id)
            .one(&self.db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("{{ name_pascal }} not found"))?;

        let mut active: ActiveModel = item.into();
{% for field in fields %}        active.{{ field.name }} = Set(data.{{ field.name }});
{% endfor %}        active.updated_at = Set(rwfw_core::clock::now().fixed_offset());
        Ok(active.update(&self.db).await?)
    }

    pub async fn delete(&self, id: i32) -> anyhow::Result<()> {
        {{ name_pascal }}Entity::delete_by_id(id).exec(&self.db).await?;
        Ok(())
    }
}
"#;

pub(crate) const BUILTIN_USE_CASE_CREATE_TEMPLATE: &str = r#"use crate::models::{{ name_snake }};
use crate::repositories::{{ name_snake }}_repo::{Create{{ name_pascal }}, {{ name_pascal }}Repository};
use rwfw_core::error::AppError;
{% if has_number or has_decimal or has_uuid or has_date or has_datetime %}use std::collections::HashMap;
{% endif %}
/// The create form. `#[input]` checks `{{ module }}.{{ table }}.create` and the rules below
/// before the handler runs; a form with errors goes back to its page with `errors` and `old`.
#[rwfw_macros::input(authorize = can("{{ module }}.{{ table }}.create"))]
#[derive(Debug, serde::Serialize, serde::Deserialize, validator::Validate)]
pub struct Create{{ name_pascal }}Input {
{% for field in fields %}{% if field.is_bool %}    #[serde(default, deserialize_with = "rwfw_core::forms::checkbox")]
{% elif not field.optional %}    #[validate(custom(function = "rwfw_core::validation::not_blank", message = "{{ field.title }} is required"))]
{% endif %}    pub {{ field.name }}: {{ field.input_rust_type }},
{% endfor %}}

pub struct Create{{ name_pascal }}Output {
    pub {{ name_snake }}: {{ name_snake }}::Model,
}

pub struct Create{{ name_pascal }}UseCase;

impl Create{{ name_pascal }}UseCase {
    pub async fn execute(
        &self,
        repo: &{{ name_pascal }}Repository,
        input: Create{{ name_pascal }}Input,
    ) -> Result<Create{{ name_pascal }}Output, AppError> {
{% for field in fields %}{% if field.optional and field.is_bool %}        let {{ field.name }} = Some(input.{{ field.name }});
{% elif field.optional and field.is_number %}        let {{ field.name }} = parse_optional_i32(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional and field.is_decimal %}        let {{ field.name }} = parse_optional_f64(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional and field.is_uuid %}        let {{ field.name }} = parse_optional_uuid(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional and field.is_date %}        let {{ field.name }} = parse_optional_date(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional and field.is_datetime %}        let {{ field.name }} = parse_optional_datetime(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional %}        let {{ field.name }} = optional_string(&input.{{ field.name }});
{% elif field.is_bool %}        let {{ field.name }} = input.{{ field.name }};
{% elif field.is_number %}        let {{ field.name }} = parse_i32(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.is_decimal %}        let {{ field.name }} = parse_f64(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.is_uuid %}        let {{ field.name }} = parse_uuid(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.is_date %}        let {{ field.name }} = parse_date(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.is_datetime %}        let {{ field.name }} = parse_datetime(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% else %}        let {{ field.name }} = input.{{ field.name }}.trim().to_string();
{% endif %}{% endfor %}
        let {{ name_snake }} = repo
            .create(Create{{ name_pascal }} {
{% for field in fields %}                {{ field.name }},
{% endfor %}            })
            .await
            .map_err(AppError::Internal)?;

        tracing::info!({{ name_snake }}_id = %{{ name_snake }}.id, "{{ name_pascal }} created");
        Ok(Create{{ name_pascal }}Output { {{ name_snake }} })
    }
}

{% if has_number or has_decimal or has_uuid or has_date or has_datetime %}
fn validation_error(field: &str, message: impl Into<String>) -> AppError {
    let mut errors = HashMap::new();
    errors.insert(field.to_string(), vec![message.into()]);
    AppError::Validation(errors)
}
{% endif %}{% if has_number %}
fn parse_i32(value: &str, field: &str, label: &str) -> Result<i32, AppError> {
    value
        .trim()
        .parse::<i32>()
        .map_err(|_| validation_error(field, format!("{label} must be a valid integer")))
}
{% endif %}{% if has_optional_number %}
fn parse_optional_i32(value: &str, field: &str, label: &str) -> Result<Option<i32>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_i32(value, field, label).map(Some)
    }
}
{% endif %}{% if has_decimal %}
fn parse_f64(value: &str, field: &str, label: &str) -> Result<f64, AppError> {
    value
        .trim()
        .parse::<f64>()
        .map_err(|_| validation_error(field, format!("{label} must be a valid decimal number")))
}
{% endif %}{% if has_optional_decimal %}
fn parse_optional_f64(value: &str, field: &str, label: &str) -> Result<Option<f64>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_f64(value, field, label).map(Some)
    }
}
{% endif %}{% if has_uuid %}
fn parse_uuid(value: &str, field: &str, label: &str) -> Result<uuid::Uuid, AppError> {
    value
        .trim()
        .parse::<uuid::Uuid>()
        .map_err(|_| validation_error(field, format!("{label} must be a valid UUID")))
}
{% endif %}{% if has_optional_uuid %}
fn parse_optional_uuid(value: &str, field: &str, label: &str) -> Result<Option<uuid::Uuid>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_uuid(value, field, label).map(Some)
    }
}
{% endif %}{% if has_date %}
fn parse_date(value: &str, field: &str, label: &str) -> Result<chrono::NaiveDate, AppError> {
    chrono::NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .map_err(|_| validation_error(field, format!("{label} must be a valid date")))
}
{% endif %}{% if has_optional_date %}
fn parse_optional_date(
    value: &str,
    field: &str,
    label: &str,
) -> Result<Option<chrono::NaiveDate>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_date(value, field, label).map(Some)
    }
}
{% endif %}{% if has_datetime %}
fn parse_datetime(
    value: &str,
    field: &str,
    label: &str,
) -> Result<chrono::DateTime<chrono::FixedOffset>, AppError> {
    if let Ok(datetime) = chrono::DateTime::parse_from_rfc3339(value.trim()) {
        return Ok(datetime);
    }

    chrono::NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%dT%H:%M")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%dT%H:%M:%S"))
        .map(|datetime| chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(datetime, chrono::Utc).fixed_offset())
        .map_err(|_| validation_error(field, format!("{label} must be a valid date/time")))
}
{% endif %}{% if has_optional_datetime %}
fn parse_optional_datetime(
    value: &str,
    field: &str,
    label: &str,
) -> Result<Option<chrono::DateTime<chrono::FixedOffset>>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_datetime(value, field, label).map(Some)
    }
}
{% endif %}{% if has_optional %}
fn optional_string(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}
{% endif %}"#;

pub(crate) const BUILTIN_USE_CASE_UPDATE_TEMPLATE: &str = r#"use crate::models::{{ name_snake }};
use crate::repositories::{{ name_snake }}_repo::{Update{{ name_pascal }}, {{ name_pascal }}Repository};
use rwfw_core::error::AppError;
{% if has_number or has_decimal or has_uuid or has_date or has_datetime %}use std::collections::HashMap;
{% endif %}
/// The update form. `#[input]` checks `{{ module }}.{{ table }}.update` and the rules below
/// before the handler runs; a form with errors goes back to its page with `errors` and `old`.
#[rwfw_macros::input(authorize = can("{{ module }}.{{ table }}.update"))]
#[derive(Debug, serde::Serialize, serde::Deserialize, validator::Validate)]
pub struct Update{{ name_pascal }}Input {
{% for field in fields %}{% if field.is_bool %}    #[serde(default, deserialize_with = "rwfw_core::forms::checkbox")]
{% elif not field.optional %}    #[validate(custom(function = "rwfw_core::validation::not_blank", message = "{{ field.title }} is required"))]
{% endif %}    pub {{ field.name }}: {{ field.input_rust_type }},
{% endfor %}}

pub struct Update{{ name_pascal }}Output {
    pub {{ name_snake }}: {{ name_snake }}::Model,
}

pub struct Update{{ name_pascal }}UseCase;

impl Update{{ name_pascal }}UseCase {
    pub async fn execute(
        &self,
        repo: &{{ name_pascal }}Repository,
        id: i32,
        input: Update{{ name_pascal }}Input,
    ) -> Result<Update{{ name_pascal }}Output, AppError> {
{% for field in fields %}{% if field.optional and field.is_bool %}        let {{ field.name }} = Some(input.{{ field.name }});
{% elif field.optional and field.is_number %}        let {{ field.name }} = parse_optional_i32(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional and field.is_decimal %}        let {{ field.name }} = parse_optional_f64(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional and field.is_uuid %}        let {{ field.name }} = parse_optional_uuid(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional and field.is_date %}        let {{ field.name }} = parse_optional_date(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional and field.is_datetime %}        let {{ field.name }} = parse_optional_datetime(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.optional %}        let {{ field.name }} = optional_string(&input.{{ field.name }});
{% elif field.is_bool %}        let {{ field.name }} = input.{{ field.name }};
{% elif field.is_number %}        let {{ field.name }} = parse_i32(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.is_decimal %}        let {{ field.name }} = parse_f64(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.is_uuid %}        let {{ field.name }} = parse_uuid(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.is_date %}        let {{ field.name }} = parse_date(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% elif field.is_datetime %}        let {{ field.name }} = parse_datetime(&input.{{ field.name }}, "{{ field.name }}", "{{ field.title }}")?;
{% else %}        let {{ field.name }} = input.{{ field.name }}.trim().to_string();
{% endif %}{% endfor %}
        let {{ name_snake }} = repo
            .update(
                id,
                Update{{ name_pascal }} {
{% for field in fields %}                    {{ field.name }},
{% endfor %}                },
            )
            .await
            .map_err(AppError::Internal)?;

        tracing::info!({{ name_snake }}_id = %{{ name_snake }}.id, "{{ name_pascal }} updated");
        Ok(Update{{ name_pascal }}Output { {{ name_snake }} })
    }
}

{% if has_number or has_decimal or has_uuid or has_date or has_datetime %}
fn validation_error(field: &str, message: impl Into<String>) -> AppError {
    let mut errors = HashMap::new();
    errors.insert(field.to_string(), vec![message.into()]);
    AppError::Validation(errors)
}
{% endif %}{% if has_number %}
fn parse_i32(value: &str, field: &str, label: &str) -> Result<i32, AppError> {
    value
        .trim()
        .parse::<i32>()
        .map_err(|_| validation_error(field, format!("{label} must be a valid integer")))
}
{% endif %}{% if has_optional_number %}
fn parse_optional_i32(value: &str, field: &str, label: &str) -> Result<Option<i32>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_i32(value, field, label).map(Some)
    }
}
{% endif %}{% if has_decimal %}
fn parse_f64(value: &str, field: &str, label: &str) -> Result<f64, AppError> {
    value
        .trim()
        .parse::<f64>()
        .map_err(|_| validation_error(field, format!("{label} must be a valid decimal number")))
}
{% endif %}{% if has_optional_decimal %}
fn parse_optional_f64(value: &str, field: &str, label: &str) -> Result<Option<f64>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_f64(value, field, label).map(Some)
    }
}
{% endif %}{% if has_uuid %}
fn parse_uuid(value: &str, field: &str, label: &str) -> Result<uuid::Uuid, AppError> {
    value
        .trim()
        .parse::<uuid::Uuid>()
        .map_err(|_| validation_error(field, format!("{label} must be a valid UUID")))
}
{% endif %}{% if has_optional_uuid %}
fn parse_optional_uuid(value: &str, field: &str, label: &str) -> Result<Option<uuid::Uuid>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_uuid(value, field, label).map(Some)
    }
}
{% endif %}{% if has_date %}
fn parse_date(value: &str, field: &str, label: &str) -> Result<chrono::NaiveDate, AppError> {
    chrono::NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .map_err(|_| validation_error(field, format!("{label} must be a valid date")))
}
{% endif %}{% if has_optional_date %}
fn parse_optional_date(
    value: &str,
    field: &str,
    label: &str,
) -> Result<Option<chrono::NaiveDate>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_date(value, field, label).map(Some)
    }
}
{% endif %}{% if has_datetime %}
fn parse_datetime(
    value: &str,
    field: &str,
    label: &str,
) -> Result<chrono::DateTime<chrono::FixedOffset>, AppError> {
    if let Ok(datetime) = chrono::DateTime::parse_from_rfc3339(value.trim()) {
        return Ok(datetime);
    }

    chrono::NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%dT%H:%M")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%dT%H:%M:%S"))
        .map(|datetime| chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(datetime, chrono::Utc).fixed_offset())
        .map_err(|_| validation_error(field, format!("{label} must be a valid date/time")))
}
{% endif %}{% if has_optional_datetime %}
fn parse_optional_datetime(
    value: &str,
    field: &str,
    label: &str,
) -> Result<Option<chrono::DateTime<chrono::FixedOffset>>, AppError> {
    if value.trim().is_empty() {
        Ok(None)
    } else {
        parse_datetime(value, field, label).map(Some)
    }
}
{% endif %}{% if has_optional %}
fn optional_string(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}
{% endif %}"#;

pub(crate) const BUILTIN_USE_CASE_DELETE_TEMPLATE: &str = r#"use crate::repositories::{{ name_snake }}_repo::{{ name_pascal }}Repository;
use rwfw_core::error::AppError;

pub struct Delete{{ name_pascal }}UseCase;

impl Delete{{ name_pascal }}UseCase {
    pub async fn execute(&self, repo: &{{ name_pascal }}Repository, id: i32) -> Result<(), AppError> {
        repo.delete(id).await.map_err(AppError::Internal)?;
        tracing::info!({{ name_snake }}_id = %id, "{{ name_pascal }} deleted");
        Ok(())
    }
}
"#;

pub(crate) const BUILTIN_ROUTE_INDEX_TEMPLATE: &str = r#"use crate::repositories::{{ name_snake }}_repo::{{ name_pascal }}Repository;
use crate::use_cases::create_{{ name_snake }}::{Create{{ name_pascal }}Input, Create{{ name_pascal }}UseCase};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use rwfw_macros::route;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct ListParams {
    page: Option<u64>,
    q: Option<String>,
}

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).post(post)
}

async fn get(
    State(state): State<AppState>,
    user: CurrentUser,
    v: View,
    Query(params): Query<ListParams>,
) -> Response {
    if !user.can("{{ module }}.{{ table }}.view") {
        return AppError::Forbidden("Missing permission: {{ module }}.{{ table }}.view".into()).into_response();
    }

    let per_page = 20_u64;
    let page = params.page.unwrap_or(1).max(1);
    let search = params.q.as_deref().map(str::trim).filter(|value| !value.is_empty());
    let repo = {{ name_pascal }}Repository::new(state.db.clone());
    let (items, total) = match repo.find_all(page, per_page, search).await {
        Ok(result) => result,
        Err(error) => return AppError::Internal(error).into_response(),
    };
    let total_pages = if total == 0 { 1 } else { total.div_ceil(per_page) };

    v.render(
        "{{ module }}/{{ table }}/index",
        serde_json::json!({
            "items": items,
            "filters": {
                "q": search.unwrap_or("")
            },
            "pagination": {
                "page": page.min(total_pages),
                "per_page": per_page,
                "total": total,
                "total_pages": total_pages
            }
        }),
    )
}

// `Create{{ name_pascal }}Input` has already checked `{{ module }}.{{ table }}.create` and the
// form's rules; a form with errors went back to its page.
async fn post(
    State(state): State<AppState>,
    input: Create{{ name_pascal }}Input,
) -> Result<Response, AppError> {
    let repo = {{ name_pascal }}Repository::new(state.db.clone());
    Create{{ name_pascal }}UseCase.execute(&repo, input).await?;
    Ok(Redirect::to(&route!("/{{ module }}/{{ table }}")).into_response())
}
"#;

pub(crate) const BUILTIN_ROUTE_CREATE_TEMPLATE: &str = r#"use axum::response::{IntoResponse, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(user: CurrentUser, v: View) -> Response {
    if !user.can("{{ module }}.{{ table }}.create") {
        return AppError::Forbidden("Missing permission: {{ module }}.{{ table }}.create".into()).into_response();
    }

    v.render("{{ module }}/{{ table }}/create", serde_json::json!({}))
}
"#;

pub(crate) const BUILTIN_ROUTE_EDIT_TEMPLATE: &str = r#"use crate::repositories::{{ name_snake }}_repo::{{ name_pascal }}Repository;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

async fn get(
    State(state): State<AppState>,
    user: CurrentUser,
    v: View,
    Path(id): Path<i32>,
) -> Response {
    if !user.can("{{ module }}.{{ table }}.update") {
        return AppError::Forbidden("Missing permission: {{ module }}.{{ table }}.update".into()).into_response();
    }

    let repo = {{ name_pascal }}Repository::new(state.db.clone());
    let item = match repo.find_by_id(id).await {
        Ok(Some(item)) => item,
        Ok(None) => return AppError::NotFound(format!("{{ name_pascal }} not found: {id}")).into_response(),
        Err(error) => return AppError::Internal(error).into_response(),
    };

    v.render(
        "{{ module }}/{{ table }}/edit",
        serde_json::json!({
            "item": item
        }),
    )
}
"#;

pub(crate) const BUILTIN_ROUTE_ITEM_TEMPLATE: &str = r#"use crate::repositories::{{ name_snake }}_repo::{{ name_pascal }}Repository;
use crate::use_cases::delete_{{ name_snake }}::Delete{{ name_pascal }}UseCase;
use crate::use_cases::update_{{ name_snake }}::{Update{{ name_pascal }}Input, Update{{ name_pascal }}UseCase};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::auth::CurrentUser;
use rwfw_core::error::AppError;
use rwfw_core::view::View;
use rwfw_macros::route;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get).put(put).delete(delete)
}

async fn get(
    State(state): State<AppState>,
    user: CurrentUser,
    v: View,
    Path(id): Path<i32>,
) -> Response {
    if !user.can("{{ module }}.{{ table }}.view") {
        return AppError::Forbidden("Missing permission: {{ module }}.{{ table }}.view".into()).into_response();
    }

    let repo = {{ name_pascal }}Repository::new(state.db.clone());
    let item = match repo.find_by_id(id).await {
        Ok(Some(item)) => item,
        Ok(None) => return AppError::NotFound(format!("{{ name_pascal }} not found: {id}")).into_response(),
        Err(error) => return AppError::Internal(error).into_response(),
    };

    v.render(
        "{{ module }}/{{ table }}/show",
        serde_json::json!({
            "item": item
        }),
    )
}

async fn delete(State(state): State<AppState>, user: CurrentUser, Path(id): Path<i32>) -> Response {
    if !user.can("{{ module }}.{{ table }}.delete") {
        return AppError::Forbidden("Missing permission: {{ module }}.{{ table }}.delete".into()).into_response();
    }

    let repo = {{ name_pascal }}Repository::new(state.db.clone());
    let use_case = Delete{{ name_pascal }}UseCase;

    match use_case.execute(&repo, id).await {
        Ok(()) => Redirect::to(&route!("/{{ module }}/{{ table }}")).into_response(),
        Err(error) => error.into_response(),
    }
}

// The edit form posts with `_method=put` (`rwfw_core::method_override`).
// `Update{{ name_pascal }}Input` has already checked `{{ module }}.{{ table }}.update` and the
// form's rules; a form with errors went back to the edit page.
async fn put(
    State(state): State<AppState>,
    Path(id): Path<i32>,
    input: Update{{ name_pascal }}Input,
) -> Result<Response, AppError> {
    let repo = {{ name_pascal }}Repository::new(state.db.clone());
    Update{{ name_pascal }}UseCase.execute(&repo, id, input).await?;
    Ok(Redirect::to(&route!("/{{ module }}/{{ table }}")).into_response())
}
"#;

// Scaffold page templates are *Tera* sources that render to *MiniJinja*
// templates. Both engines use `{{ }}`/`{% %}`, so MiniJinja runtime tags are
// emitted literally via Tera string output (`{{ "{{" }}` -> `{{`), while
// Tera-time loops/vars (`{% for field in fields %}`, `{{ field.name }}`,
// `{{ module }}`...) expand at generation time.
pub(crate) const BUILTIN_PAGE_INDEX_TEMPLATE: &str = r#"{{ "{%" }} extends "layouts/app.html.j2" {{ "%}" }}
{{ "{%" }} block title {{ "%}" }}{{ "{{" }} t("{{ module }}.{{ table }}.index.title") {{ "}}" }}{{ "{%" }} endblock {{ "%}" }}
{{ "{%" }} block content {{ "%}" }}
<div class="max-w-5xl">
  <div class="mb-8 flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
    <h1 class="text-3xl font-bold text-gray-900">{{ "{{" }} t("{{ module }}.{{ table }}.index.title") {{ "}}" }}</h1>
    <a href="{{ "{{" }} route('/{{ module }}/{{ table }}/create') {{ "}}" }}" class="rounded-md bg-blue-600 px-4 py-2 text-sm font-semibold text-white hover:bg-blue-700">{{ "{{" }} t("{{ module }}.{{ table }}.index.new") {{ "}}" }}</a>
  </div>

  <form method="get" action="{{ "{{" }} route('/{{ module }}/{{ table }}') {{ "}}" }}" class="mb-4 flex gap-3 rounded-lg border bg-white p-4 shadow-sm">
    <input name="q" type="search" value="{{ "{{" }} filters.q | default('') {{ "}}" }}" placeholder="{{ "{{" }} t('{{ module }}.{{ table }}.index.search_placeholder') {{ "}}" }}"
           class="min-w-0 flex-1 rounded-md border border-gray-300 px-3 py-2 text-sm focus:border-blue-500 focus:outline-none">
    <button type="submit" class="rounded-md bg-blue-600 px-4 py-2 text-sm font-semibold text-white hover:bg-blue-700">{{ "{{" }} t("{{ module }}.{{ table }}.index.search") {{ "}}" }}</button>
    {{ "{%" }} if filters.q {{ "%}" }}<a href="{{ "{{" }} route('/{{ module }}/{{ table }}') {{ "}}" }}" class="rounded-md border border-gray-300 px-4 py-2 text-sm font-semibold text-gray-700 hover:bg-gray-50">{{ "{{" }} t("{{ module }}.{{ table }}.index.clear") {{ "}}" }}</a>{{ "{%" }} endif {{ "%}" }}
  </form>

  <div class="overflow-hidden rounded-lg border bg-white shadow-sm">
    <table class="min-w-full divide-y divide-gray-200 text-sm">
      <thead class="bg-gray-50">
        <tr>
{% for field in fields %}          <th class="px-4 py-2 text-left text-xs font-medium uppercase tracking-wider text-gray-500">{{ "{{" }} t("{{ module }}.{{ table }}.fields.{{ field.name }}") {{ "}}" }}</th>
{% endfor %}          <th class="px-4 py-2 text-right text-xs font-medium uppercase tracking-wider text-gray-500">{{ "{{" }} t("{{ module }}.{{ table }}.index.actions") {{ "}}" }}</th>
        </tr>
      </thead>
      <tbody class="divide-y divide-gray-100">
        {{ "{%" }} for item in items {{ "%}" }}
        <tr>
{% for field in fields %}          <td class="px-4 py-2">{{ "{{" }} item.{{ field.name }} | default('') {{ "}}" }}</td>
{% endfor %}          <td class="px-4 py-2 text-right">
            <a href="{{ "{{" }} route('/{{ module }}/{{ table }}/{id}', id=item.id) {{ "}}" }}" class="text-blue-600 hover:underline">{{ "{{" }} t("{{ module }}.{{ table }}.index.view") {{ "}}" }}</a>
            <a href="{{ "{{" }} route('/{{ module }}/{{ table }}/{id}/edit', id=item.id) {{ "}}" }}" class="ml-3 text-blue-600 hover:underline">{{ "{{" }} t("{{ module }}.{{ table }}.index.edit") {{ "}}" }}</a>
            <form method="post" action="{{ "{{" }} route('/{{ module }}/{{ table }}/{id}', id=item.id) {{ "}}" }}" data-turbo-confirm="{{ "{{" }} t('{{ module }}.{{ table }}.index.delete_confirm') {{ "}}" }}" class="ml-3 inline">
              <input type="hidden" name="_csrf" value="{{ "{{" }} csrf_token {{ "}}" }}">
              <input type="hidden" name="_method" value="delete">
              <button type="submit" class="text-red-600 hover:underline">{{ "{{" }} t("{{ module }}.{{ table }}.index.delete") {{ "}}" }}</button>
            </form>
          </td>
        </tr>
        {{ "{%" }} endfor {{ "%}" }}
        {{ "{%" }} if items | length == 0 {{ "%}" }}
        <tr><td class="px-4 py-6 text-gray-500" colspan="{{ fields_colspan }}">{{ "{{" }} t("{{ module }}.{{ table }}.index.empty") {{ "}}" }}</td></tr>
        {{ "{%" }} endif {{ "%}" }}
      </tbody>
    </table>
  </div>

  {{ "{%" }} if pagination.total_pages > 1 {{ "%}" }}
  <div class="mt-6 flex items-center justify-between text-sm">
    {{ "{%" }} if pagination.page > 1 {{ "%}" }}<a href="{{ "{{" }} route('/{{ module }}/{{ table }}', page=pagination.page - 1, q=filters.q or none) {{ "}}" }}" class="rounded-md border border-gray-300 px-3 py-2 font-semibold text-gray-700 hover:bg-gray-50">{{ "{{" }} t("{{ module }}.{{ table }}.index.previous") {{ "}}" }}</a>{{ "{%" }} else {{ "%}" }}<span></span>{{ "{%" }} endif {{ "%}" }}
    <span class="text-gray-500">{{ "{{" }} t("{{ module }}.{{ table }}.index.page", page=pagination.page, pages=pagination.total_pages) {{ "}}" }}</span>
    {{ "{%" }} if pagination.page < pagination.total_pages {{ "%}" }}<a href="{{ "{{" }} route('/{{ module }}/{{ table }}', page=pagination.page + 1, q=filters.q or none) {{ "}}" }}" class="rounded-md border border-gray-300 px-3 py-2 font-semibold text-gray-700 hover:bg-gray-50">{{ "{{" }} t("{{ module }}.{{ table }}.index.next") {{ "}}" }}</a>{{ "{%" }} else {{ "%}" }}<span></span>{{ "{%" }} endif {{ "%}" }}
  </div>
  {{ "{%" }} endif {{ "%}" }}
</div>
{{ "{%" }} endblock {{ "%}" }}
"#;

pub(crate) const BUILTIN_FORM_TEMPLATE: &str = r#"{{ '{#' }} Live validation (data-controller="precognition"): each field shows its error as the user
   leaves it, in its [data-precognition-error-for] element, and its border swaps between
   data-valid-class and data-invalid-class. {{ '#}' }}
<form method="post" action="{{ "{{" }} action {{ "}}" }}" data-controller="precognition" class="space-y-5 rounded-lg border border-gray-200 bg-white p-6 shadow-sm">
  <input type="hidden" name="_csrf" value="{{ "{{" }} csrf_token {{ "}}" }}">
  {{ "{%" }} if method {{ "%}" }}<input type="hidden" name="_method" value="{{ "{{" }} method {{ "}}" }}">{{ "{%" }} endif {{ "%}" }}
{% for field in fields %}{% if field.is_bool %}  <label class="flex items-center gap-3 rounded-md border border-gray-200 px-4 py-3">
    <input id="{{ field.name }}" name="{{ field.name }}" type="checkbox" value="on"
           {{ "{%" }} if (old.{{ field.name }} is defined) if old else item.{{ field.name }} {{ "%}" }}checked{{ "{%" }} endif {{ "%}" }}
           aria-describedby="{{ field.name }}-error"{{ "{%" }} if errors.{{ field.name }} {{ "%}" }} aria-invalid="true"{{ "{%" }} endif {{ "%}" }}
           class="h-4 w-4 rounded border-gray-300 text-blue-600 focus:ring-blue-500">
    <span class="text-sm font-medium text-gray-800">{{ "{{" }} t("{{ module }}.{{ table }}.fields.{{ field.name }}") {{ "}}" }}{% if field.optional %} <span class="text-xs font-normal text-gray-500">{{ "{{" }} t("{{ module }}.{{ table }}.form.optional") {{ "}}" }}</span>{% endif %}</span>
  </label>
  <p id="{{ field.name }}-error" data-precognition-error-for="{{ field.name }}" class="text-sm text-red-600"{{ "{%" }} if not errors.{{ field.name }} {{ "%}" }} hidden{{ "{%" }} endif {{ "%}" }}>{{ "{{" }} errors.{{ field.name }} {{ "}}" }}</p>
{% else %}  <div>
    <label for="{{ field.name }}" class="mb-1 block text-sm font-medium text-gray-700">{{ "{{" }} t("{{ module }}.{{ table }}.fields.{{ field.name }}") {{ "}}" }}{% if field.optional %} <span class="text-xs font-normal text-gray-500">{{ "{{" }} t("{{ module }}.{{ table }}.form.optional") {{ "}}" }}</span>{% endif %}</label>
{% if field.is_text %}    <textarea id="{{ field.name }}" name="{{ field.name }}" rows="6"
              aria-describedby="{{ field.name }}-error"{{ "{%" }} if errors.{{ field.name }} {{ "%}" }} aria-invalid="true"{{ "{%" }} endif {{ "%}" }}
              data-invalid-class="border-rose-300" data-valid-class="border-gray-300"
              class="w-full rounded-md border {{ "{%" }} if errors.{{ field.name }} {{ "%}" }}border-rose-300{{ "{%" }} else {{ "%}" }}border-gray-300{{ "{%" }} endif {{ "%}" }} px-3 py-2 text-sm focus:border-blue-500 focus:outline-none">{{ "{{" }} old.{{ field.name }} | default(item.{{ field.name }}) | default('') {{ "}}" }}</textarea>
{% else %}    <input id="{{ field.name }}" name="{{ field.name }}" type="{{ field.input_type }}"{% if field.has_input_step %} step="{{ field.input_step }}"{% endif %}
           value="{{ "{{" }} old.{{ field.name }} | default(item.{{ field.name }}) | default('') {{ "}}" }}"
           aria-describedby="{{ field.name }}-error"{{ "{%" }} if errors.{{ field.name }} {{ "%}" }} aria-invalid="true"{{ "{%" }} endif {{ "%}" }}
           data-invalid-class="border-rose-300" data-valid-class="border-gray-300"
           class="w-full rounded-md border {{ "{%" }} if errors.{{ field.name }} {{ "%}" }}border-rose-300{{ "{%" }} else {{ "%}" }}border-gray-300{{ "{%" }} endif {{ "%}" }} px-3 py-2 text-sm focus:border-blue-500 focus:outline-none">
{% endif %}    <p id="{{ field.name }}-error" data-precognition-error-for="{{ field.name }}" class="mt-1 text-sm text-red-600"{{ "{%" }} if not errors.{{ field.name }} {{ "%}" }} hidden{{ "{%" }} endif {{ "%}" }}>{{ "{{" }} errors.{{ field.name }} {{ "}}" }}</p>
  </div>
{% endif %}{% endfor %}  <div class="flex items-center gap-3 pt-2">
    <button type="submit" data-turbo-submits-with="{{ "{{" }} t('{{ module }}.{{ table }}.form.submitting') {{ "}}" }}" class="rounded-md bg-blue-600 px-4 py-2 text-sm font-semibold text-white hover:bg-blue-700 disabled:opacity-60">{{ "{{" }} submit_label {{ "}}" }}</button>
    <a href="{{ "{{" }} route('/{{ module }}/{{ table }}') {{ "}}" }}" class="rounded-md border border-gray-300 px-4 py-2 text-sm font-semibold text-gray-700 hover:bg-gray-50">{{ "{{" }} t("{{ module }}.{{ table }}.form.cancel") {{ "}}" }}</a>
  </div>
</form>
"#;

pub(crate) const BUILTIN_PAGE_CREATE_TEMPLATE: &str = r#"{{ "{%" }} extends "layouts/app.html.j2" {{ "%}" }}
{{ "{%" }} block title {{ "%}" }}{{ "{{" }} t("{{ module }}.{{ table }}.create.title") {{ "}}" }}{{ "{%" }} endblock {{ "%}" }}
{{ "{%" }} block content {{ "%}" }}
<div class="max-w-3xl">
  <div class="mb-8">
    <h1 class="text-3xl font-bold text-gray-900">{{ "{{" }} t("{{ module }}.{{ table }}.create.title") {{ "}}" }}</h1>
  </div>
  {{ "{%" }} set action = route('/{{ module }}/{{ table }}') {{ "%}" }}
  {{ "{%" }} set submit_label = t("{{ module }}.{{ table }}.create.submit") {{ "%}" }}
  {{ "{%" }} include "{{ module }}/{{ table }}/_form.html.j2" {{ "%}" }}
</div>
{{ "{%" }} endblock {{ "%}" }}
"#;

pub(crate) const BUILTIN_PAGE_EDIT_TEMPLATE: &str = r#"{{ "{%" }} extends "layouts/app.html.j2" {{ "%}" }}
{{ "{%" }} block title {{ "%}" }}{{ "{{" }} t("{{ module }}.{{ table }}.edit.title") {{ "}}" }}{{ "{%" }} endblock {{ "%}" }}
{{ "{%" }} block content {{ "%}" }}
<div class="max-w-3xl">
  <div class="mb-8">
    <h1 class="text-3xl font-bold text-gray-900">{{ "{{" }} t("{{ module }}.{{ table }}.edit.title") {{ "}}" }}</h1>
  </div>
  {{ "{%" }} set action = route('/{{ module }}/{{ table }}/{id}', id=item.id) {{ "%}" }}
  {{ "{%" }} set method = "put" {{ "%}" }}
  {{ "{%" }} set submit_label = t("{{ module }}.{{ table }}.edit.submit") {{ "%}" }}
  {{ "{%" }} include "{{ module }}/{{ table }}/_form.html.j2" {{ "%}" }}
</div>
{{ "{%" }} endblock {{ "%}" }}
"#;

pub(crate) const BUILTIN_PAGE_SHOW_TEMPLATE: &str = r#"{{ "{%" }} extends "layouts/app.html.j2" {{ "%}" }}
{{ "{%" }} block title {{ "%}" }}{{ "{{" }} t("{{ module }}.{{ table }}.show.title", id=item.id) {{ "}}" }}{{ "{%" }} endblock {{ "%}" }}
{{ "{%" }} block content {{ "%}" }}
<div class="max-w-3xl">
  <div class="mb-8 flex items-start justify-between gap-4">
    <h1 class="text-3xl font-bold text-gray-900">{{ "{{" }} t("{{ module }}.{{ table }}.show.title", id=item.id) {{ "}}" }}</h1>
    <div class="flex gap-3">
      <a href="{{ "{{" }} route('/{{ module }}/{{ table }}') {{ "}}" }}" class="rounded-md border border-gray-300 px-4 py-2 text-sm font-semibold text-gray-700 hover:bg-gray-50">{{ "{{" }} t("{{ module }}.{{ table }}.show.back") {{ "}}" }}</a>
      <a href="{{ "{{" }} route('/{{ module }}/{{ table }}/{id}/edit', id=item.id) {{ "}}" }}" class="rounded-md bg-blue-600 px-4 py-2 text-sm font-semibold text-white hover:bg-blue-700">{{ "{{" }} t("{{ module }}.{{ table }}.show.edit") {{ "}}" }}</a>
    </div>
  </div>

  <dl class="overflow-hidden rounded-lg border border-gray-200 bg-white shadow-sm">
{% for field in fields %}    <div class="border-b border-gray-100 px-6 py-4 last:border-b-0">
      <dt class="text-xs font-semibold uppercase tracking-wider text-gray-500">{{ "{{" }} t("{{ module }}.{{ table }}.fields.{{ field.name }}") {{ "}}" }}</dt>
      <dd class="mt-2 whitespace-pre-wrap text-sm text-gray-900">{{ "{{" }} item.{{ field.name }} | default('') {{ "}}" }}</dd>
    </div>
{% endfor %}  </dl>

  <form method="post" action="{{ "{{" }} route('/{{ module }}/{{ table }}/{id}', id=item.id) {{ "}}" }}" data-turbo-confirm="{{ "{{" }} t('{{ module }}.{{ table }}.show.delete_confirm') {{ "}}" }}" class="mt-6">
    <input type="hidden" name="_csrf" value="{{ "{{" }} csrf_token {{ "}}" }}">
    <input type="hidden" name="_method" value="delete">
    <button type="submit" class="rounded-md border border-red-200 px-4 py-2 text-sm font-semibold text-red-600 hover:bg-red-50">{{ "{{" }} t("{{ module }}.{{ table }}.show.delete") {{ "}}" }}</button>
  </form>
</div>
{{ "{%" }} endblock {{ "%}" }}
"#;

fn upsert_resource_permissions(lib_path: &Path, context: &ResourceContext) -> anyhow::Result<()> {
    let mut content = fs::read_to_string(lib_path)?;
    let permissions = [
        ("view", format!("View {}", context.table)),
        ("create", format!("Create {}", context.table)),
        ("update", format!("Update {}", context.table)),
        ("delete", format!("Delete {}", context.table)),
    ];

    let mut entries = String::new();
    for (action, description) in permissions {
        let name = format!("{}.{}.{}", context.module, context.table, action);
        if content.contains(&name) {
            continue;
        }
        entries.push_str(&format!(
            "            rwfw_core::auth::Permission::new(\"{name}\", \"{description}\"),\n"
        ));
    }

    if entries.is_empty() {
        return Ok(());
    }

    if !content.contains("fn permissions(&self)") {
        let marker = "    fn nav_items(&self)";
        let index = content
            .find(marker)
            .with_context(|| format!("nav_items marker not found in {}", lib_path.display()))?;
        let block = "    fn permissions(&self) -> Vec<rwfw_core::auth::Permission> {\n        vec![\n        ]\n    }\n\n";
        content.insert_str(index, block);
    }

    let fn_index = content
        .find("fn permissions(&self)")
        .with_context(|| format!("permissions function not found in {}", lib_path.display()))?;
    upsert_entries_into_permissions_vec(&mut content, fn_index, &entries)
        .with_context(|| format!("updating permissions vec in {}", lib_path.display()))?;
    fs::write(lib_path, content)?;
    Ok(())
}

fn upsert_entries_into_permissions_vec(
    content: &mut String,
    fn_index: usize,
    entries: &str,
) -> anyhow::Result<()> {
    let vec_relative_index = content[fn_index..]
        .find("vec![")
        .ok_or_else(|| anyhow::anyhow!("permissions vec![] not found"))?;
    let vec_start = fn_index + vec_relative_index;
    let inner_start = vec_start + "vec![".len();
    let vec_end = find_matching_bracket(content, inner_start - 1)
        .ok_or_else(|| anyhow::anyhow!("permissions vec![] closing bracket not found"))?;
    let existing = content[inner_start..vec_end].trim();

    let mut replacement = String::from("vec![\n");
    if !existing.is_empty() {
        if existing.contains('\n') {
            replacement.push_str(existing.trim_end());
            replacement.push('\n');
        } else {
            replacement.push_str("            ");
            replacement.push_str(existing.trim_end_matches(','));
            replacement.push_str(",\n");
        }
    }
    replacement.push_str(entries);
    replacement.push_str("        ]");

    content.replace_range(vec_start..=vec_end, &replacement);
    Ok(())
}

fn find_matching_bracket(content: &str, open_index: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut depth = 0usize;

    for (index, byte) in bytes.iter().enumerate().skip(open_index) {
        match byte {
            b'[' => depth += 1,
            b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }

    None
}

pub(crate) const BUILTIN_MODEL_TEMPLATE: &str = r#"use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "{{ table_name }}")]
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
"#;

/// The table has the module's prefix and no schema, so the SQLite twin below can make it
/// too (`docs/MODULES.md`).
pub(crate) const BUILTIN_MIGRATION_TEMPLATE: &str = r#"CREATE TABLE IF NOT EXISTS {{ table_name }} (
    id SERIAL PRIMARY KEY,
{% for field in fields %}    {{ field.name }} {{ field.sql_type }},
{% endfor %}    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
"#;

/// The down of a generated table, the same on both databases (R15).
pub(crate) const BUILTIN_MIGRATION_DOWN_TEMPLATE: &str = "DROP TABLE IF EXISTS {{ table_name }};\n";

pub(crate) const BUILTIN_MIGRATION_SQLITE_TEMPLATE: &str = r#"CREATE TABLE IF NOT EXISTS {{ table_name }} (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
{% for field in fields %}    {{ field.name }} {{ field.sqlite_type }},
{% endfor %}    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now'))
);
"#;

pub(crate) const BUILTIN_FACTORY_TEMPLATE: &str = r#"use rwfw_core::testing::Factory;
{% if factory_sentence %}use rwfw_core::testing::fake::faker::lorem::en::Sentence;
{% endif %}{% if factory_paragraph %}use rwfw_core::testing::fake::faker::lorem::en::Paragraph;
{% endif %}
use crate::models::{{ name_snake }}::{{ name_pascal }};

/// A {{ name_snake }} with sample data, for tests (`rwfw docs testing`):
///
/// ```ignore
/// let {{ name_snake }} = {{ name_pascal }}Factory::new().create(&app).await;
/// ```
#[derive(Clone, Debug, Factory)]
#[factory(model = {{ name_pascal }}, timestamps)]
pub struct {{ name_pascal }}Factory {
{% for field in fields %}{% if field.factory_attr %}    {{ field.factory_attr }}
{% endif %}    pub {{ field.name }}: {{ field.owned_rust_type }},
{% endfor %}}
"#;

pub(crate) const BUILTIN_TEST_TEMPLATE: &str = r#"//! {{ name_pascal }} of the {{ module }} module: the pages and forms of `rwfw generate scaffold`,
//! on the factory it wrote (`rwfw docs testing`).

use {{ module_crate }}::factories::{{ name_pascal }}Factory;
use rwfw_core::testing::{TestApp, UserFactory};

const INDEX: &str = "/{{ module }}/{{ table }}";

fn page(id: i32) -> String {
    format!("{INDEX}/{id}")
}

#[rwfw_macros::test]
async fn the_list_shows_the_{{ table }}(app: TestApp) {
    let items = {{ name_pascal }}Factory::new().create_many(&app, 2).await;
    app.sign_in_admin().await;

    let mut list = app.get(INDEX).await.assert_ok();
    for item in &items {
        list = list.assert_select(&format!("a[href='{}']", page(item.id)));
    }
}

#[rwfw_macros::test]
async fn a_{{ name_snake }}_has_its_page(app: TestApp) {
    let item = {{ name_pascal }}Factory::new().create(&app).await;
    app.sign_in_admin().await;

    app.get(&page(item.id))
        .await
        .assert_ok(){% if display_field %}
        .assert_see_text(&item.{{ display_field.name }}){% endif %};
}

#[rwfw_macros::test]
async fn the_form_creates_a_{{ name_snake }}(app: TestApp) {
    app.sign_in_admin().await;

    let form: &[(&str, &str)] = &[
{% for field in fields %}        ("{{ field.name }}", "{{ field.form_value }}"),
{% endfor %}    ];
    app.post(INDEX).form(form).await.assert_redirect(INDEX);
    app.assert_database_count("{{ table_name }}", 1).await;
{% if display_field %}    app.assert_database_has(
        "{{ table_name }}",
        serde_json::json!({ "{{ display_field.name }}": "{{ display_field.form_value }}" }),
    )
    .await;
{% endif %}}
{% if required_field %}
#[rwfw_macros::test]
async fn the_form_goes_back_with_the_errors(app: TestApp) {
    app.sign_in_admin().await;
    let create = format!("{INDEX}/create");

    let form: &[(&str, &str)] = &[
{% for field in fields %}        ("{{ field.name }}", "{% if field.name != required_field.name %}{{ field.form_value }}{% endif %}"),
{% endfor %}    ];
    app.post(INDEX)
        .from(&create)
        .form(form)
        .await
        .assert_redirect(&create)
        .assert_errors(&["{{ required_field.name }}"]);
    app.assert_database_count("{{ table_name }}", 0).await;
}
{% endif %}
#[rwfw_macros::test]
async fn the_form_updates_a_{{ name_snake }}(app: TestApp) {
    let item = {{ name_pascal }}Factory::new().create(&app).await;
    app.sign_in_admin().await;

    let form: &[(&str, &str)] = &[
{% for field in fields %}        ("{{ field.name }}", "{{ field.changed_value }}"),
{% endfor %}    ];
    app.put(&page(item.id)).form(form).await.assert_redirect(INDEX);
{% if display_field %}    app.assert_database_has(
        "{{ table_name }}",
        serde_json::json!({ "id": item.id, "{{ display_field.name }}": "{{ display_field.changed_value }}" }),
    )
    .await;
{% endif %}}

#[rwfw_macros::test]
async fn delete_removes_the_{{ name_snake }}(app: TestApp) {
    let item = {{ name_pascal }}Factory::new().create(&app).await;
    app.sign_in_admin().await;

    app.delete(&page(item.id)).await.assert_redirect(INDEX);
    app.assert_database_missing("{{ table_name }}", serde_json::json!({ "id": item.id }))
        .await;
}

#[rwfw_macros::test]
async fn a_user_without_the_permission_is_refused(app: TestApp) {
    let user = UserFactory::new().create(&app).await;
    app.sign_in(user.id).await;

    app.get(INDEX).await.assert_forbidden();
}
"#;

fn upsert_models_mod(path: &Path, snake: &str, pascal: &str) -> anyhow::Result<()> {
    let mut content = if path.exists() {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    let module_line = format!("pub mod {snake};\n");
    let export_line = format!("pub use {snake}::{pascal};\n");
    if !content.contains(&module_line) {
        content.push_str(&module_line);
    }
    if !content.contains(&export_line) {
        content.push_str(&export_line);
    }
    fs::write(path, content)?;
    Ok(())
}

fn upsert_migrations_mod(
    path: &Path,
    version: &str,
    name: &str,
    file: &str,
    sqlite_file: Option<&str>,
    down_file: Option<&str>,
) -> anyhow::Result<()> {
    let mut content = if path.exists() {
        fs::read_to_string(path)?
    } else {
        "use rwfw_core::migration::Migration;\n\npub fn migrations() -> Vec<Migration> {\n    vec![\n    ]\n}\n".to_string()
    };

    if content.contains(version) {
        return Ok(());
    }

    let mut entry = match sqlite_file {
        Some(sqlite_file) => format!(
            "        Migration::with_sqlite(\n            \"{version}\",\n            \"{name}\",\n            \
             include_str!(\"{file}\"),\n            include_str!(\"{sqlite_file}\"),\n        )"
        ),
        None => {
            format!("        Migration::new(\"{version}\", \"{name}\", include_str!(\"{file}\"))")
        }
    };
    if let Some(down_file) = down_file {
        entry.push_str(&format!("\n        .down(include_str!(\"{down_file}\"))"));
    }
    entry.push_str(",\n");
    if let Some(index) = content.find("    ]") {
        content.insert_str(index, &entry);
    } else if let Some(index) = content.rfind("]\n}") {
        content.insert_str(index, &format!(",\n{entry}    "));
    } else {
        anyhow::bail!("migration marker not found in {}", path.display());
    }
    fs::write(path, content)?;
    Ok(())
}

fn add_module_decl(lib_path: &Path, module: &str) -> anyhow::Result<()> {
    let mut content = fs::read_to_string(lib_path)?;
    let line = format!("pub mod {module};\n");
    if !content.contains(&line) {
        content.insert_str(0, &line);
    }
    fs::write(lib_path, content)?;
    Ok(())
}

/// `#[cfg(feature = "<feature>")] pub mod <module>;` at the top of `lib.rs`, once.
fn add_cfg_module_decl(lib_path: &Path, module: &str, feature: &str) -> anyhow::Result<()> {
    let mut content = fs::read_to_string(lib_path)?;
    if !content.contains(&format!("pub mod {module};")) {
        content.insert_str(
            0,
            &format!("#[cfg(feature = \"{feature}\")]\npub mod {module};\n"),
        );
        fs::write(lib_path, content)?;
    }
    Ok(())
}

/// `mod <name>; pub use <name>::{<Name>Factory, <Name>FactoryBuilder};` in
/// `factories/mod.rs`.
fn upsert_factories_mod(path: &Path, snake: &str, pascal: &str) -> anyhow::Result<()> {
    let mut content = if path.exists() {
        fs::read_to_string(path)?
    } else {
        "//! The module's factories, for tests: on with the `testing` feature of the module.\n\n"
            .to_string()
    };
    let line =
        format!("mod {snake};\npub use {snake}::{{{pascal}Factory, {pascal}FactoryBuilder}};\n");
    if !content.contains(&format!("mod {snake};")) {
        content.push_str(&line);
        fs::write(path, content)?;
    }
    Ok(())
}

fn upsert_mod_decl(path: &Path, module: &str) -> anyhow::Result<()> {
    let mut content = if path.exists() {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    let line = format!("pub mod {module};\n");
    if !content.contains(&line) {
        content.push_str(&line);
    }
    fs::write(path, content)?;
    Ok(())
}

fn ensure_module_dependency(cargo_toml: &Path, line: &str) -> anyhow::Result<()> {
    crate::commands::manifest::add_dependency(cargo_toml, line)
}

fn write_new(path: &Path, content: &str) -> anyhow::Result<()> {
    if path.exists() {
        anyhow::bail!("File already exists: {}", path.display());
    }
    fs::write(path, content)?;
    Ok(())
}

fn parse_fields(value: &str) -> anyhow::Result<Vec<Field>> {
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (raw_name, raw_kind) = part
                .split_once(':')
                .with_context(|| format!("field must use name:type syntax: {part}"))?;
            let optional = raw_name.ends_with('?') || raw_kind.ends_with('?');
            let raw_name = raw_name.trim_end_matches('?');
            let raw_kind = raw_kind.trim_end_matches('?');
            let name = to_snake(raw_name);
            let kind = normalize_kind(raw_kind)?;
            let is_bool = matches!(kind.as_str(), "bool" | "boolean");
            let is_datetime = matches!(kind.as_str(), "datetime" | "timestamp");
            let is_date = kind == "date";
            let is_decimal = matches!(kind.as_str(), "decimal" | "float");
            let is_number = matches!(kind.as_str(), "int" | "integer");
            let is_uuid = kind == "uuid";
            let is_searchable = matches!(kind.as_str(), "string" | "text");
            let input_step = input_step(&kind).to_string();
            let has_input_step = !input_step.is_empty();
            let title = to_title(&name);
            Ok(Field {
                sqlite_type: sqlite_type(&kind, optional),
                factory_attr: factory_attr(&name, &kind, optional),
                form_value: form_value(&kind, &title, false),
                changed_value: form_value(&kind, &title, true),
                rust_type: rust_type(&kind, optional),
                sql_type: sql_type(&kind, optional),
                input_type: input_type(&kind).to_string(),
                input_rust_type: input_rust_type(&kind, optional),
                owned_rust_type: owned_rust_type(&kind, optional),
                title,
                column_variant: to_pascal(&name),
                optional,
                is_text: kind == "text",
                is_bool,
                is_datetime,
                is_date,
                is_decimal,
                is_number,
                is_uuid,
                is_searchable,
                input_step,
                has_input_step,
                name,
                kind,
            })
        })
        .collect()
}

fn normalize_kind(kind: &str) -> anyhow::Result<String> {
    let kind = kind.trim();
    match kind {
        "string" | "text" | "int" | "integer" | "decimal" | "float" | "bool" | "boolean"
        | "uuid" | "date" | "datetime" | "timestamp" => Ok(kind.to_string()),
        _ => anyhow::bail!("Unsupported field type: {kind}"),
    }
}

fn rust_type(kind: &str, optional: bool) -> String {
    let base = match kind {
        "string" | "text" => "String",
        "int" | "integer" => "i32",
        "decimal" | "float" => "f64",
        "bool" | "boolean" => "bool",
        "uuid" => "Uuid",
        "date" => "Date",
        "datetime" | "timestamp" => "DateTimeWithTimeZone",
        _ => "String",
    };
    if optional {
        format!("Option<{base}>")
    } else {
        base.to_string()
    }
}

fn sql_type(kind: &str, optional: bool) -> String {
    let base = match kind {
        "string" => "VARCHAR(255)",
        "text" => "TEXT",
        "int" | "integer" => "INTEGER",
        "decimal" | "float" => "DOUBLE PRECISION",
        "bool" | "boolean" => "BOOLEAN",
        "uuid" => "UUID",
        "date" => "DATE",
        "datetime" | "timestamp" => "TIMESTAMPTZ",
        _ => "VARCHAR(255)",
    };
    if optional {
        base.to_string()
    } else if matches!(kind, "bool" | "boolean") {
        format!("{base} NOT NULL DEFAULT FALSE")
    } else {
        format!("{base} NOT NULL")
    }
}

fn sqlite_type(kind: &str, optional: bool) -> String {
    let base = match kind {
        "int" | "integer" | "bool" | "boolean" => "INTEGER",
        "decimal" | "float" => "REAL",
        _ => "TEXT",
    };
    if optional {
        base.to_string()
    } else if matches!(kind, "bool" | "boolean") {
        format!("{base} NOT NULL DEFAULT 0")
    } else {
        format!("{base} NOT NULL")
    }
}

/// The builder's own methods: a field with one of these names gets `setter = with_<name>`.
const FACTORY_BUILDER_METHODS: &[&str] = &["state", "sequence", "make", "create", "create_many"];

/// The sample value of a field in the generated factory. An optional field starts empty.
fn factory_attr(name: &str, kind: &str, optional: bool) -> String {
    let mut parts = Vec::new();
    if !optional {
        parts.push(match kind {
            "string" => "fake = Sentence(1..4)".to_string(),
            "text" => "fake = Paragraph(1..3)".to_string(),
            "int" | "integer" => "fake = 1..1000".to_string(),
            "decimal" | "float" => "fake = 1.0..1000.0".to_string(),
            "date" => "default = rwfw_core::clock::now().date_naive()".to_string(),
            "datetime" | "timestamp" => {
                "default = rwfw_core::clock::now().fixed_offset()".to_string()
            }
            _ => "fake".to_string(),
        });
    }
    if FACTORY_BUILDER_METHODS.contains(&name) {
        parts.push(format!("setter = with_{name}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("#[factory({})]", parts.join(", "))
    }
}

/// A valid form value of a field for the generated test; `changed` gives another text for
/// the update.
fn form_value(kind: &str, title: &str, changed: bool) -> String {
    let word = if changed { "Changed" } else { "Sample" };
    match kind {
        "string" => format!("{word} {}", title.to_lowercase()),
        "text" => format!("{word} {} for the test.", title.to_lowercase()),
        "int" | "integer" => if changed { "43" } else { "42" }.to_string(),
        "decimal" | "float" => if changed { "13.5" } else { "12.5" }.to_string(),
        "bool" | "boolean" => "on".to_string(),
        "uuid" => "0b6f1c1e-7e5a-4c5e-9d1a-2f3b4c5d6e7f".to_string(),
        "date" => "2026-12-09".to_string(),
        _ => "2026-12-09T10:30".to_string(),
    }
}

fn input_type(kind: &str) -> &'static str {
    match kind {
        "int" | "integer" | "decimal" | "float" => "number",
        "date" => "date",
        "datetime" | "timestamp" => "datetime-local",
        "uuid" | "string" | "text" => "text",
        "bool" | "boolean" => "checkbox",
        _ => "text",
    }
}

fn input_rust_type(kind: &str, _optional: bool) -> String {
    match kind {
        "bool" | "boolean" => "bool",
        _ => "String",
    }
    .to_string()
}

fn input_step(kind: &str) -> &'static str {
    match kind {
        "decimal" | "float" => "any",
        _ => "",
    }
}

fn owned_rust_type(kind: &str, optional: bool) -> String {
    let base = match kind {
        "string" | "text" => "String",
        "int" | "integer" => "i32",
        "decimal" | "float" => "f64",
        "bool" | "boolean" => "bool",
        "uuid" => "uuid::Uuid",
        "date" => "chrono::NaiveDate",
        "datetime" | "timestamp" => "chrono::DateTime<chrono::FixedOffset>",
        _ => "String",
    };
    if optional {
        format!("Option<{base}>")
    } else {
        base.to_string()
    }
}

/// A new migration version: the UTC date and time (`20261209153000`), as the guide and the apps
/// write them, a second later while the module already has that one. The order the migrations
/// run in is the order of the list, not of the versions.
fn migration_version(module_dir: &Path) -> String {
    let existing = fs::read_to_string(module_dir.join("src/migrations/mod.rs")).unwrap_or_default();
    let mut at = chrono::Utc::now();
    loop {
        let version = at.format("%Y%m%d%H%M%S").to_string();
        if !existing.contains(&format!("\"{version}\"")) {
            return version;
        }
        at += chrono::Duration::seconds(1);
    }
}

fn pluralize(value: &str) -> String {
    if value.ends_with('s') {
        value.to_string()
    } else {
        format!("{value}s")
    }
}

fn to_snake(value: &str) -> String {
    value
        .trim()
        .chars()
        .enumerate()
        .fold(String::new(), |mut acc, (index, c)| {
            if c.is_ascii_uppercase() {
                if index > 0 {
                    acc.push('_');
                }
                acc.push(c.to_ascii_lowercase());
            } else if c.is_ascii_alphanumeric() {
                acc.push(c.to_ascii_lowercase());
            } else if !acc.ends_with('_') {
                acc.push('_');
            }
            acc
        })
        .trim_matches('_')
        .to_string()
}

fn to_kebab(value: &str) -> String {
    to_snake(value).replace('_', "-")
}

fn to_pascal(value: &str) -> String {
    value
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect()
}

fn to_title(value: &str) -> String {
    value
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELDS: &str = "name:string summary:text? description:text active:bool price:decimal \
                          available_on:date published_at:datetime stock:int state:string";

    fn product() -> (ResourceContext, Vec<Field>) {
        let context = ResourceContext {
            module: "shop-admin".into(),
            module_dir: PathBuf::from("crates/modules/shop-admin"),
            snake: "product".into(),
            pascal: "Product".into(),
            table: "products".into(),
            table_name: "shop_admin_products".into(),
        };
        (context, parse_fields(FIELDS).unwrap())
    }

    fn render(template: &str) -> String {
        let (context, fields) = product();
        render_builtin_resource_template("t", &context, Some("1"), &fields, template).unwrap()
    }

    #[test]
    fn the_table_has_the_module_prefix_and_no_schema() {
        let model = render(BUILTIN_MODEL_TEMPLATE);
        assert!(
            model.contains(r#"#[sea_orm(table_name = "shop_admin_products")]"#),
            "{model}"
        );
        assert!(!model.contains("schema_name"), "{model}");

        let postgres = render(BUILTIN_MIGRATION_TEMPLATE);
        assert!(postgres.starts_with("CREATE TABLE IF NOT EXISTS shop_admin_products ("));
        assert!(!postgres.contains("CREATE SCHEMA"), "{postgres}");
        assert!(
            postgres.contains("price DOUBLE PRECISION NOT NULL"),
            "{postgres}"
        );
    }

    #[test]
    fn the_sqlite_twin_speaks_sqlite() {
        let sqlite = render(BUILTIN_MIGRATION_SQLITE_TEMPLATE);
        for token in [
            "SERIAL",
            "TIMESTAMPTZ",
            "CREATE SCHEMA",
            "NOW()",
            "BOOLEAN",
            " UUID",
        ] {
            assert!(!sqlite.contains(token), "`{token}` in {sqlite}");
        }
        for line in [
            "id INTEGER PRIMARY KEY AUTOINCREMENT,",
            "name TEXT NOT NULL,",
            "summary TEXT,",
            "active INTEGER NOT NULL DEFAULT 0,",
            "price REAL NOT NULL,",
            "available_on TEXT NOT NULL,",
            "stock INTEGER NOT NULL,",
            "created_at TEXT NOT NULL DEFAULT (strftime(",
        ] {
            assert!(sqlite.contains(line), "`{line}` in {sqlite}");
        }
    }

    #[test]
    fn the_factory_has_a_sample_for_each_type() {
        let factory = render(BUILTIN_FACTORY_TEMPLATE);
        for line in [
            "use rwfw_core::testing::fake::faker::lorem::en::Sentence;",
            "use rwfw_core::testing::fake::faker::lorem::en::Paragraph;",
            "use crate::models::product::Product;",
            "#[factory(model = Product, timestamps)]",
            "pub struct ProductFactory {",
            "    #[factory(fake = Sentence(1..4))]\n    pub name: String,",
            // An optional field starts empty.
            "\n    pub summary: Option<String>,",
            "    #[factory(fake = Paragraph(1..3))]\n    pub description: String,",
            "    #[factory(fake)]\n    pub active: bool,",
            "    #[factory(fake = 1.0..1000.0)]\n    pub price: f64,",
            "#[factory(default = rwfw_core::clock::now().date_naive())]\n    pub available_on: chrono::NaiveDate,",
            "#[factory(default = rwfw_core::clock::now().fixed_offset())]",
            "    #[factory(fake = 1..1000)]\n    pub stock: i32,",
            // A field named like a method of the builder gets a setter of another name.
            "    #[factory(fake = Sentence(1..4), setter = with_state)]\n    pub state: String,",
        ] {
            assert!(factory.contains(line), "`{line}` in {factory}");
        }
        assert!(!factory.contains("#[factory(fake = Sentence(1..4))]\n    pub summary"));
    }

    #[test]
    fn the_test_uses_the_factory_and_the_module_crate() {
        let test = render(BUILTIN_TEST_TEMPLATE);
        for line in [
            "use mod_shop_admin::factories::ProductFactory;",
            "const INDEX: &str = \"/shop-admin/products\";",
            "async fn the_list_shows_the_products(app: TestApp)",
            ".assert_see_text(&item.name)",
            "(\"name\", \"Sample name\"),",
            "(\"active\", \"on\"),",
            "(\"available_on\", \"2026-12-09\"),",
            "app.assert_database_count(\"shop_admin_products\", 1).await;",
            // The errors test leaves the first required field empty, and only that one.
            "(\"name\", \"\"),\n        (\"summary\", \"Sample summary for the test.\"),",
            ".assert_errors(&[\"name\"]);",
            "\"id\": item.id, \"name\": \"Changed name\"",
        ] {
            assert!(test.contains(line), "`{line}` in {test}");
        }
    }

    #[test]
    fn a_project_migration_template_without_a_twin_skips_sqlite() {
        let dir = std::env::temp_dir().join(format!("rwfw-templates-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(
            writes_sqlite_migration(&dir),
            "no templates: the built-in ones"
        );

        fs::write(dir.join("migration.sql.tera"), "CREATE SCHEMA x;").unwrap();
        assert!(
            !writes_sqlite_migration(&dir),
            "an old template of the project"
        );

        fs::write(dir.join("migration.sqlite.sql.tera"), "CREATE TABLE x ();").unwrap();
        assert!(writes_sqlite_migration(&dir), "the project has both");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_migration_entry_names_the_sqlite_twin() {
        let path = std::env::temp_dir().join(format!("rwfw-migrations-{}.rs", std::process::id()));
        let _ = fs::remove_file(&path);
        upsert_migrations_mod(
            &path,
            "1",
            "create_a",
            "1_a.sql",
            Some("1_a.sqlite.sql"),
            None,
        )
        .unwrap();
        upsert_migrations_mod(&path, "2", "create_b", "2_b.sql", None, None).unwrap();
        upsert_migrations_mod(
            &path,
            "3",
            "create_c",
            "3_c.sql",
            Some("3_c.sqlite.sql"),
            Some("3_c.down.sql"),
        )
        .unwrap();
        let content = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_file(&path);
        assert!(
            content.contains(
                "Migration::with_sqlite(\n            \"1\",\n            \"create_a\",\n            \
                 include_str!(\"1_a.sql\"),\n            include_str!(\"1_a.sqlite.sql\"),\n        ),"
            ),
            "{content}"
        );
        assert!(
            content.contains("Migration::new(\"2\", \"create_b\", include_str!(\"2_b.sql\")),")
        );
        assert!(
            content.contains(
                "            include_str!(\"3_c.sqlite.sql\"),\n        )\n        \
                 .down(include_str!(\"3_c.down.sql\")),\n"
            ),
            "{content}"
        );
    }

    #[test]
    fn the_down_of_a_generated_table_drops_it() {
        assert_eq!(
            render(BUILTIN_MIGRATION_DOWN_TEMPLATE),
            "DROP TABLE IF EXISTS shop_admin_products;\n"
        );
    }

    fn temp_app(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rwfw-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("crates/modules/shop-admin/src/migrations")).unwrap();
        fs::write(
            root.join("crates/modules/shop-admin/src/migrations/mod.rs"),
            "use rwfw_core::migration::Migration;\n\npub fn migrations() -> Vec<Migration> {\n    vec![\n    ]\n}\n",
        )
        .unwrap();
        root
    }

    #[test]
    fn a_version_is_the_date_and_never_repeats_in_the_module() {
        let root = temp_app("versions");
        let module = root.join("crates/modules/shop-admin");
        let first = migration_version(&module);
        assert_eq!(first.len(), 14, "{first}");
        assert!(first.starts_with("20"), "{first}");
        fs::write(
            module.join("src/migrations/mod.rs"),
            format!("Migration::new(\"{first}\", \"a\", include_str!(\"a.sql\")),"),
        )
        .unwrap();
        let second = migration_version(&module);
        assert!(second > first, "{first} then {second}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn generate_migration_writes_up_sqlite_and_down() {
        let root = temp_app("generate-migration");
        let paths = generate_migration(&root, "add_due_date", "shop-admin").unwrap();
        let names: Vec<String> = paths
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let version = names[0][..14].to_string();
        assert_eq!(
            names,
            [
                format!("{version}_add_due_date.sql"),
                format!("{version}_add_due_date.sqlite.sql"),
                format!("{version}_add_due_date.down.sql"),
            ]
        );
        let up = fs::read_to_string(&paths[0]).unwrap();
        assert!(up.contains("(shop_admin_...)"), "{up}");
        let list = fs::read_to_string(root.join("crates/modules/shop-admin/src/migrations/mod.rs"))
            .unwrap();
        assert!(
            list.contains(&format!(
                "Migration::with_sqlite(\n            \"{version}\",\n            \"add_due_date\","
            )),
            "{list}"
        );
        assert!(list.contains(&format!(
            ".down(include_str!(\"{version}_add_due_date.down.sql\")),"
        )));

        let again = generate_migration(&root, "add_due_date", "shop-admin").unwrap_err();
        assert!(
            again
                .to_string()
                .contains("already has a migration named add_due_date")
        );
        for bad in ["AddDueDate", "add-due-date", "1st", ""] {
            assert!(
                generate_migration(&root, bad, "shop-admin").is_err(),
                "{bad}"
            );
        }
        assert!(generate_migration(&root, "x", "nowhere").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_project_migration_template_without_a_down_writes_none() {
        let dir = std::env::temp_dir().join(format!("rwfw-down-templates-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(writes_down_migration(&dir));
        fs::write(dir.join("migration.sql.tera"), "CREATE SCHEMA x;").unwrap();
        assert!(!writes_down_migration(&dir));
        fs::write(dir.join("migration.down.sql.tera"), "DROP TABLE x;").unwrap();
        assert!(writes_down_migration(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The keys of the `t()` calls of a generated page.
    fn t_keys(page: &str) -> Vec<String> {
        page.split("t(")
            .skip(1)
            .filter_map(|rest| {
                let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
                rest[1..].split(quote).next().map(str::to_string)
            })
            .filter(|key| key.starts_with("shop-admin."))
            .collect()
    }

    /// The leaf keys of a catalog, nested and dotted alike, a key written twice listed twice.
    fn leaves(value: &serde_yaml::Value, prefix: &str, out: &mut Vec<String>) {
        for (name, value) in value.as_mapping().expect("a map") {
            let key = format!("{prefix}{}", name.as_str().expect("a text key"));
            if value.is_mapping() {
                leaves(value, &format!("{key}."), out);
            } else {
                out.push(key);
            }
        }
    }

    fn catalog(module_dir: &Path, file: &str) -> Vec<String> {
        let source = fs::read_to_string(module_dir.join("web/locales").join(file)).unwrap();
        let mut keys = Vec::new();
        leaves(&serde_yaml::from_str(&source).unwrap(), "", &mut keys);
        keys.sort();
        keys
    }

    #[test]
    fn two_scaffolds_in_a_module_write_each_key_once() {
        let dir = std::env::temp_dir().join(format!("rwfw-locales-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("web/locales")).unwrap();
        // What the module had: a nested group, a dotted key of the first scaffold, and no
        // newline at the end.
        fs::write(
            dir.join("web/locales/en.yaml"),
            "shop-admin:\n  index:\n    title: \"Shop\"\n  products.index.search: \"Find\"",
        )
        .unwrap();

        let (mut products, fields) = product();
        products.module_dir = dir.clone();
        let (mut orders, _) = product();
        orders.module_dir = dir.clone();
        orders.pascal = "Order".into();
        orders.table = "orders".into();
        upsert_scaffold_locales(&products, &fields).unwrap();
        upsert_scaffold_locales(&orders, &fields).unwrap();
        let written = fs::read_to_string(dir.join("web/locales/en.yaml")).unwrap();
        upsert_scaffold_locales(&products, &fields).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("web/locales/en.yaml")).unwrap(),
            written
        );

        let en = catalog(&dir, "en.yaml");
        let mut unique = en.clone();
        unique.dedup();
        assert_eq!(en, unique, "{written}");
        assert!(written.contains("products.index.search: \"Find\""));
        assert!(!written.contains("products.index.search: \"Search"));
        assert!(written.contains("shop-admin.orders.index.search: \"Search\""));

        let pt = fs::read_to_string(dir.join("web/locales/pt-BR.yaml")).unwrap();
        assert!(pt.contains("# The labels of the fields are not translated yet"));
        assert!(pt.contains("shop-admin.products.create.title: \"Novo registro\""));

        // Every key the pages ask for is in both files.
        let pages = [
            BUILTIN_PAGE_INDEX_TEMPLATE,
            BUILTIN_FORM_TEMPLATE,
            BUILTIN_PAGE_CREATE_TEMPLATE,
            BUILTIN_PAGE_EDIT_TEMPLATE,
            BUILTIN_PAGE_SHOW_TEMPLATE,
        ];
        let pt = catalog(&dir, "pt-BR.yaml");
        for page in pages {
            let keys = t_keys(&render(page));
            assert!(!keys.is_empty(), "{page}");
            for key in keys {
                assert!(en.contains(&key), "en.yaml lacks {key}");
                assert!(pt.contains(&key), "pt-BR.yaml lacks {key}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_module_without_locales_is_told_what_to_add() {
        let dir = std::env::temp_dir().join(format!("rwfw-old-module-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "impl Module for Old {}\n").unwrap();
        let warning = missing_locales_warning(&dir).expect("a warning");
        assert!(warning.contains("fn locales(&self)"), "{warning}");
        assert!(
            warning.contains("cargo:rerun-if-changed=web/locales"),
            "{warning}"
        );

        fs::write(dir.join("src/lib.rs"), "fn locales(&self) {}\n").unwrap();
        assert_eq!(missing_locales_warning(&dir), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
