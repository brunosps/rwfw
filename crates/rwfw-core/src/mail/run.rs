//! One attempt of the worker at a mail, the `run` of [`MailJob<M>`]
//! (`docs/specs/r22-email.md`, section 3, steps 1 to 6, and sections 6 to 8).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::anyhow;
use chrono::{DateTime, Utc};
use sea_orm::{DatabaseConnection, DbErr};

use super::envelope::Routed;
use super::ledger::{self, MailState, NewRecord};
use super::mailable::MailErrorKind;
use super::render::{self, ContextValues, Draft};
use super::scrub::scrub;
use super::send::Inner as MailInner;
use super::transport::{BoxFuture, Delivered, Gate, OutgoingMessage, Refusal, budget_name};
use super::{Address, MailContext, MailId, MailJob, Mailable, OnUncertain};
use crate::budget::{Outcome, Permit, Reason, Refused};
use crate::jobs::{JobContext, JobError};

pub(crate) const TARGET: &str = "rwfw::mail";

/// How long the worker waits in the process for a slot or the rate of a budget.
const BUDGET_WAIT: Duration = Duration::from_secs(30);
/// The budget's `max_pause`: the pause of a quota.
pub(crate) const MAX_PAUSE: Duration = Duration::from_secs(15 * 60);
/// The pause of a transport that asked to wait without saying how long, without a budget.
const DEFAULT_PAUSE: Duration = Duration::from_secs(60);

pub(crate) async fn run<M: Mailable>(job: MailJob<M>, ctx: JobContext) -> Result<(), JobError> {
    let state = ctx.state().clone();
    let Some(mail) = state.mail.inner.clone() else {
        return Err(JobError::msg(
            "mail is not set up in this process: it has no mail transports",
        ));
    };
    let control = ctx.control().clone();
    let id = job.id;
    let run = ctx.runs();
    let options = M::options();
    let clock = state.clock.clone();
    let now = move || clock.now();

    // 1. The ledger's row.
    let row = ledger::read(&control, id).await.map_err(retry_db)?;
    let mut uncertain_on: Option<String> = None;
    if let Some(found) = &row {
        match found.state {
            MailState::Sent => {
                tracing::info!(target: TARGET, mail = M::NAME, mail_id = %id,
                    "mail already sent by an earlier attempt; the job completes");
                return Ok(());
            }
            MailState::Skipped
            | MailState::Uncertain
            | MailState::Failed
            | MailState::Cancelled => {
                tracing::warn!(target: TARGET, mail = M::NAME, mail_id = %id,
                    state = %found.state, "mail is already final; the job completes without sending");
                return Ok(());
            }
            MailState::Sending => {
                let transport = found.transport.clone();
                match options.on_uncertain {
                    OnUncertain::Resend => {
                        if !ledger::take_over(&control, id, found.run, now())
                            .await
                            .map_err(retry_db)?
                        {
                            return Err(JobError::msg("the mail's row changed under this attempt"));
                        }
                        tracing::warn!(target: TARGET, mail = M::NAME, mail_id = %id,
                            transport = transport.as_deref().unwrap_or("?"),
                            "an earlier attempt may have sent this mail; sending again \
                             (on_uncertain = resend): the recipients may get two copies");
                        uncertain_on = transport;
                    }
                    OnUncertain::Skip => {
                        ledger::sending_uncertain(
                            &control,
                            id,
                            found.run.unwrap_or_default(),
                            "an earlier attempt passed the point of no return and left no outcome",
                            now(),
                        )
                        .await
                        .map_err(retry_db)?;
                        return Err(JobError::fatal(anyhow!(
                            "the mail may have been sent by an earlier attempt (on_uncertain = skip)"
                        )));
                    }
                }
            }
            MailState::Queued => uncertain_on = found.uncertain_on.clone(),
        }
    }

    // 2. The envelope, routed. The envelope, the context and the templates run in the mail's
    // locale.
    let locale = render::template_tag(
        M::NAME,
        job.data.locale(),
        job.locale.as_deref(),
        state.default_locale().tag(),
    );
    let speaks = state.i18n.locale_for(locale.as_deref());
    let envelope = speaks.sync_scope(|| job.data.envelope());
    let addresses: Vec<Address> = envelope.recipients().cloned().collect();
    let clean = |text: &str| scrub(text, &addresses);
    let config = &mail.config;
    let from = envelope.from_address().or(config.from.as_ref()).cloned();
    let routed = envelope.route(config);
    if row.is_none() {
        let sender = from
            .as_ref()
            .map(|from| from.email().to_string())
            .unwrap_or_default();
        let subject = ledger_subject(&options, envelope.subject_line());
        let tenant = ctx.scope().tenant_id().unwrap_or_default().to_string();
        ledger::insert(
            &control,
            &NewRecord {
                id,
                mailable: &job.data.__ledger_name(),
                tenant: &tenant,
                job_id: Some(ctx.id().0),
                message_id: &job.message_id,
                sender: &sender,
                recipients: envelope.recipients_json(),
                subject: &subject,
            },
            now(),
        )
        .await
        .map_err(retry_db)?;
    }
    let fatal = |reason: &'static str, text: String| {
        let control = control.clone();
        let clean_text = clean(&text);
        let at = now();
        async move {
            ledger::set_reason(&control, id, reason, &text, at)
                .await
                .map_err(retry_db)?;
            Err::<(), JobError>(JobError::fatal(anyhow!(clean_text)))
        }
    };
    if let Err(reason) = envelope.check() {
        return fatal(
            "fatal",
            format!("the envelope of mail `{}`: {reason}", M::NAME),
        )
        .await;
    }
    let Some(from) = from else {
        return fatal(
            "fatal",
            format!(
                "mail `{}` has no sender: set mail.from, or .from(..) in its envelope",
                M::NAME
            ),
        )
        .await;
    };
    if routed.is_empty() {
        ledger::to_skipped(
            &control,
            id,
            "every recipient is outside mail.allow_domains",
            now(),
        )
        .await
        .map_err(retry_db)?;
        tracing::info!(target: TARGET, mail = M::NAME, mail_id = %id,
            "mail skipped: every recipient is outside mail.allow_domains");
        return Ok(());
    }
    if routed.removed > 0 {
        tracing::info!(target: TARGET, mail = M::NAME, mail_id = %id,
            removed = routed.removed, "recipients outside mail.allow_domains left the mail");
    }

    // 3. The budgets of the transports, without taking a slot.
    let order = order(&config.send_by, uncertain_on.as_deref());
    if let Some(until) = all_blocked(&state, &mail, &order).await {
        return Err(JobError::wait_until(until));
    }

    // 4. The context, the render and the message.
    let mut mctx = MailContext {
        state: state.clone(),
        db: ctx.db().clone(),
        mail_id: id,
        attempt: ctx.attempt(),
        locale: locale.clone(),
        attachments: Vec::new(),
        preview: false,
    };
    let value = match speaks.clone().scope(job.data.context(&mut mctx)).await {
        Ok(value) => value,
        Err(error) => match error.kind {
            MailErrorKind::Skip(why) => {
                ledger::to_skipped(&control, id, &why, now())
                    .await
                    .map_err(retry_db)?;
                tracing::info!(target: TARGET, mail = M::NAME, mail_id = %id, "mail skipped");
                return Ok(());
            }
            MailErrorKind::Fatal(why) => {
                return fatal("fatal", format!("context: {why}")).await;
            }
            MailErrorKind::Error(error) => {
                let text = format!("context: {error:#}");
                let _ = ledger::note_error(&control, id, None, &text, now()).await;
                return Err(JobError::msg(clean(&text)));
            }
        },
    };
    ctx.db().commit().await.map_err(retry_db)?;
    let attachments = std::mem::take(&mut mctx.attachments);
    if let Some(text) = render::attachments_too_large(&attachments, config.max_attachments_mb) {
        return fatal("too_large", text).await;
    }
    let template = options.template;
    let templates = render::templates(&state.view, template, locale.as_deref());
    if templates.is_empty() {
        let [html, text] = render::base_paths(template);
        return Err(JobError::msg(format!(
            "mail `{}` has no template: neither {html} nor {text}",
            M::NAME
        )));
    }
    let failed_render = |error: anyhow::Error| {
        let text = format!("{error:#}");
        let control = control.clone();
        let clean_text = clean(&text);
        let at = now();
        async move {
            let _ = ledger::note_error(&control, id, None, &text, at).await;
            JobError::msg(clean_text)
        }
    };
    let context = match render::template_context(
        ContextValues {
            app_title: mail.app_title.clone(),
            app_url: mail.app_url.clone(),
            locale: locale.as_deref(),
            name: M::NAME,
            id,
            subject: envelope.subject_line(),
        },
        value,
    ) {
        Ok(context) => context,
        Err(error) => return Err(failed_render(error).await),
    };
    let rendered = speaks.sync_scope(|| {
        render::render_templates(&state.view, &templates, &context, envelope.subject_line())
    });
    let parts = match rendered {
        Ok(parts) => parts,
        Err(error) => return Err(failed_render(error).await),
    };
    // The ledger got the envelope's subject at the enqueue; a template's replaces it.
    if let Some(subject) = &parts.subject {
        let kept = ledger_subject(&options, subject);
        ledger::set_subject(&control, id, &kept, now())
            .await
            .map_err(retry_db)?;
    }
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
        message_id: job.message_id.clone(),
        from,
        reply_to,
        routed: routed.clone(),
        subject: parts
            .subject
            .unwrap_or_else(|| envelope.subject_line().to_string()),
        headers: envelope.extra_headers().to_vec(),
        locale,
        html: parts.html,
        text: parts.text,
        attachments,
        date: SystemTime::from(now()),
    };
    let message = match ctx.spawn_blocking(move |_| render::finish(draft)).await {
        Ok(message) => message,
        Err(error) => return Err(failed_render(error).await),
    };

    // 5. The transports.
    let attempt = Attempt {
        ctx: &ctx,
        mail: &mail,
        control: &control,
        id,
        run,
        name: M::NAME,
        on_uncertain: options.on_uncertain,
        message: &message,
        routed: &routed,
        clean: &clean,
    };
    attempt.send(&order).await
}

/// The subject the ledger keeps.
pub(crate) fn ledger_subject(options: &super::MailOptions, subject: &str) -> String {
    if options.sensitive && !options.ledger_subject {
        "<sensitive>".to_string()
    } else {
        subject.to_string()
    }
}

/// The order of the transports: `send_by`, after an ambiguous one, starting with it.
fn order(send_by: &[String], uncertain_on: Option<&str>) -> Vec<String> {
    let mut order: Vec<String> = send_by.to_vec();
    if let Some(first) = uncertain_on
        && let Some(at) = order.iter().position(|name| name == first)
    {
        let name = order.remove(at);
        order.insert(0, name);
    }
    order
}

/// When every transport is paused or has its circuit open: the end of the shortest pause.
async fn all_blocked(
    state: &crate::app::AppState,
    mail: &MailInner,
    order: &[String],
) -> Option<DateTime<Utc>> {
    let mut until: Option<DateTime<Utc>> = None;
    for name in order {
        if !mail.transports.budgeted.contains(name) {
            return None;
        }
        let budget = budget_name(name);
        state.budgets.try_get(&budget)?;
        let show = state.budgets.show(&budget, "").await.ok()?;
        let blocked = show.paused_until.or(show.probe_until)?;
        until = Some(until.map_or(blocked, |until| until.min(blocked)));
    }
    until
}

/// One attempt through the transports, once the message is built.
struct Attempt<'a, F: Fn(&str) -> String> {
    ctx: &'a JobContext,
    mail: &'a MailInner,
    control: &'a DatabaseConnection,
    id: MailId,
    run: i32,
    name: &'static str,
    on_uncertain: OnUncertain,
    message: &'a OutgoingMessage,
    routed: &'a Routed,
    clean: &'a F,
}

/// What the transports that did not take the mail said, in this attempt.
#[derive(Default)]
struct Tally {
    /// `relay: not taken: ..`, with the provider's text.
    errors: Vec<String>,
    /// When the transports that asked to wait, or whose budget refused, may take it.
    waits: Vec<DateTime<Utc>>,
    /// The transports that refused the message, and whether all for its size.
    refused_message: usize,
    all_too_large: bool,
}

impl<F: Fn(&str) -> String> Attempt<'_, F> {
    fn now(&self) -> DateTime<Utc> {
        self.ctx.state().clock.now()
    }

    async fn send(&self, order: &[String]) -> Result<(), JobError> {
        let mut tally = Tally {
            all_too_large: true,
            ..Tally::default()
        };
        for transport in order {
            let Some(driver) = self.mail.transports.get(transport) else {
                tally.errors.push(format!("{transport}: no such transport"));
                continue;
            };

            // A message larger than the transport takes is refused without calling it.
            if let Some(max) = driver.max_bytes()
                && self.message.raw.len() > max
            {
                tally.refused_message += 1;
                tally.errors.push(format!(
                    "{transport}: the message has {} MB, more than the {} MB the transport takes",
                    self.message.raw.len().div_ceil(1 << 20),
                    max >> 20
                ));
                continue;
            }

            // The time left in the attempt has to fit the transport's worst case.
            let need = driver.worst_case(self.message.raw.len());
            let left = self
                .ctx
                .deadline()
                .saturating_duration_since(Instant::now());
            if need > left {
                tally.errors.push(format!(
                    "{transport}: the attempt has {}s left, less than the {}s the transport may \
                     take; it ended before sending",
                    left.as_secs(),
                    need.as_secs()
                ));
                return Err(self.fail(&tally).await);
            }

            let permit = match self.take(transport).await {
                Taken::Permit(permit) => permit,
                Taken::Free => None,
                Taken::Skip(refused) => {
                    let until = refused
                        .retry_at()
                        .unwrap_or_else(|| self.now() + chrono::Duration::seconds(30));
                    tally.waits.push(until);
                    tally.errors.push(format!("{transport}: {refused}"));
                    continue;
                }
                Taken::Wait(refused) => {
                    let until = refused
                        .job_retry_at()
                        .unwrap_or_else(|| self.now() + chrono::Duration::seconds(1));
                    tracing::info!(target: TARGET, mail = self.name, mail_id = %self.id,
                        transport = %transport, reason = %refused.reason(),
                        "the transport's budget has no slot now; the mail waits for it");
                    return Err(JobError::wait_until(until));
                }
                Taken::Fail(refused) => {
                    tally.errors.push(format!("{transport}: {refused}"));
                    return Err(self.fail(&tally).await);
                }
            };

            let gate = LedgerGate {
                ctx: self.ctx,
                control: self.control,
                id: self.id,
                run: self.run,
                transport,
                opened: AtomicBool::new(false),
                closed: Mutex::new(None),
            };
            let result = driver.deliver(self.message, &gate).await;
            let opened = gate.opened.load(Ordering::SeqCst);
            match result {
                Ok(delivered) => {
                    if let Some(permit) = permit {
                        permit.finish(Outcome::Ok).await;
                    }
                    return self.sent(transport, delivered).await;
                }
                Err(Refusal::Fenced) => {
                    if let Some(permit) = permit {
                        permit.cancel().await;
                    }
                    let closed = gate.closed.lock().unwrap_or_else(|e| e.into_inner()).take();
                    return self.closed(closed).await;
                }
                Err(refusal) => {
                    if let Some(permit) = permit {
                        permit.finish(refusal.outcome(MAX_PAUSE)).await;
                    }
                    self.log(transport, &refusal);
                    let text = format!("{transport}: {}", refusal.error());
                    match refusal {
                        Refusal::NotTaken { .. } => {
                            self.back(opened, None, &text).await;
                            tally.errors.push(text);
                        }
                        Refusal::Throttled {
                            retry_after, quota, ..
                        } => {
                            self.back(opened, None, &text).await;
                            tally
                                .waits
                                .push(self.pause_end(transport, retry_after, quota).await);
                            tally.errors.push(text);
                        }
                        Refusal::Deferred { .. } => {
                            self.back(opened, None, &text).await;
                            tally.errors.push(text);
                            return Err(self.fail(&tally).await);
                        }
                        Refusal::Uncertain { .. } => {
                            return self.uncertain(transport, opened, &text).await;
                        }
                        Refusal::RecipientsRefused { .. } => {
                            self.back(opened, None, &text).await;
                            return self.die("rejected", text).await;
                        }
                        Refusal::MessageRefused { too_large, .. } => {
                            self.back(opened, None, &text).await;
                            tally.refused_message += 1;
                            tally.all_too_large &= too_large;
                            tally.errors.push(text);
                        }
                        Refusal::Fenced => unreachable!("handled above"),
                    }
                }
            }
        }

        // No transport took the mail.
        if !order.is_empty() && tally.refused_message == order.len() {
            let reason = if tally.all_too_large {
                "too_large"
            } else {
                "rejected"
            };
            return self.die(reason, tally.errors.join("; ")).await;
        }
        if !order.is_empty()
            && tally.waits.len() == order.len()
            && let Some(until) = tally.waits.iter().min().copied()
        {
            let text = tally.errors.join("; ");
            let _ = ledger::note_error(self.control, self.id, None, &text, self.now()).await;
            tracing::info!(target: TARGET, mail = self.name, mail_id = %self.id,
                "every transport asked to wait or is paused; the mail waits");
            return Err(JobError::wait_until(until));
        }
        Err(self.fail(&tally).await)
    }

    /// The budget of `transport`, waiting in the process for a slot or the rate up to 30 s.
    async fn take(&self, transport: &str) -> Taken {
        if !self.mail.transports.budgeted.contains(transport) {
            return Taken::Free;
        }
        let state = self.ctx.state();
        let Some(budget) = state.budgets.try_get(&budget_name(transport)) else {
            return Taken::Free;
        };
        let started = Instant::now();
        loop {
            let refused = match budget.acquire().cost(1).await {
                Ok(permit) => return Taken::Permit(Some(permit)),
                Err(refused) => refused,
            };
            match refused.reason() {
                Reason::Rate | Reason::Concurrency => {
                    let wait = refused
                        .wait_from(self.now())
                        .unwrap_or(Duration::from_secs(1))
                        .max(Duration::from_millis(50));
                    let left = BUDGET_WAIT.saturating_sub(started.elapsed());
                    if state.clock.is_controlled() || wait > left {
                        return Taken::Wait(refused);
                    }
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        () = self.ctx.cancelled() => return Taken::Wait(refused),
                    }
                }
                Reason::Paused | Reason::Circuit | Reason::Spend => return Taken::Skip(refused),
                Reason::Unavailable => return Taken::Fail(refused),
                _ => return Taken::Skip(refused),
            }
        }
    }

    /// When a transport that asked to wait may take mail again.
    async fn pause_end(
        &self,
        transport: &str,
        retry_after: Option<Duration>,
        quota: bool,
    ) -> DateTime<Utc> {
        let now = self.now();
        if self.mail.transports.budgeted.contains(transport)
            && let Ok(show) = self
                .ctx
                .state()
                .budgets
                .show(&budget_name(transport), "")
                .await
            && let Some(until) = show.paused_until
        {
            return until;
        }
        let pause = if quota {
            MAX_PAUSE
        } else {
            retry_after.unwrap_or(DEFAULT_PAUSE).min(MAX_PAUSE)
        };
        now + chrono::Duration::from_std(pause).unwrap_or_default()
    }

    /// The accept: `sent`, written until it takes, and the job completes.
    async fn sent(&self, transport: &str, delivered: Delivered) -> Result<(), JobError> {
        let refused: Vec<&str> = delivered
            .refused
            .iter()
            .map(|(email, _)| email.as_str())
            .collect();
        let sent_to: Vec<&str> = self
            .message
            .recipients
            .iter()
            .map(String::as_str)
            .filter(|email| {
                !refused
                    .iter()
                    .any(|refused| refused.eq_ignore_ascii_case(email))
            })
            .collect();
        let sent_to = serde_json::json!(sent_to);
        let last_error = (!delivered.refused.is_empty()).then(|| {
            let list: Vec<String> = delivered
                .refused
                .iter()
                .map(|(email, reply)| format!("{email} ({reply})"))
                .collect();
            format!("{transport} refused: {}", list.join("; "))
        });
        if !delivered.refused.is_empty() {
            tracing::warn!(target: TARGET, mail = self.name, mail_id = %self.id,
                transport = %transport, refused = delivered.refused.len(),
                "the transport refused some recipients and took the others");
        }
        let provider_id = delivered.provider_id.as_deref();
        let mut pause = Duration::from_millis(200);
        loop {
            match ledger::to_sent(
                self.control,
                self.id,
                transport,
                provider_id,
                &sent_to,
                last_error.as_deref(),
                self.now(),
            )
            .await
            {
                Ok(true) => break,
                Ok(false) => {
                    tracing::warn!(target: TARGET, mail = self.name, mail_id = %self.id,
                        "the transport took the mail, and its row was already final");
                    break;
                }
                Err(error) => {
                    let left = self
                        .ctx
                        .deadline()
                        .saturating_duration_since(Instant::now());
                    if left <= pause + Duration::from_secs(2) {
                        tracing::error!(target: TARGET, mail = self.name, mail_id = %self.id,
                            transport = %transport,
                            provider_id = provider_id.map(|id| (self.clean)(id)).unwrap_or_default(),
                            error = %error,
                            "the transport took the mail and the ledger did not take `sent`; \
                             the job completes so it is not sent again");
                        return Ok(());
                    }
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(Duration::from_secs(5));
                }
            }
        }
        tracing::info!(target: TARGET, mail = self.name, mail_id = %self.id,
            transport = %transport, attempt = self.ctx.attempt(),
            provider_id = provider_id.map(|id| (self.clean)(id)).unwrap_or_default(),
            "mail sent");
        Ok(())
    }

    /// The gate closed: the job stops, or another run owns the mail.
    async fn closed(&self, closed: Option<Closed>) -> Result<(), JobError> {
        match closed {
            Some(Closed::Cancelled) | None => Err(JobError::msg(
                "the job was asked to stop before the message went out",
            )),
            Some(Closed::Database(error)) => Err(JobError::msg(format!(
                "the ledger did not take `sending`: {error}"
            ))),
            Some(Closed::Fenced) => {
                if let Ok(Some(row)) = ledger::read(self.control, self.id).await
                    && row.state == MailState::Sent
                {
                    return Ok(());
                }
                Err(JobError::msg("another run of the job owns the mail"))
            }
        }
    }

    /// After the point of no return, the row goes back to `queued` (with `uncertain_on`).
    async fn back(&self, opened: bool, uncertain_on: Option<&str>, text: &str) {
        let result = if opened {
            ledger::sending_back(
                self.control,
                self.id,
                self.run,
                uncertain_on,
                text,
                self.now(),
            )
            .await
        } else {
            ledger::note_error(self.control, self.id, None, text, self.now()).await
        };
        if let Err(error) = result {
            tracing::warn!(target: TARGET, mail_id = %self.id, error = %error,
                "the ledger did not take the outcome of the call");
        }
    }

    /// An ambiguous call: `on_uncertain` decides.
    async fn uncertain(&self, transport: &str, opened: bool, text: &str) -> Result<(), JobError> {
        match self.on_uncertain {
            OnUncertain::Resend => {
                self.back(opened, Some(transport), text).await;
                tracing::warn!(target: TARGET, mail = self.name, mail_id = %self.id,
                    transport = %transport,
                    "the transport may have taken the mail; the next attempt sends it again \
                     (on_uncertain = resend): the recipients may get two copies");
                Err(JobError::msg((self.clean)(text)))
            }
            OnUncertain::Skip => {
                if opened {
                    ledger::sending_uncertain(self.control, self.id, self.run, text, self.now())
                        .await
                        .map_err(retry_db)?;
                }
                Err(JobError::fatal(anyhow!(
                    "{} (on_uncertain = skip)",
                    (self.clean)(text)
                )))
            }
        }
    }

    /// Dead now, with the reason in the ledger for the hook.
    async fn die(&self, reason: &str, text: String) -> Result<(), JobError> {
        ledger::set_reason(self.control, self.id, reason, &text, self.now())
            .await
            .map_err(retry_db)?;
        Err(JobError::fatal(anyhow!((self.clean)(&text))))
    }

    /// The attempt fails and spends an attempt, with each transport's error.
    async fn fail(&self, tally: &Tally) -> JobError {
        let text = if tally.errors.is_empty() {
            "no transport took the mail".to_string()
        } else {
            tally.errors.join("; ")
        };
        let _ = ledger::note_error(self.control, self.id, None, &text, self.now()).await;
        JobError::msg((self.clean)(&text))
    }

    fn log(&self, transport: &str, refusal: &Refusal) {
        let error = (self.clean)(refusal.error());
        let alarm = matches!(refusal, Refusal::NotTaken { alarm: true, .. });
        if alarm {
            tracing::error!(target: TARGET, mail = self.name, mail_id = %self.id,
                transport = %transport, attempt = self.ctx.attempt(), class = refusal.class(),
                error = %error, "the transport refused the sender");
        } else {
            tracing::warn!(target: TARGET, mail = self.name, mail_id = %self.id,
                transport = %transport, attempt = self.ctx.attempt(), class = refusal.class(),
                recipients = self.routed.all().count(), error = %error, "the transport did not take the mail");
        }
    }
}

/// What the budget of a transport gave.
enum Taken {
    Permit(Option<Permit>),
    /// No budget.
    Free,
    /// Paused, circuit open, spend: the next transport.
    Skip(Refused),
    /// No slot or no rate after the wait: the job waits for the same transport.
    Wait(Refused),
    /// The database failed: the attempt fails.
    Fail(Refused),
}

/// Why the gate did not open.
enum Closed {
    Cancelled,
    Fenced,
    Database(String),
}

/// The point of no return: `queued` → `sending` with this run, unless the job is stopping.
struct LedgerGate<'a> {
    ctx: &'a JobContext,
    control: &'a DatabaseConnection,
    id: MailId,
    run: i32,
    transport: &'a str,
    opened: AtomicBool,
    closed: Mutex<Option<Closed>>,
}

impl Gate for LedgerGate<'_> {
    fn open(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let close = |why: Closed| {
                *self.closed.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
                false
            };
            if self.ctx.is_cancelled() {
                return close(Closed::Cancelled);
            }
            let now = self.ctx.state().clock.now();
            match ledger::to_sending(self.control, self.id, self.run, self.transport, now).await {
                Ok(true) => {
                    self.opened.store(true, Ordering::SeqCst);
                    true
                }
                Ok(false) => close(Closed::Fenced),
                Err(error) => close(Closed::Database(error.to_string())),
            }
        })
    }
}

/// A database error of the ledger: the attempt fails and is tried again.
fn retry_db(error: DbErr) -> JobError {
    JobError::msg(format!("the mail ledger: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ambiguous_transport_goes_first() {
        let send_by = vec!["relay".to_string(), "ses".to_string()];
        assert_eq!(order(&send_by, None), ["relay", "ses"]);
        assert_eq!(order(&send_by, Some("ses")), ["ses", "relay"]);
        assert_eq!(order(&send_by, Some("gone")), ["relay", "ses"]);
    }
}
