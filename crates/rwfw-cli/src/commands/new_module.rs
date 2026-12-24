use anyhow::Context;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub async fn run(name: &str) -> anyhow::Result<()> {
    let module = to_kebab(name);
    let crate_name = format!("mod-{module}");
    let crate_ident = crate_name.replace('-', "_");
    let pascal = to_pascal(&module);
    let title = to_title(&module);
    let app_dir = crate::commands::app::crate_dir();
    let modules_dir = crate::commands::app::modules_dir();
    let module_dir = modules_dir.join(&module);
    let framework_deps = framework_deps(&app_dir, &modules_dir, &module_dir)?;

    if module_dir.exists() {
        anyhow::bail!("Module already exists: {}", module_dir.display());
    }

    fs::create_dir_all(module_dir.join("src/routes"))?;
    fs::create_dir_all(module_dir.join("src/migrations"))?;
    fs::create_dir_all(module_dir.join("web/templates/mail"))?;
    fs::create_dir_all(module_dir.join("web/locales"))?;

    fs::write(
        module_dir.join("Cargo.toml"),
        cargo_toml(&crate_name, &framework_deps),
    )?;
    fs::write(
        module_dir.join("src/lib.rs"),
        lib_rs(&module, &pascal, &title),
    )?;
    fs::write(
        module_dir.join("src/migrations/mod.rs"),
        migrations_mod_rs(),
    )?;
    fs::write(module_dir.join("src/schedule.rs"), schedule_rs())?;
    fs::write(module_dir.join("src/channels.rs"), channels_rs(&module))?;
    fs::write(module_dir.join("src/events.rs"), events_rs(&module))?;
    fs::write(module_dir.join("src/listeners.rs"), listeners_rs(&module))?;
    fs::write(module_dir.join("src/limits.rs"), limits_rs(&module))?;
    fs::write(module_dir.join("src/mail.rs"), mail_rs(&module))?;
    fs::write(
        module_dir.join("src/notifications.rs"),
        notifications_rs(&module),
    )?;
    fs::write(module_dir.join("web/templates/mail/.gitkeep"), "")?;
    fs::write(
        module_dir.join("web/locales/en.yaml"),
        locale_en(&module, &title),
    )?;
    fs::write(
        module_dir.join("web/locales/pt-BR.yaml"),
        locale_pt_br(&module, &title),
    )?;
    fs::write(module_dir.join("build.rs"), build_rs())?;
    fs::write(
        module_dir.join("src/routes/index.rs"),
        index_route_rs(&module),
    )?;
    fs::write(
        module_dir.join("web/templates/index.html.j2"),
        index_page_template(&module),
    )?;

    insert_once(
        Path::new("Cargo.toml"),
        "]\n\n[workspace.package]",
        &format!("    \"{}\",\n", path_for_toml(&module_dir)),
    )?;
    crate::commands::manifest::add_dependency(
        &app_dir.join("Cargo.toml"),
        &format!(
            "{crate_name} = {{ path = \"{}\" }}\n",
            path_for_toml(&relative_path(&app_dir, &module_dir))
        ),
    )?;
    append_once(
        &app_dir.join("src/lib.rs"),
        &format!("extern crate {crate_ident};\n"),
    )?;

    println!("Created module `{module}` at {}", module_dir.display());
    Ok(())
}

struct FrameworkDeps {
    core: String,
    shared: String,
    macros: String,
}

fn framework_deps(
    app_dir: &Path,
    modules_dir: &Path,
    module_dir: &Path,
) -> anyhow::Result<FrameworkDeps> {
    let manifests = dependency_manifest_candidates(app_dir, modules_dir, module_dir)?;

    Ok(FrameworkDeps {
        core: find_dependency_line(&manifests, "rwfw-core")?
            .unwrap_or_else(|| default_framework_dependency_line(module_dir, "rwfw-core")),
        shared: find_dependency_line(&manifests, "rwfw-shared")?
            .unwrap_or_else(|| default_framework_dependency_line(module_dir, "rwfw-shared")),
        macros: find_dependency_line(&manifests, "rwfw-macros")?
            .unwrap_or_else(|| default_framework_dependency_line(module_dir, "rwfw-macros")),
    })
}

fn dependency_manifest_candidates(
    app_dir: &Path,
    modules_dir: &Path,
    module_dir: &Path,
) -> anyhow::Result<Vec<PathBuf>> {
    let mut manifests = Vec::new();

    if modules_dir.exists() {
        let mut module_entries = fs::read_dir(modules_dir)?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path != module_dir)
            .collect::<Vec<_>>();
        module_entries.sort();

        for path in module_entries {
            let manifest = path.join("Cargo.toml");
            if manifest.exists() {
                manifests.push(manifest);
            }
        }
    }

    let app_manifest = app_dir.join("Cargo.toml");
    if app_manifest.exists() {
        manifests.push(app_manifest);
    }

    Ok(manifests)
}

fn find_dependency_line(manifests: &[PathBuf], crate_name: &str) -> anyhow::Result<Option<String>> {
    let prefix = format!("{crate_name} =");

    for manifest in manifests {
        let content = fs::read_to_string(manifest)
            .with_context(|| format!("reading {}", manifest.display()))?;
        if let Some(line) = content
            .lines()
            .find(|line| line.trim_start().starts_with(&prefix))
        {
            return Ok(Some(format!("{}\n", line.trim())));
        }
    }

    Ok(None)
}

fn default_framework_dependency_line(module_dir: &Path, crate_name: &str) -> String {
    let local_crate_dir = Path::new("crates").join(crate_name);
    if local_crate_dir.join("Cargo.toml").exists() {
        return format!(
            "{crate_name} = {{ path = \"{}\" }}\n",
            path_for_toml(&relative_path(module_dir, &local_crate_dir))
        );
    }

    format!(
        "{crate_name} = \"{}\"\n",
        super::new_app::published_version_requirement()
    )
}

fn cargo_toml(crate_name: &str, framework_deps: &FrameworkDeps) -> String {
    format!(
        r#"[package]
name = "{crate_name}"
version.workspace = true
edition.workspace = true

[dependencies]
{core}{shared}{macros}axum = {{ workspace = true }}
async-trait = {{ workspace = true }}
inventory = {{ workspace = true }}
serde = {{ workspace = true }}
serde_json = {{ workspace = true }}
tracing = {{ workspace = true }}
"#,
        core = framework_deps.core,
        shared = framework_deps.shared,
        macros = framework_deps.macros
    )
}

fn lib_rs(module: &str, pascal: &str, title: &str) -> String {
    format!(
        r#"pub mod channels;
pub mod events;
pub mod limits;
pub mod listeners;
pub mod mail;
pub mod migrations;
pub mod notifications;
pub mod schedule;

use axum::Router;
use rwfw_core::app::AppState;
use rwfw_core::module::{{Module, ModuleRegistration, NavItem}};

#[rwfw_macros::rwfw_routes("src/routes")]
pub struct {pascal}Routes;

pub struct {pascal}Module;

impl {pascal}Module {{
    pub fn new() -> Self {{
        Self
    }}
}}

#[async_trait::async_trait]
impl Module for {pascal}Module {{
    fn name(&self) -> &str {{
        "{module}"
    }}

    fn routes(&self) -> Router<AppState> {{
        {pascal}Routes::generated_routes()
    }}

    fn migrations(&self) -> Vec<rwfw_core::migration::Migration> {{
        migrations::migrations()
    }}

    fn permissions(&self) -> Vec<rwfw_core::auth::Permission> {{
        vec![
        ]
    }}

    fn nav_items(&self) -> Vec<NavItem> {{
        vec![NavItem {{
            label: "{title}".to_string(),
            href: "/{module}".to_string(),
            icon: None,
        }}]
    }}

    fn web_root(&self) -> Option<std::path::PathBuf> {{
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web"))
    }}

    /// The pages and mails in the binary, under `{module}/`: a file of the same name under the
    /// app's `web/templates/{module}/` overrides one.
    fn templates(&self) -> &'static [(&'static str, &'static str)] {{
        rwfw_macros::embed_templates!("web/templates")
    }}

    /// The catalogs in the binary: the keys start with `{module}.`, and the app overrides any of
    /// them in its `web/locales/<locale>.yaml` (`rwfw docs i18n`).
    fn locales(&self) -> &'static [(&'static str, &'static str)] {{
        rwfw_macros::embed_locales!("web/locales")
    }}

    fn schedule(&self, s: &mut rwfw_core::schedule::Schedule) {{
        schedule::declare(s)
    }}

    fn limits(&self, l: &mut rwfw_core::limits::Limits) {{
        limits::declare(l)
    }}

    fn channels(&self, c: &mut rwfw_core::streams::Channels) {{
        channels::declare(c)
    }}
}}

inventory::submit! {{
    ModuleRegistration::new("{module}", || Box::new({pascal}Module::new()))
}}
"#
    )
}

/// `embed_templates!` compiles `web/templates` in, and `include_str!` tracks only the files it
/// already holds: a new template must rebuild the crate too, and so must a new catalog in
/// `web/locales`.
fn build_rs() -> String {
    r#"// `embed_templates!` compiles `web/templates` into the module, and `include_str!` tracks only the
// files it already holds: a new template must rebuild the crate too. The same for the catalogs
// `embed_locales!` compiles from `web/locales`.
fn main() {
    println!("cargo:rerun-if-changed=web/templates");
    println!("cargo:rerun-if-changed=web/locales");
}
"#
    .to_string()
}

fn schedule_rs() -> String {
    r#"//! What this module runs on a schedule. The worker runs each time once, across every
//! instance (`rwfw docs schedule`):
//!
//! ```ignore
//! use rwfw_core::schedule::Units;
//!
//! pub fn declare(s: &mut Schedule) {
//!     s.job(crate::jobs::PurgeExpired).every(15.minutes());
//!     s.job(crate::jobs::MonthlyReport).cron("0 3 1 * *").tz("America/Sao_Paulo");
//! }
//! ```

use rwfw_core::schedule::Schedule;

pub fn declare(_s: &mut Schedule) {}
"#
    .to_string()
}

fn channels_rs(module: &str) -> String {
    let name = module.replace('-', "_");
    format!(
        r#"//! This module's channels and who may listen to each one (`rwfw docs streams`). A page that
//! shows what others change listens with `<x-stream>`, and refreshes by morph when a handler
//! publishes after it wrote:
//!
//! ```ignore
//! use rwfw_core::streams::{{Listen, rules}};
//!
//! pub fn declare(c: &mut Channels) {{
//!     c.channel("{name}.board", rules::authenticated);
//!     c.channel("{name}.orders.{{id}}", |l: Listen| async move {{
//!         // The rule decides with the session's user: is the order theirs?
//!         let Some(user) = l.user() else {{ return Ok(false) }};
//!         let id: i64 = l.param("id")?;
//!         OrderRepository::new(l.state().db.clone()).belongs_to(id, user.id).await
//!     }});
//! }}
//! ```
//!
//! The page: `<x-stream :channel="channel('{name}.orders.{{id}}', id=order.id)" />`. The handler,
//! after the write: `state.bus.publish(Message::new(channel!("{name}.orders.{{id}}", id = order.id)?,
//! order.id))`. By convention the names start with the module's (`{name}.`).

use rwfw_core::streams::Channels;

pub fn declare(_c: &mut Channels) {{}}
"#
    )
}

fn events_rs(module: &str) -> String {
    let name = module.replace('-', "_");
    format!(
        r#"//! What happens in this module (`rwfw docs events`). A handler or a job writes, then dispatches
//! the event once, on the same connection; its listeners (`listeners.rs`, in this module or
//! another) react, and each `broadcast` refreshes the live pages on that channel (`channels.rs`):
//!
//! ```ignore
//! use rwfw_core::events::Event;
//! use serde::{{Deserialize, Serialize}};
//!
//! #[derive(Event, Serialize, Deserialize)]
//! #[event(broadcast = "{name}.orders.{{order_id}}", id = order_id)]
//! pub struct OrderShipped {{
//!     pub order_id: i64,
//! }}
//! ```
//!
//! The handler, after the write: `state.dispatch(&db, OrderShipped {{ order_id }}).await?`.
//! `Serialize` and `Deserialize` are needed when a listener of the event is queued.
"#
    )
}

/// `listeners.rs`, with the module's name in its example. A `replace`, not `format!`: the example
/// has SQL, which `sql_guard` refuses in a `format!` that interpolates.
fn listeners_rs(module: &str) -> String {
    let name = module.replace('-', "_");
    r#"//! What reacts to events, this module's or another's (`rwfw docs events`). A listener of the
//! transaction runs inside the dispatch and commits with the write; a queued one is a job that
//! runs in the worker after the commit, with retries (a mail, a call to another system):
//!
//! ```ignore
//! use rwfw_core::error::AppError;
//! use rwfw_core::events::EventContext;
//! use rwfw_core::jobs::{JobContext, JobError};
//! use rwfw_core::listener;
//! use rwfw_core::sql::sql;
//!
//! use crate::events::OrderShipped;
//!
//! #[listener(name = "MODULE.record_shipment")]
//! async fn record_shipment(event: &OrderShipped, ctx: &EventContext<'_>) -> Result<(), AppError> {
//!     let order_id = event.order_id;
//!     sql!("INSERT INTO MODULE_audit (order_id, action) VALUES ({order_id}, 'shipped')")
//!         .execute(ctx.db())
//!         .await?;
//!     Ok(())
//! }
//!
//! #[listener(queued, name = "MODULE.email_customer", queue = "mail")]
//! async fn email_customer(event: OrderShipped, ctx: JobContext) -> Result<(), JobError> {
//!     // ctx.state().mail.send_in(ctx.db(), ..).await?;
//!     Ok(())
//! }
//! ```
//!
//! The first queued listener of the app needs a worker (`rwfw docs jobs`).
"#
    .replace("MODULE", &name)
}

fn mail_rs(module: &str) -> String {
    format!(
        r#"//! This module's mails (`rwfw docs mail`). A Mailable is the data of one mail: the worker reads
//! what it needs in `context`, renders `web/templates/mail/<name>.html.j2` (and `.txt.j2`, or
//! the text made from the HTML) and sends it through the app's transports:
//!
//! ```ignore
//! use rwfw_core::mail::{{
//!     Address, Envelope, MailContext, MailError, Mailable, Value, context, mailable,
//! }};
//! use serde::{{Deserialize, Serialize}};
//!
//! #[derive(Serialize, Deserialize)]
//! pub struct Welcome {{
//!     pub to: Address,
//!     pub name: String,
//! }}
//!
//! #[mailable(name = "{module}.welcome")]
//! impl Mailable for Welcome {{
//!     fn envelope(&self) -> Envelope {{
//!         Envelope::to(self.to.clone()).subject(format!("Welcome, {{}}", self.name))
//!     }}
//!
//!     async fn context(&self, _ctx: &mut MailContext) -> Result<Value, MailError> {{
//!         Ok(context! {{ name => self.name }})
//!     }}
//!
//!     fn preview() -> Self {{
//!         Welcome {{ to: Address::parse("ana@example.com").unwrap(), name: "Ana".into() }}
//!     }}
//! }}
//! ```
//!
//! with `web/templates/mail/welcome.html.j2`:
//!
//! ```text
//! {{% extends "rwfw/mail/layout.html.j2" %}}
//! {{% block content %}}<h1>Welcome, {{{{ name }}}}</h1>{{% endblock %}}
//! ```
//!
//! A handler sends it in its own transaction, so a rollback takes the mail too:
//! `state.mail.send_in(&db, Welcome {{ .. }}).await?`.
"#
    )
}

/// `notifications.rs`, with the module's name in its example. A `replace`, not `format!`: the
/// example has braces.
fn notifications_rs(module: &str) -> String {
    let name = module.replace('-', "_");
    r#"//! What this module tells its users (`rwfw docs notifications`): in the bell, `<x-bell />` in the
//! layout, and by mail. A notification is the data of one notice; `via` picks its channels:
//!
//! ```ignore
//! use rwfw_core::notification;
//! use rwfw_core::notifications::{
//!     DatabaseMessage, MailMessage, MailOut, MailTo, Notification, Recipient, Via,
//! };
//! use rwfw_macros::route;
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, Deserialize)]
//! pub struct OrderShipped {
//!     pub order_id: i64,
//! }
//!
//! #[notification(name = "MODULE.order_shipped")]
//! impl Notification for OrderShipped {
//!     fn via(&self, _to: &Recipient) -> Via<Self> {
//!         Via::new().database().mail()
//!     }
//!
//!     fn to_database(&self, _to: &Recipient) -> DatabaseMessage {
//!         DatabaseMessage::new(format!("Order {} shipped", self.order_id))
//!             .url(route!("/MODULE/orders/{id}", id = self.order_id))
//!     }
//!
//!     fn to_mail(&self, _to: &MailTo) -> MailOut {
//!         MailOut::message(
//!             MailMessage::new(format!("Your order {} has shipped", self.order_id))
//!                 .action("See the order", route!("/MODULE/orders/{id}", id = self.order_id)),
//!         )
//!     }
//! }
//! ```
//!
//! A handler tells the user in its own transaction, so a rollback takes the notice too:
//! `state.notify.send_in(&db, Recipient::user(user.id), OrderShipped { order_id }).await?`.
"#
    .replace("MODULE", &name)
}

fn limits_rs(module: &str) -> String {
    let name = module.replace('-', "_");
    format!(
        r#"//! This module's rate limits and budgets (`rwfw docs limits`). A rate limit counts the hits of
//! a key (an address, a user, an email) and refuses past its rate; a budget keeps the calls to
//! an outside API within its rate, its concurrency and its spend:
//!
//! ```ignore
//! use rwfw_core::schedule::Units;
//!
//! pub fn declare(l: &mut Limits) {{
//!     l.rate("{name}.search.ip", 30, 1.minutes());
//!     l.budget("{name}.openai")
//!         .rate(500, 1.minutes())
//!         .concurrency(8)
//!         .spend_per_day(2_000)
//!         .tz("America/Sao_Paulo");
//! }}
//! ```
//!
//! By convention the names start with the module's (`{name}.`). An app changes the numbers in
//! its config (`limits.rates.<name>` and `limits.budgets.<name>`).

use rwfw_core::limits::Limits;

pub fn declare(_l: &mut Limits) {{}}
"#
    )
}

fn migrations_mod_rs() -> String {
    r#"use rwfw_core::migration::Migration;

pub fn migrations() -> Vec<Migration> {
    vec![
    ]
}
"#
    .to_string()
}

fn index_route_rs(module: &str) -> String {
    format!(
        r#"use axum::response::Response;
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_core::view::View;

pub fn route() -> axum::routing::MethodRouter<AppState> {{
    routing::get(get)
}}

async fn get(v: View) -> Response {{
    v.render("{module}/index", serde_json::json!({{}}))
}}
"#
    )
}

fn index_page_template(module: &str) -> String {
    format!(
        r#"{{% extends "layouts/app.html.j2" %}}
{{% block title %}}{{{{ t("{module}.index.title") }}}}{{% endblock %}}
{{% block content %}}
<div class="max-w-4xl">
  <h1 class="text-4xl font-bold text-gray-900 mb-4">{{{{ t("{module}.index.title") }}}}</h1>
</div>
{{% endblock %}}
"#
    )
}

fn locale_en(module: &str, title: &str) -> String {
    format!(
        "# The texts of the {module} module in English. A key starts with `{module}.`.\n\
         {module}.index.title: \"{title}\"\n"
    )
}

/// The module's name is the same in both languages until someone translates it.
fn locale_pt_br(module: &str, title: &str) -> String {
    format!(
        "# The texts of the {module} module in Brazilian Portuguese: the same keys as en.yaml.\n\
         # The module's name is not translated yet.\n\
         {module}.index.title: \"{title}\"\n"
    )
}

fn insert_once(path: &Path, marker: &str, line: &str) -> anyhow::Result<()> {
    let mut content =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    if content.contains(line) {
        return Ok(());
    }

    let index = content
        .find(marker)
        .with_context(|| format!("marker not found in {}", path.display()))?;
    content.insert_str(index, line);
    fs::write(path, content).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

fn append_once(path: &Path, line: &str) -> anyhow::Result<()> {
    let mut content =
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    if content.contains(line) {
        return Ok(());
    }

    if !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(line);
    fs::write(path, content).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

pub(crate) fn relative_path(from_dir: &Path, to_path: &Path) -> PathBuf {
    let from = normal_components(from_dir);
    let to = normal_components(to_path);

    let common = from
        .iter()
        .zip(to.iter())
        .take_while(|(left, right)| left == right)
        .count();

    let mut relative = PathBuf::new();
    for _ in common..from.len() {
        relative.push("..");
    }
    for component in &to[common..] {
        relative.push(component);
    }

    if relative.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        relative
    }
}

fn normal_components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy().to_string()),
            Component::ParentDir => Some("..".to_string()),
            Component::CurDir => None,
            Component::RootDir | Component::Prefix(_) => {
                Some(component.as_os_str().to_string_lossy().to_string())
            }
        })
        .collect()
}

pub(crate) fn path_for_toml(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn to_kebab(value: &str) -> String {
    value
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn to_pascal(value: &str) -> String {
    value
        .split('-')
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
        .split('-')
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

    #[test]
    fn a_new_module_has_its_page_in_both_catalogs() {
        let page = index_page_template("shop-admin");
        assert!(
            page.contains(r#"{{ t("shop-admin.index.title") }}"#),
            "{page}"
        );
        for catalog in [
            locale_en("shop-admin", "Shop Admin"),
            locale_pt_br("shop-admin", "Shop Admin"),
        ] {
            let value: serde_yaml::Value = serde_yaml::from_str(&catalog).unwrap();
            assert_eq!(
                value["shop-admin.index.title"].as_str(),
                Some("Shop Admin"),
                "{catalog}"
            );
        }
        let lib = lib_rs("shop-admin", "ShopAdmin", "Shop Admin");
        assert!(
            lib.contains(r#"rwfw_macros::embed_locales!("web/locales")"#),
            "{lib}"
        );
    }
}
