//! The death of a mail: the `on_dead` of [`MailJob<M>`] writes the ledger's final state and
//! runs the Mailable's `failed` (`docs/specs/r22-email.md`, section 9).

use anyhow::anyhow;

use super::ledger::{self, MailState};
use super::mailable::MailErrorKind;
use super::run::TARGET;
use super::scrub::scrub;
use super::{Address, FailReason, MailContext, MailFailure, MailJob, Mailable};
use crate::jobs::{DeadReason, Failure, JobContext, JobError};

tokio::task_local! {
    /// Set while a `failed` runs: a mail sent from it is marked, and its own `failed` does not
    /// run, so a notice to an address that is refused does not loop.
    static IN_FAILED: ();
}

/// Whether the code runs inside a Mailable's `failed`.
pub(crate) fn in_failed() -> bool {
    IN_FAILED.try_with(|_| ()).is_ok()
}

/// The reason of a death that the run did not write.
fn reason_of(dead: DeadReason) -> FailReason {
    match dead {
        DeadReason::Fatal => FailReason::Fatal,
        DeadReason::Expired => FailReason::Expired,
        DeadReason::LostTooOften => FailReason::Lost,
        _ => FailReason::Attempts,
    }
}

pub(crate) async fn on_dead<M: Mailable>(
    job: MailJob<M>,
    ctx: JobContext,
    failure: Failure,
) -> Result<(), JobError> {
    let state = ctx.state().clone();
    let id = job.id;
    let db = ctx.db();
    let row = ledger::read(db, id)
        .await
        .map_err(|error| JobError::msg(format!("the mail ledger: {error}")))?;
    let dead = reason_of(failure.reason());
    let (reason, maybe_delivered) = match &row {
        None => (dead, false),
        Some(row) => {
            let written = row.reason.as_deref().and_then(FailReason::parse);
            match row.state {
                MailState::Sent => {
                    tracing::info!(target: TARGET, mail = M::NAME, mail_id = %id,
                        "the mail's job died after the mail went out; failed does not run");
                    return Ok(());
                }
                MailState::Skipped | MailState::Cancelled => return Ok(()),
                // A repeat of the hook: the ledger is already settled.
                MailState::Failed => (written.unwrap_or(dead), false),
                MailState::Uncertain => (written.unwrap_or(dead), true),
                MailState::Queued | MailState::Sending => {
                    let maybe = row.state == MailState::Sending || row.uncertain_on.is_some();
                    let reason = written.unwrap_or(dead);
                    let final_state = if maybe {
                        MailState::Uncertain
                    } else {
                        MailState::Failed
                    };
                    ledger::settle(db, id, final_state, reason.as_str(), state.clock.now())
                        .await
                        .map_err(|error| JobError::msg(format!("the mail ledger: {error}")))?;
                    (reason, maybe)
                }
            }
        }
    };
    tracing::warn!(target: TARGET, mail = M::NAME, mail_id = %id, reason = %reason,
        maybe_delivered, "mail failed");
    if job.from_failed {
        tracing::error!(target: TARGET, mail = M::NAME, mail_id = %id, reason = %reason,
            "a mail sent from a `failed` died; its own `failed` does not run");
        return Ok(());
    }
    if !M::HAS_FAILED {
        return Ok(());
    }
    // The envelope and `failed` run in the mail's locale, as they do in the worker.
    let locale = super::render::template_tag(
        M::NAME,
        job.data.locale(),
        job.locale.as_deref(),
        state.default_locale().tag(),
    );
    let speaks = state.i18n.locale_for(locale.as_deref());
    let envelope = speaks.sync_scope(|| job.data.envelope());
    let addresses: Vec<Address> = envelope.recipients().cloned().collect();
    let mail_failure = MailFailure {
        reason,
        maybe_delivered,
        error: failure.error().map(|error| scrub(error, &addresses)),
        attempt: failure.attempt(),
    };
    let mctx = MailContext {
        state,
        db: ctx.db().clone(),
        mail_id: id,
        attempt: failure.attempt(),
        locale,
        attachments: Vec::new(),
        preview: false,
    };
    let failed = IN_FAILED.scope((), job.data.failed(&mctx, mail_failure));
    match speaks.scope(failed).await {
        Ok(()) => Ok(()),
        Err(error) => match error.kind {
            MailErrorKind::Skip(_) => Ok(()),
            MailErrorKind::Fatal(why) => Err(JobError::fatal(anyhow!(scrub(&why, &addresses)))),
            MailErrorKind::Error(error) => {
                Err(JobError::msg(scrub(&format!("{error:#}"), &addresses)))
            }
        },
    }
}
