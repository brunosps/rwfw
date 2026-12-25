//! A mail's render (`docs/specs/r22-email.md`, sections 2 and 4): the templates by the
//! locale, the context with the absolute URLs, the CSS moved into the elements, the text made
//! from the HTML, and the MIME message.

use std::sync::Arc;
use std::time::SystemTime;

use anyhow::Context as _;
use lettre::message::header::{ContentType, HeaderName, HeaderValue};
use lettre::message::{Attachment as AttachmentPart, Message, MultiPart, SinglePart};
use minijinja::{Value, context};

use super::envelope::{MAX_SUBJECT, Routed};
use super::transport::OutgoingMessage;
use super::{Address, Attachment, MailId};
use crate::view::ViewRenderer;
use crate::view::absolute;

/// The width the text made from the HTML wraps at.
const TEXT_WIDTH: usize = 78;

/// What a mail is, before and after its encoding: what a test reads in `SentMail`.
#[derive(Debug, Clone)]
pub(crate) struct Rendered {
    pub(crate) from: Address,
    pub(crate) to: Vec<Address>,
    pub(crate) cc: Vec<Address>,
    pub(crate) bcc: Vec<Address>,
    pub(crate) reply_to: Option<Address>,
    pub(crate) subject: String,
    /// The HTML part, after the CSS was inlined.
    pub(crate) html: Option<String>,
    pub(crate) text: String,
    /// The headers, as written before the encoding.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) attachments: Vec<Attachment>,
}

/// The templates of a mail: the files that exist, after the locale's fallback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Templates {
    pub(crate) html: Option<String>,
    pub(crate) text: Option<String>,
    /// `<base>.subject.txt.j2`, optional: it is not one of the parts that make a mail.
    pub(crate) subject: Option<String>,
}

impl Templates {
    pub(crate) fn is_empty(&self) -> bool {
        self.html.is_none() && self.text.is_none()
    }
}

/// A BCP 47 tag, normalized: `pt-br` → `pt-BR`, `zh-hant-tw` → `zh-Hant-TW` ([`crate::i18n::locale_tag`]).
pub(crate) use crate::i18n::locale_tag;

/// The tag a mail is rendered in: the Mailable's `own`, else the one `stamped` when it was
/// enqueued, else `app.locale` (`app_locale`). `None` renders the templates without a locale:
/// that is the case when none of the first two says anything but the `en` of an app whose
/// `app.locale` is `en`, so the default does not start to prefer `<base>.en.html.j2`.
pub(crate) fn template_tag(
    mailable: &str,
    own: Option<String>,
    stamped: Option<&str>,
    app_locale: &str,
) -> Option<String> {
    let own = own.and_then(|tag| {
        let found = locale_tag(&tag);
        if found.is_none() {
            tracing::warn!(target: super::run::TARGET, mail = mailable, locale = %tag,
                "the locale of the Mailable is not a BCP 47 tag; it is left aside");
        }
        found
    });
    own.or_else(|| {
        let tag = stamped
            .and_then(locale_tag)
            .unwrap_or_else(|| app_locale.to_string());
        (tag != "en" || app_locale != "en").then_some(tag)
    })
}

/// The names tried for one part, the most specific first: `billing/mail/receipt.pt-BR.html.j2`,
/// `billing/mail/receipt.pt.html.j2`, `billing/mail/receipt.html.j2`.
fn candidates(base: &str, locale: Option<&str>, extension: &str) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(locale) = locale {
        let subtags: Vec<&str> = locale.split('-').collect();
        for end in (1..=subtags.len()).rev() {
            names.push(format!("{base}.{}.{extension}", subtags[..end].join("-")));
        }
    }
    names.push(format!("{base}.{extension}"));
    names
}

/// The templates of the mail whose base path is `base` (`billing/mail/receipt`), each part by
/// itself.
pub(crate) fn templates(view: &ViewRenderer, base: &str, locale: Option<&str>) -> Templates {
    let find = |extension: &str| {
        candidates(base, locale, extension)
            .into_iter()
            .find(|name| view.has_template(name))
    };
    Templates {
        html: find("html.j2"),
        text: find("txt.j2"),
        subject: find("subject.txt.j2"),
    }
}

/// The two paths the boot looks for, for its message.
pub(crate) fn base_paths(base: &str) -> [String; 2] {
    [format!("{base}.html.j2"), format!("{base}.txt.j2")]
}

/// What rwfw puts in a mail's template context.
pub(crate) struct ContextValues<'a> {
    pub(crate) app_title: String,
    /// `app.url`, without the trailing slash.
    pub(crate) app_url: Option<String>,
    pub(crate) locale: Option<&'a str>,
    pub(crate) name: &'a str,
    pub(crate) id: MailId,
    pub(crate) subject: &'a str,
}

/// The context of the templates: `context`'s value over rwfw's, and the hidden base of the
/// URLs over both. The base is the `app_url` of the final context.
pub(crate) fn template_context(values: ContextValues<'_>, user: Value) -> anyhow::Result<Value> {
    let user = if user.is_undefined() || user.is_none() {
        context! {}
    } else if matches!(user.kind(), minijinja::value::ValueKind::Map) {
        user
    } else {
        anyhow::bail!(
            "the context of mail `{}` is not a map: return context! {{ .. }} or a struct",
            values.name
        );
    };
    let ours = context! {
        app_title => values.app_title,
        app_url => values.app_url,
        locale => values.locale,
        mail => context! { name => values.name, id => values.id.to_string() },
        subject => values.subject,
    };
    let merged = minijinja::value::merge_maps([ours, user]);
    let app_url = merged
        .get_attr("app_url")
        .ok()
        .filter(|value| !value.is_undefined() && !value.is_none());
    let base = match &app_url {
        Some(value) => {
            let text = value.as_str().unwrap_or_default();
            absolute::base(text).with_context(|| {
                format!(
                    "the app_url of mail `{}` is not an http or https URL without a query",
                    values.name
                )
            })?
        }
        None => anyhow::bail!(
            "mail `{}` has no base for its links: set app.url, or app_url in its context",
            values.name
        ),
    };
    Ok(minijinja::value::merge_maps([
        merged,
        context! { __rwfw_base_url => base },
    ]))
}

/// The parts as rendered: the HTML, the text and the subject, each when its template exists.
pub(crate) struct Parts {
    pub(crate) html: Option<String>,
    pub(crate) text: Option<String>,
    /// The subject from `<base>.subject.txt.j2`, over the envelope's.
    pub(crate) subject: Option<String>,
}

/// Render the parts, the subject first: the others read it as `subject`, in place of the
/// envelope's (`envelope_subject`), unless the mail's context has a `subject` of its own.
///
/// The error is the MiniJinja error's `Display`, never its `Debug`, which prints the variables'
/// values.
pub(crate) fn render_templates(
    view: &ViewRenderer,
    templates: &Templates,
    context: &Value,
    envelope_subject: &str,
) -> anyhow::Result<Parts> {
    let render = |name: &Option<String>, context: &Value| -> anyhow::Result<Option<String>> {
        let Some(name) = name else {
            return Ok(None);
        };
        view.render_to_string(name, context.clone())
            .map(Some)
            .map_err(|error| anyhow::anyhow!("template {name}: {}", template_error(&error)))
    };
    let subject = match (&templates.subject, render(&templates.subject, context)?) {
        (Some(name), Some(rendered)) => Some(clean_subject(name, &rendered)?),
        _ => None,
    };
    let ours = context
        .get_attr("subject")
        .is_ok_and(|value| value.as_str() == Some(envelope_subject));
    let context = match &subject {
        Some(subject) if ours => {
            minijinja::value::merge_maps([context.clone(), context! { subject => subject }])
        }
        _ => context.clone(),
    };
    Ok(Parts {
        html: render(&templates.html, &context)?,
        text: render(&templates.text, &context)?,
        subject,
    })
}

/// The subject a template rendered, as `Envelope::subject` keeps one: trimmed, a line break
/// a space, no NUL, and at most 998 bytes. `name` is the template, for the message.
fn clean_subject(name: &str, rendered: &str) -> anyhow::Result<String> {
    let rendered = rendered.replace('\0', "");
    let subject: String = rendered
        .trim()
        .chars()
        .map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c })
        .collect();
    if subject.is_empty() {
        anyhow::bail!("template {name}: the subject is empty");
    }
    if subject.len() > MAX_SUBJECT {
        anyhow::bail!(
            "template {name}: the subject has {} bytes; it takes at most {MAX_SUBJECT}",
            subject.len()
        );
    }
    Ok(subject)
}

/// A MiniJinja error and its causes, by `Display`.
fn template_error(error: &minijinja::Error) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// The CSS of the `<style>`s moved into each element; the media queries stay, and no
/// stylesheet is fetched (a `<link rel="stylesheet">` leaves the message).
pub(crate) fn inline_css(html: &str) -> anyhow::Result<String> {
    css_inline::CSSInliner::options()
        .load_remote_stylesheets(false)
        .keep_at_rules(true)
        .build()
        .inline(html)
        .map_err(|error| anyhow::anyhow!("the CSS of the mail: {error}"))
}

/// The text part made from the HTML: the links in notes, what is `display: none` out, the
/// tables in columns.
pub(crate) fn html_to_text(html: &str) -> anyhow::Result<String> {
    let text = html2text::config::plain()
        .use_doc_css()
        .no_table_borders()
        .link_footnotes(true)
        .string_from_read(html.as_bytes(), TEXT_WIDTH)
        .map_err(|error| anyhow::anyhow!("the text of the mail: {error}"))?;
    Ok(tidy_text(&text))
}

/// No spaces at the ends of the lines, at most one blank line in a row, one newline at the end.
fn tidy_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 || out.is_empty() {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

/// What the blocking part of the render takes: the parts as rendered, and the envelope.
pub(crate) struct Draft {
    pub(crate) name: &'static str,
    pub(crate) id: MailId,
    pub(crate) message_id: String,
    pub(crate) from: Address,
    pub(crate) reply_to: Option<Address>,
    pub(crate) routed: Routed,
    pub(crate) subject: String,
    /// The extra headers of the envelope.
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) locale: Option<String>,
    pub(crate) html: Option<String>,
    pub(crate) text: Option<String>,
    pub(crate) attachments: Vec<Attachment>,
    pub(crate) date: SystemTime,
}

/// The CSS, the text and the MIME message: CPU work, for `spawn_blocking`.
pub(crate) fn finish(draft: Draft) -> anyhow::Result<OutgoingMessage> {
    let html = draft.html.as_deref().map(inline_css).transpose()?;
    let text = match (&draft.text, &html) {
        (Some(text), _) => text.clone(),
        (None, Some(html)) => html_to_text(html)?,
        (None, None) => anyhow::bail!("mail `{}` has no part to send", draft.name),
    };
    let routed = &draft.routed;
    let recipients: Vec<String> = routed
        .all()
        .map(|address| address.email().to_string())
        .collect();
    if recipients.is_empty() {
        anyhow::bail!("mail `{}` has no recipient", draft.name);
    }

    let mut headers: Vec<(String, String)> = Vec::new();
    let list = |addresses: &[Address]| {
        addresses
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut builder = Message::builder()
        .from(draft.from.mailbox())
        .subject(draft.subject.clone())
        .message_id(Some(draft.message_id.clone()))
        .date(draft.date);
    headers.push(("From".into(), draft.from.to_string()));
    for address in &routed.to {
        builder = builder.to(address.mailbox());
    }
    if !routed.to.is_empty() {
        headers.push(("To".into(), list(&routed.to)));
    }
    for address in &routed.cc {
        builder = builder.cc(address.mailbox());
    }
    if !routed.cc.is_empty() {
        headers.push(("Cc".into(), list(&routed.cc)));
    }
    if let Some(reply_to) = &draft.reply_to {
        builder = builder.reply_to(reply_to.mailbox());
        headers.push(("Reply-To".into(), reply_to.to_string()));
    }
    headers.push(("Subject".into(), draft.subject.clone()));
    headers.push(("Message-ID".into(), draft.message_id.clone()));

    let mut extra: Vec<(String, String)> = vec![("Auto-Submitted".into(), "auto-generated".into())];
    if let Some(locale) = &draft.locale {
        extra.push(("Content-Language".into(), locale.clone()));
    }
    if let Some(original) = &routed.original_to {
        extra.push(("X-Rwfw-Original-To".into(), original.clone()));
    }
    extra.extend(draft.headers.iter().cloned());
    for (name, value) in &extra {
        let header = HeaderName::new_from_ascii(name.clone())
            .map_err(|_| anyhow::anyhow!("the header name `{name}` is not valid"))?;
        builder = builder.raw_header(HeaderValue::new(header, value.clone()));
        headers.push((name.clone(), value.clone()));
    }

    let sender = draft.from.lettre_address();
    let envelope = lettre::address::Envelope::new(
        Some(sender),
        routed.all().map(Address::lettre_address).collect(),
    )
    .context("the envelope of the mail")?;
    builder = builder.envelope(envelope);

    let text_part = SinglePart::builder()
        .header(ContentType::TEXT_PLAIN)
        .body(text.clone());
    let body = html.as_ref().map(|html| {
        MultiPart::alternative()
            .singlepart(text_part.clone())
            .singlepart(
                SinglePart::builder()
                    .header(ContentType::TEXT_HTML)
                    .body(html.clone()),
            )
    });
    let message = if draft.attachments.is_empty() {
        match body {
            Some(alternative) => builder.multipart(alternative),
            None => builder.singlepart(text_part),
        }
    } else {
        let mut mixed = match body {
            Some(alternative) => MultiPart::mixed().multipart(alternative),
            None => MultiPart::mixed().singlepart(text_part),
        };
        for attachment in &draft.attachments {
            let content_type = ContentType::parse(&attachment.mime)
                .unwrap_or_else(|_| ContentType::parse("application/octet-stream").expect("valid"));
            mixed = mixed.singlepart(
                AttachmentPart::new(attachment.name.clone())
                    .body(attachment.bytes.clone(), content_type),
            );
        }
        builder.multipart(mixed)
    }
    .map_err(|error| anyhow::anyhow!("the MIME message: {error}"))?;

    let rendered = Rendered {
        from: draft.from.clone(),
        to: routed.to.clone(),
        cc: routed.cc.clone(),
        bcc: routed.bcc.clone(),
        reply_to: draft.reply_to.clone(),
        subject: draft.subject,
        html,
        text,
        headers,
        attachments: draft.attachments,
    };
    Ok(OutgoingMessage {
        raw: Arc::new(message.formatted()),
        sender: draft.from.email().to_string(),
        recipients,
        message_id: draft.message_id,
        mail_id: draft.id,
        mailable: draft.name,
        rendered: Arc::new(rendered),
    })
}

/// The `Message-ID` of a mail: `<id@domain of the From>`, the domain in ASCII.
pub(crate) fn message_id(id: MailId, from: &Address) -> String {
    format!("<{id}@{}>", from.domain())
}

/// The attachments' sum over `max_mb`: the text of the `too_large` death.
pub(crate) fn attachments_too_large(attachments: &[Attachment], max_mb: u32) -> Option<String> {
    let total: usize = attachments
        .iter()
        .map(|attachment| attachment.bytes.len())
        .sum();
    let limit = (max_mb as usize) << 20;
    (total > limit).then(|| {
        format!(
            "the attachments have {:.1} MB; mail.max_attachments_mb is {max_mb}",
            total as f64 / f64::from(1u32 << 20)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_a_locale() {
        assert_eq!(locale_tag("pt-br").as_deref(), Some("pt-BR"));
        assert_eq!(locale_tag("PT_br").as_deref(), Some("pt-BR"));
        assert_eq!(locale_tag("zh-hant-tw").as_deref(), Some("zh-Hant-TW"));
        assert_eq!(locale_tag("es-419").as_deref(), Some("es-419"));
        assert_eq!(locale_tag("en").as_deref(), Some("en"));
        assert_eq!(locale_tag("../x"), None);
        assert_eq!(locale_tag("english"), None);
        assert_eq!(locale_tag("pt-"), None);
    }

    #[test]
    fn tries_the_locale_then_its_language_then_none() {
        assert_eq!(
            candidates("billing/mail/receipt", Some("pt-BR"), "html.j2"),
            [
                "billing/mail/receipt.pt-BR.html.j2",
                "billing/mail/receipt.pt.html.j2",
                "billing/mail/receipt.html.j2"
            ]
        );
        assert_eq!(candidates("a/mail/b", None, "txt.j2"), ["a/mail/b.txt.j2"]);
    }

    #[test]
    fn the_text_leaves_the_hidden_preheader_and_notes_the_links() {
        let html = inline_css(
            "<html><head><style>p{color:red}@media (max-width:600px){p{color:blue}}</style>\
             </head><body><div style=\"display: none\">preheader</div>\
             <p>Hello <a href=\"https://app.example.com/orders/1\">your order</a></p></body></html>",
        )
        .unwrap();
        assert!(html.contains("style=\"color: red"), "{html}");
        assert!(html.contains("@media"), "{html}");
        let text = html_to_text(&html).unwrap();
        assert!(!text.contains("preheader"), "{text}");
        assert!(text.contains("https://app.example.com/orders/1"), "{text}");
    }

    #[test]
    fn a_remote_stylesheet_leaves_the_message() {
        let html = inline_css(
            "<html><head><link rel=\"stylesheet\" href=\"https://cdn.example.com/x.css\"></head>\
             <body><p>x</p></body></html>",
        )
        .unwrap();
        assert!(!html.contains("cdn.example.com"), "{html}");
    }

    #[test]
    fn the_context_of_the_mail_wins_and_the_base_is_hidden() {
        let values = || ContextValues {
            app_title: "Shop".into(),
            app_url: Some("https://shop.example.com".into()),
            locale: None,
            name: "billing.receipt",
            id: MailId::new(),
            subject: "Your receipt",
        };
        let ctx = template_context(values(), context! { app_title => "Tenant shop" }).unwrap();
        assert_eq!(
            ctx.get_attr("app_title").unwrap().as_str(),
            Some("Tenant shop")
        );
        assert_eq!(
            ctx.get_attr("__rwfw_base_url").unwrap().as_str(),
            Some("https://shop.example.com")
        );
        let tenant = template_context(
            values(),
            context! { app_url => "https://acme.example.com/" },
        )
        .unwrap();
        assert_eq!(
            tenant.get_attr("__rwfw_base_url").unwrap().as_str(),
            Some("https://acme.example.com")
        );
        let error = template_context(values(), context! { app_url => "javascript:x" }).unwrap_err();
        assert!(
            error.to_string().contains("not an http or https URL"),
            "{error}"
        );
        let error = template_context(values(), Value::from(3)).unwrap_err();
        assert!(error.to_string().contains("is not a map"), "{error}");
    }

    #[test]
    fn a_subject_template_is_trimmed_and_on_one_line() {
        assert_eq!(clean_subject("t", "  Hi\r\nthere \n").unwrap(), "Hi  there");
        assert!(
            clean_subject("shop/mail/x.subject.txt.j2", " \n")
                .unwrap_err()
                .to_string()
                .contains("shop/mail/x.subject.txt.j2: the subject is empty")
        );
        assert!(clean_subject("t", &"x".repeat(998)).is_ok());
        assert!(clean_subject("t", &"x".repeat(999)).is_err());
    }

    #[test]
    fn the_subject_template_has_its_locale_fallback() {
        assert_eq!(
            candidates("a/mail/b", Some("pt-BR"), "subject.txt.j2"),
            [
                "a/mail/b.pt-BR.subject.txt.j2",
                "a/mail/b.pt.subject.txt.j2",
                "a/mail/b.subject.txt.j2"
            ]
        );
    }

    #[test]
    fn tidies_the_text() {
        assert_eq!(tidy_text("\n\na  \n\n\n\nb\n\n"), "a\n\nb\n");
    }
}
