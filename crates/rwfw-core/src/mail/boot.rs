//! What the boot does for mail (`docs/specs/r22-email.md`, sections 5, 7, 11, 13 and 17): the
//! transports from `mail:`, the implicit ones, the swap of the tests, the checks, the budgets
//! `rwfw.mail.*`, the app's URL and the templates of each Mailable.

use std::time::Duration;

use super::config::{IMPLICIT_LOG, IMPLICIT_MEMORY, is_loopback};
use super::job::MailableRegistration;
use super::{MailConfig, TransportConfig, render};
use crate::config::{AppConfig, Role};
use crate::view::ViewRenderer;

/// The mail setup of the app: `None` when it has no transport and no Mailable.
pub(crate) fn setup(
    app: &AppConfig,
    mailables: &[&'static MailableRegistration],
    role: Role,
) -> anyhow::Result<Option<MailConfig>> {
    let tests = app.is_test_harness() || app.is_test();
    let names: Vec<&str> = mailables.iter().map(|mailable| mailable.name).collect();
    setup_with(app, &names, role, tests)
}

/// [`setup`], with the names of the Mailables that are on and whether this is a test said.
fn setup_with(
    app: &AppConfig,
    mailables: &[&str],
    role: Role,
    tests: bool,
) -> anyhow::Result<Option<MailConfig>> {
    let has_mailables = !mailables.is_empty();
    let section = app.mail()?;
    let mut config = match section {
        Some(config) if !config.transports.is_empty() => config,
        other => {
            let base = other.unwrap_or_default();
            if tests {
                implicit(base, IMPLICIT_MEMORY, TransportConfig::Memory)
            } else if app.is_development_declared() {
                implicit(base, IMPLICIT_LOG, TransportConfig::Log)
            } else if !has_mailables {
                return Ok(None);
            } else {
                anyhow::bail!(
                    "mail has no transport: {} send mail; set mail.transports or turn them off \
                     (a transport with driver: log keeps the mails off the network)",
                    some_names(mailables)
                );
            }
        }
    };
    // Under the harness every transport is a `memory` with its name, before the checks that
    // look at the transport: no test sends for real, and a CI without the password boots.
    if app.is_test_harness() {
        for transport in config.transports.values_mut() {
            *transport = TransportConfig::Memory;
        }
    }
    check(app, &config, role, tests)?;
    if config.redirect_to.is_some() && !config.allow_domains.is_empty() {
        tracing::warn!(
            target: super::run::TARGET,
            "mail.redirect_to and mail.allow_domains are both set: redirect_to wins, and \
             allow_domains is ignored"
        );
    }
    Ok(Some(config))
}

/// `a`, `a and b`, `a, b, c and 4 more`.
fn some_names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_string(),
        [first @ .., last] if names.len() <= 4 => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {} more", names[..3].join(", "), names.len() - 3),
    }
}

/// The one transport of the framework, `memory` in the tests or `log` in the declared
/// development: no budget.
fn implicit(mut base: MailConfig, name: &str, transport: TransportConfig) -> MailConfig {
    base.transports.clear();
    base.transports.insert(name.to_string(), transport);
    base.send_by = vec![name.to_string()];
    base.implicit = true;
    base
}

fn check(app: &AppConfig, config: &MailConfig, role: Role, tests: bool) -> anyhow::Result<()> {
    for (name, transport) in &config.transports {
        match transport {
            TransportConfig::Smtp(smtp) => {
                if smtp.tls == super::Tls::None
                    && smtp.username.is_some()
                    && !is_loopback(&smtp.host)
                {
                    anyhow::bail!(
                        "mail transport `{name}` has tls: none with a username: the password \
                         would cross the network in plain text (use starttls or tls)"
                    );
                }
                if role.runs_jobs()
                    && let Some(variable) = &smtp.password_env
                    && std::env::var(variable).map_or(true, |value| value.is_empty())
                {
                    anyhow::bail!(
                        "mail transport `{name}`: the variable `{variable}` (password_env) is \
                         not set"
                    );
                }
            }
            TransportConfig::Ses(ses) => {
                if !cfg!(feature = "ses") {
                    anyhow::bail!("the `ses` driver needs the feature `ses` of rwfw-core");
                }
                if let Some(endpoint) = &ses.endpoint {
                    let host = endpoint
                        .split("://")
                        .nth(1)
                        .unwrap_or_default()
                        .split(['/', ':'])
                        .next()
                        .unwrap_or_default();
                    if !endpoint.starts_with("https://")
                        && !(endpoint.starts_with("http://") && is_loopback(host))
                    {
                        anyhow::bail!(
                            "mail transport `{name}`: endpoint must be https (http only on \
                             the loopback)"
                        );
                    }
                }
                if role.runs_jobs() {
                    for variable in [&ses.access_key_id_env, &ses.secret_access_key_env] {
                        if std::env::var(variable).map_or(true, |value| value.trim().is_empty()) {
                            anyhow::bail!(
                                "mail transport `{name}`: the variable `{variable}` is not set"
                            );
                        }
                    }
                }
            }
            TransportConfig::Log | TransportConfig::Memory | TransportConfig::App => {}
        }
    }
    // The safety net: outside production and the tests, a transport that delivers for real
    // needs a word that says so.
    let production = app.env() == "production";
    let guarded =
        config.redirect_to.is_some() || !config.allow_domains.is_empty() || config.deliver;
    if !production && !tests && !guarded {
        let real: Vec<&str> = config
            .send_by
            .iter()
            .filter(|name| {
                config
                    .transports
                    .get(*name)
                    .is_some_and(TransportConfig::delivers)
            })
            .map(String::as_str)
            .collect();
        if !real.is_empty() {
            anyhow::bail!(
                "mail: the environment `{}` sends through {} to real mailboxes; set \
                 mail.redirect_to or mail.allow_domains, or mail.deliver: true to mean it",
                app.env(),
                real.join(", ")
            );
        }
    }
    Ok(())
}

/// The budget `rwfw.mail.<name>` of each transport, but the implicit one and `log`.
pub(crate) fn declare_budgets(limits: &mut crate::limits::Limits, config: &MailConfig) {
    if config.implicit {
        return;
    }
    let module = std::mem::replace(&mut limits.module, "rwfw".to_string());
    for (name, transport) in &config.transports {
        if matches!(transport, TransportConfig::Log) {
            continue;
        }
        limits
            .budget(&super::transport::budget_name(name))
            .concurrency(4)
            .lease(Duration::from_secs(5 * 60))
            .circuit(5, Duration::from_secs(60), Duration::from_secs(30));
    }
    limits.module = module;
}

/// Without `rwfw_mails`, an `error` at the boot: the enqueue refuses until `migrate` runs.
/// Whether the table was seen: then the first `send_in` does not look again, which on SQLite
/// would wait for the one connection a transaction of the sender holds.
pub(crate) async fn check_table(
    db: &sea_orm::DatabaseConnection,
    mailables: &[&'static MailableRegistration],
) -> bool {
    if mailables.is_empty() {
        return false;
    }
    match super::ledger::table_exists(db).await {
        Ok(true) => true,
        Ok(false) => {
            tracing::error!(
                target: super::run::TARGET,
                "the table rwfw_mails is missing: run migrate; every mail is refused until it \
                 exists"
            );
            false
        }
        Err(error) => {
            tracing::warn!(
                target: super::run::TARGET,
                "could not look for the table rwfw_mails: {error}"
            );
            false
        }
    }
}

/// The base of a mail's links: `app.url`; in the declared development and in the tests, a
/// default on `localhost`. Required with a Mailable anywhere else.
pub(crate) fn app_url(app: &AppConfig, has_mailables: bool) -> anyhow::Result<Option<String>> {
    let tests = app.is_test_harness() || app.is_test();
    app_url_with(app, has_mailables, tests)
}

fn app_url_with(
    app: &AppConfig,
    has_mailables: bool,
    tests: bool,
) -> anyhow::Result<Option<String>> {
    if let Some(url) = app.app_url() {
        let Some(base) = crate::view::absolute::base(&url) else {
            anyhow::bail!(
                "app.url `{url}` is not an http or https URL without a query (https://app.example.com)"
            );
        };
        return Ok(Some(base));
    }
    if tests {
        return Ok(Some("http://localhost".to_string()));
    }
    if app.is_development_declared() {
        let port = app.server().map(|server| server.port).unwrap_or(3000);
        return Ok(Some(format!("http://localhost:{port}")));
    }
    if has_mailables {
        anyhow::bail!(
            "app.url is required with a Mailable: the links of a mail need the app's URL \
             (app.url, or RWFW__APP__URL=https://app.example.com)"
        );
    }
    Ok(None)
}

/// Each Mailable has at least one of its two templates; a mail template with a
/// `<link rel="stylesheet">` gets a `warn`, since the stylesheet leaves the message.
pub(crate) fn check_templates(
    view: &ViewRenderer,
    mailables: &[&'static MailableRegistration],
) -> anyhow::Result<()> {
    for registration in mailables {
        let options = (registration.options)();
        let templates = render::templates(view, options.template, None);
        if templates.is_empty() {
            let [html, text] = render::base_paths(options.template);
            anyhow::bail!(
                "mail `{}` ({}) has no template: neither {html} nor {text} exists; create one, \
                 or give the path with #[mailable(template = \"..\")]",
                registration.name,
                registration.qualified()
            );
        }
        if let Some(html) = &templates.html
            && view
                .template_source(html)
                .is_some_and(|source| has_stylesheet_link(&source))
        {
            tracing::warn!(
                target: super::run::TARGET,
                template = %html,
                "a mail template has a <link rel=\"stylesheet\">: it leaves the message; put the \
                 CSS in a <style>"
            );
        }
    }
    Ok(())
}

fn has_stylesheet_link(source: &str) -> bool {
    let lower = source.to_ascii_lowercase();
    lower.match_indices("<link").any(|(at, _)| {
        let tag = &lower[at..];
        let end = tag.find('>').unwrap_or(tag.len());
        tag[..end].contains("stylesheet")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config outside the harness, with `entries` over the defaults.
    fn config(entries: &[(&str, &str)]) -> AppConfig {
        let mut config = AppConfig::for_test("sqlite::memory:")
            .unwrap()
            .outside_the_harness();
        for (key, value) in entries {
            config = config.with_override(key, *value).unwrap();
        }
        config
    }

    fn setup_error(entries: &[(&str, &str)], role: Role) -> String {
        match setup_with(&config(entries), &["shop.receipt"], role, false) {
            Ok(_) => panic!("the boot took {entries:?}"),
            Err(error) => format!("{error:#}"),
        }
    }

    const RELAY: [(&str, &str); 2] = [
        ("mail.transports.relay.driver", "smtp"),
        ("mail.transports.relay.host", "smtp.example.com"),
    ];

    #[test]
    fn without_a_transport() {
        // A binary without a Mailable needs no mail.
        assert!(
            setup_with(&config(&[]), &[], Role::All, false)
                .unwrap()
                .is_none()
        );
        // With one, outside the declared development and the tests, the boot stops; the
        // development by lack of config (no `env`, no `RWFW_ENV`) included.
        let error = setup_error(&[("env", "staging")], Role::All);
        assert!(error.contains("mail has no transport"), "{error}");
        if std::env::var_os("RWFW_ENV").is_none() {
            let error = setup_error(&[], Role::All);
            assert!(error.contains("mail has no transport"), "{error}");
        }
        // The declared development writes to the log; the tests keep the mails in memory.
        let dev = setup_with(
            &config(&[("env", "development")]),
            &["shop.receipt"],
            Role::All,
            false,
        )
        .unwrap()
        .unwrap();
        assert!(dev.implicit);
        assert!(matches!(
            dev.transports.get(IMPLICIT_LOG),
            Some(TransportConfig::Log)
        ));
        let tests = setup_with(&config(&[]), &["shop.receipt"], Role::All, true)
            .unwrap()
            .unwrap();
        assert!(matches!(
            tests.transports.get(IMPLICIT_MEMORY),
            Some(TransportConfig::Memory)
        ));
    }

    #[test]
    fn the_password_crosses_the_network_only_in_tls() {
        let mut entries = RELAY.to_vec();
        entries.extend([
            ("env", "production"),
            ("mail.transports.relay.tls", "none"),
            ("mail.transports.relay.username", "apikey"),
        ]);
        let error = setup_error(&entries, Role::Web);
        assert!(error.contains("tls: none with a username"), "{error}");
        // On the loopback (the Mailpit of the development), it boots.
        entries[1] = ("mail.transports.relay.host", "127.0.0.1");
        assert!(setup_with(&config(&entries), &["shop.receipt"], Role::Web, false).is_ok());
    }

    #[test]
    fn the_password_variable_is_needed_where_the_worker_runs() {
        let mut entries = RELAY.to_vec();
        entries.extend([
            ("env", "production"),
            ("mail.transports.relay.username", "apikey"),
            (
                "mail.transports.relay.password_env",
                "RWFW_TEST_MAIL_PASSWORD_NEVER_SET",
            ),
        ]);
        let error = setup_error(&entries, Role::Worker);
        assert!(
            error.contains("RWFW_TEST_MAIL_PASSWORD_NEVER_SET"),
            "{error}"
        );
        // The web role sends nothing, and the secret need not be there.
        assert!(setup_with(&config(&entries), &["shop.receipt"], Role::Web, false).is_ok());
    }

    #[test]
    fn the_ses_endpoint_is_https_but_on_the_loopback() {
        let entries = [
            ("env", "production"),
            ("mail.transports.ses.driver", "ses"),
            ("mail.transports.ses.region", "us-east-1"),
            ("mail.transports.ses.endpoint", "http://ses.example.com"),
        ];
        let error = setup_error(&entries, Role::Web);
        if cfg!(feature = "ses") {
            assert!(error.contains("endpoint must be https"), "{error}");
            let mut local = entries;
            local[3] = ("mail.transports.ses.endpoint", "http://127.0.0.1:4566");
            assert!(setup_with(&config(&local), &["shop.receipt"], Role::Web, false).is_ok());
        } else {
            assert!(error.contains("the feature `ses`"), "{error}");
        }
    }

    #[test]
    fn the_safety_net_outside_production() {
        let mut entries = RELAY.to_vec();
        entries.push(("env", "staging"));
        let error = setup_error(&entries, Role::Web);
        assert!(
            error.contains("sends through relay to real mailboxes"),
            "{error}"
        );
        for guard in [
            ("mail.redirect_to", "qa@example.com"),
            ("mail.deliver", "true"),
        ] {
            let mut guarded = entries.clone();
            guarded.push(guard);
            assert!(
                setup_with(&config(&guarded), &["shop.receipt"], Role::Web, false).is_ok(),
                "{guard:?}"
            );
        }
        let allowed = config(&entries)
            .with_override("mail.allow_domains", vec!["example.com"])
            .unwrap();
        assert!(setup_with(&allowed, &["shop.receipt"], Role::Web, false).is_ok());
        // Production delivers; so does a transport on the loopback anywhere.
        let mut production = RELAY.to_vec();
        production.push(("env", "production"));
        assert!(setup_with(&config(&production), &["shop.receipt"], Role::Web, false).is_ok());
        let mut mailpit = RELAY.to_vec();
        mailpit[1] = ("mail.transports.relay.host", "localhost");
        mailpit.extend([("env", "staging"), ("mail.transports.relay.tls", "none")]);
        assert!(setup_with(&config(&mailpit), &["shop.receipt"], Role::Web, false).is_ok());
    }

    #[test]
    fn the_harness_makes_every_transport_memory_before_the_checks() {
        let entries = [
            ("mail.transports.relay.driver", "smtp"),
            ("mail.transports.relay.host", "smtp.example.com"),
            ("mail.transports.relay.username", "apikey"),
            (
                "mail.transports.relay.password_env",
                "RWFW_TEST_MAIL_PASSWORD_NEVER_SET",
            ),
        ];
        let mut harness = AppConfig::for_test("sqlite::memory:").unwrap();
        for (key, value) in entries {
            harness = harness.with_override(key, value).unwrap();
        }
        let config = setup_with(&harness, &["shop.receipt"], Role::Worker, true)
            .unwrap()
            .unwrap();
        assert!(matches!(
            config.transports.get("relay"),
            Some(TransportConfig::Memory)
        ));
    }

    #[test]
    fn the_app_url() {
        let staging = config(&[("env", "staging")]);
        let error = app_url_with(&staging, true, false).unwrap_err().to_string();
        assert!(
            error.contains("app.url is required with a Mailable"),
            "{error}"
        );
        assert_eq!(app_url_with(&staging, false, false).unwrap(), None);
        assert_eq!(
            app_url_with(&staging, true, true).unwrap().as_deref(),
            Some("http://localhost")
        );
        assert_eq!(
            app_url_with(&config(&[("env", "development")]), true, false)
                .unwrap()
                .as_deref(),
            Some("http://localhost:3000")
        );
        let given = config(&[("app.url", "https://app.example.com/")]);
        assert_eq!(
            app_url_with(&given, true, false).unwrap().as_deref(),
            Some("https://app.example.com")
        );
        let bad = config(&[("app.url", "app.example.com")]);
        assert!(app_url_with(&bad, true, false).is_err());
    }

    #[test]
    fn finds_a_stylesheet_link() {
        assert!(has_stylesheet_link(
            "<head><LINK rel=\"stylesheet\" href=\"x.css\"></head>"
        ));
        assert!(!has_stylesheet_link(
            "<link rel=\"icon\" href=\"x.ico\"><style>a{}</style>"
        ));
    }

    fn receipt_options() -> super::super::MailOptions {
        super::super::MailOptions::new("shop/mail/receipt")
    }

    fn no_preview(
        _: crate::app::AppState,
        _: Option<String>,
    ) -> super::super::transport::BoxFuture<'static, anyhow::Result<super::super::OutgoingMessage>>
    {
        Box::pin(async { anyhow::bail!("no preview") })
    }

    fn no_send(
        _: crate::app::AppState,
    ) -> super::super::transport::BoxFuture<
        'static,
        Result<super::super::MailId, super::super::MailSendError>,
    > {
        Box::pin(async { Err(super::super::MailSendError::NotConfigured) })
    }

    /// A Mailable `shop.receipt` whose templates are `shop/mail/receipt.*`.
    static RECEIPT: MailableRegistration = MailableRegistration {
        name: "shop.receipt",
        type_name: "Receipt",
        module_path: "mod_shop::mail",
        options: receipt_options,
        has_failed: false,
        when: None,
        preview: no_preview,
        send_preview: no_send,
    };

    /// The view of a module `shop` whose `templates/` holds `files`.
    fn shop_view(files: &[&str]) -> ViewRenderer {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rwfw_mail_boot_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for file in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "Your receipt.").unwrap();
        }
        ViewRenderer::new(vec![crate::view::TemplateRoot::module("shop", &dir)])
    }

    #[test]
    fn a_mailable_without_a_template_stops_the_boot() {
        let error = check_templates(&shop_view(&[]), &[&RECEIPT])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("mail `shop.receipt` (mod_shop::mail::Receipt)"),
            "{error}"
        );
        assert!(error.contains("shop/mail/receipt.html.j2"), "{error}");
        assert!(error.contains("shop/mail/receipt.txt.j2"), "{error}");
        assert!(error.contains("#[mailable(template"), "{error}");
        // One part is enough; a localized one alone is not the base.
        assert!(check_templates(&shop_view(&["mail/receipt.txt.j2"]), &[&RECEIPT]).is_ok());
        assert!(check_templates(&shop_view(&["mail/receipt.pt.txt.j2"]), &[&RECEIPT]).is_err());
    }
}
