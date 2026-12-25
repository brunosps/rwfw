//! A mail rendered without sending: `/__rwfw/mail` and `app.mail().render(..)`. The `context`
//! runs in a transaction that always rolls back, on both databases.

use std::time::SystemTime;

use anyhow::Context as _;

use super::render::{self, ContextValues, Draft};
use super::transport::{BoxFuture, OutgoingMessage};
use super::{MailContext, MailId, Mailable};
use crate::app::AppState;
use crate::scope::{Scope, ScopedDb};

/// The preview of one Mailable, with its type erased: what `MailableRegistration` keeps.
pub(crate) type PreviewFn =
    fn(AppState, Option<String>) -> BoxFuture<'static, anyhow::Result<OutgoingMessage>>;

/// The enqueue of a Mailable's preview, with its type erased: the button of `/__rwfw/mail`.
pub(crate) type SendFn = fn(AppState) -> BoxFuture<'static, Result<MailId, super::MailSendError>>;

/// `M::preview()`, enqueued through `state.mail`.
pub(crate) fn send_erased<M: Mailable>(
    state: AppState,
) -> BoxFuture<'static, Result<MailId, super::MailSendError>> {
    Box::pin(async move { state.mail.send(M::preview()).await })
}

/// `M::preview()`, rendered in `locale` (or the value's own).
pub(crate) fn preview_erased<M: Mailable>(
    state: AppState,
    locale: Option<String>,
) -> BoxFuture<'static, anyhow::Result<OutgoingMessage>> {
    Box::pin(render_value(state, M::preview(), locale))
}

/// Render `value` as the worker would, without the ledger, the budgets or a transport.
pub(crate) async fn render_value<M: Mailable>(
    state: AppState,
    value: M,
    locale: Option<String>,
) -> anyhow::Result<OutgoingMessage> {
    let Some(mail) = state.mail.inner.clone() else {
        anyhow::bail!("mail is not set up: the app has no mail transports");
    };
    let config = &mail.config;
    let id = MailId::new();
    let stamped = crate::i18n::current().map(|locale| locale.tag().to_string());
    let locale = render::template_tag(
        M::NAME,
        locale.or_else(|| value.locale()),
        stamped.as_deref(),
        state.default_locale().tag(),
    );
    let speaks = state.i18n.locale_for(locale.as_deref());
    let envelope = speaks.sync_scope(|| value.envelope());
    envelope
        .check()
        .map_err(|reason| anyhow::anyhow!("the envelope of mail `{}`: {reason}", M::NAME))?;
    let from = envelope
        .from_address()
        .or(config.from.as_ref())
        .cloned()
        .with_context(|| {
            format!(
                "mail `{}` has no sender: set mail.from, or .from(..) in its envelope",
                M::NAME
            )
        })?;
    let routed = envelope.route(config);
    let scope = Scope::unscoped("the preview of a mail");
    let tx = scope.begin(&state.db).await?.into_inner();
    let db = ScopedDb::held(scope, tx);
    let mut mctx = MailContext {
        state: state.clone(),
        db: db.clone(),
        mail_id: id,
        attempt: 1,
        locale: locale.clone(),
        attachments: Vec::new(),
        preview: true,
    };
    let result = speaks.clone().scope(value.context(&mut mctx)).await;
    if let Some(tx) = db.take_transaction().await {
        tx.rollback().await?;
    }
    let context = result.map_err(|error| anyhow::anyhow!("context: {error}"))?;
    let attachments = std::mem::take(&mut mctx.attachments);
    if let Some(text) = render::attachments_too_large(&attachments, config.max_attachments_mb) {
        anyhow::bail!("{text}");
    }

    let template = M::options().template;
    let templates = render::templates(&state.view, template, locale.as_deref());
    if templates.is_empty() {
        let [html, text] = render::base_paths(template);
        anyhow::bail!(
            "mail `{}` has no template: neither {html} nor {text}",
            M::NAME
        );
    }
    let context = render::template_context(
        ContextValues {
            app_title: mail.app_title.clone(),
            app_url: mail.app_url.clone(),
            locale: locale.as_deref(),
            name: M::NAME,
            id,
            subject: envelope.subject_line(),
        },
        context,
    )?;
    let parts = speaks.sync_scope(|| {
        render::render_templates(&state.view, &templates, &context, envelope.subject_line())
    })?;
    let reply_to = routed
        .keep_reply_to
        .then(|| {
            envelope
                .reply_to_address()
                .or(config.reply_to.as_ref())
                .cloned()
        })
        .flatten();
    let draft = Draft {
        name: M::NAME,
        id,
        message_id: render::message_id(id, &from),
        from,
        reply_to,
        routed,
        subject: parts
            .subject
            .unwrap_or_else(|| envelope.subject_line().to_string()),
        headers: envelope.extra_headers().to_vec(),
        locale,
        html: parts.html,
        text: parts.text,
        attachments,
        date: SystemTime::from(state.clock.now()),
    };
    let clock = state.clock.clone();
    tokio::task::spawn_blocking(move || clock.sync_scope(|| render::finish(draft)))
        .await
        .context("the render of the mail")?
}
