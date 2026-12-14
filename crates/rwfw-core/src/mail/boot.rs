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
    let section = app.mail()?;
    let tests = app.is_test_harness() || app.is_test();
    let mut config = match section {
        Some(config) if !config.transports.is_empty() => config,
        other => {
            let base = other.unwrap_or_default();
            if tests {
                implicit(base, IMPLICIT_MEMORY, TransportConfig::Memory)
            } else if app.is_development_declared() {
                implicit(base, IMPLICIT_LOG, TransportConfig::Log)
            } else if mailables.is_empty() {
                return Ok(None);
            } else {
                anyhow::bail!(
                    "mail has no transport: set mail.transports (a transport with driver: log \
                     keeps the mails off the network)"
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
    check(app, &config, role)?;
    if config.redirect_to.is_some() && !config.allow_domains.is_empty() {
        tracing::warn!(
            target: super::run::TARGET,
            "mail.redirect_to and mail.allow_domains are both set: redirect_to wins, and \
             allow_domains is ignored"
        );
    }
    Ok(Some(config))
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

fn check(app: &AppConfig, config: &MailConfig, role: Role) -> anyhow::Result<()> {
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
                        if std::env::var(variable).map_or(true, |value| value.trim().is_empty())
                        {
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
    let tests = app.is_test_harness() || app.is_test();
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
pub(crate) async fn check_table(
    db: &sea_orm::DatabaseConnection,
    mailables: &[&'static MailableRegistration],
) {
    if mailables.is_empty() {
        return;
    }
    match super::ledger::table_exists(db).await {
        Ok(true) => {}
        Ok(false) => tracing::error!(
            target: super::run::TARGET,
            "the table rwfw_mails is missing: run migrate; every mail is refused until it exists"
        ),
        Err(error) => tracing::warn!(
            target: super::run::TARGET,
            "could not look for the table rwfw_mails: {error}"
        ),
    }
}

/// The base of a mail's links: `app.url`; in the declared development and in the tests, a
/// default on `localhost`. Required with a Mailable anywhere else.
pub(crate) fn app_url(app: &AppConfig, has_mailables: bool) -> anyhow::Result<Option<String>> {
    if let Some(url) = app.app_url() {
        let Some(base) = crate::view::absolute::base(&url) else {
            anyhow::bail!(
                "app.url `{url}` is not an http or https URL without a query (https://app.example.com)"
            );
        };
        return Ok(Some(base));
    }
    if app.is_test_harness() || app.is_test() {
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

    #[test]
    fn finds_a_stylesheet_link() {
        assert!(has_stylesheet_link("<head><LINK rel=\"stylesheet\" href=\"x.css\"></head>"));
        assert!(!has_stylesheet_link("<link rel=\"icon\" href=\"x.ico\"><style>a{}</style>"));
    }
}
