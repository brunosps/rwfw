//! [`MailJob<M>`]: the job `mail:<name>` of each Mailable, which the worker runs to send it,
//! and [`MailableRegistration`], what the boot, `/__rwfw/mail` and the tests know of each
//! Mailable.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{MailId, MailOptions, Mailable};
use crate::jobs::{Failure, Job, JobContext, JobError, JobOptions};

/// The job that sends one mail of `M`: `#[mailable]` registers it as `mail:<name>`. Its args
/// are the mail's id, its `Message-ID` and the Mailable's data.
#[derive(Serialize, Deserialize)]
#[serde(bound(serialize = "M: Serialize", deserialize = "M: DeserializeOwned"))]
pub struct MailJob<M> {
    pub(crate) id: MailId,
    pub(crate) message_id: String,
    pub(crate) data: M,
    /// Sent from inside a `failed`: its own `failed` does not run when it dies, so a notice
    /// to an address that is refused does not loop.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) from_failed: bool,
    /// The locale of who enqueued it (the request's), for a Mailable without its own. A job of
    /// before has none, and takes `app.locale`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) locale: Option<String>,
}

impl<M: Mailable> Job for MailJob<M> {
    const NAME: &'static str = M::JOB_NAME;
    /// Always: the hook writes the ledger even without a `failed`.
    const HAS_ON_DEAD: bool = true;
    const WHEN: Option<fn(&crate::config::AppConfig) -> bool> = M::WHEN;

    fn options() -> JobOptions {
        job_options(&M::options())
    }

    async fn run(self, ctx: JobContext) -> Result<(), JobError> {
        super::run::run(self, ctx).await
    }

    async fn on_dead(self, ctx: JobContext, failure: Failure) -> Result<(), JobError> {
        super::hook::on_dead(self, ctx, failure).await
    }
}

/// The job's options from the Mailable's.
pub(crate) fn job_options(options: &MailOptions) -> JobOptions {
    let mut job = JobOptions::default()
        .queue(options.queue)
        .attempts(options.attempts)
        .timeout(options.timeout)
        .expire_after(options.expire);
    if options.sensitive {
        job = job.sensitive();
    }
    if let Some(reason) = options.unscoped {
        job = job.unscoped(reason);
    }
    job
}

/// One Mailable in the binary. `#[mailable]` makes it; it is not for other use.
#[doc(hidden)]
pub struct MailableRegistration {
    pub(crate) name: &'static str,
    pub(crate) type_name: &'static str,
    pub(crate) module_path: &'static str,
    pub(crate) options: fn() -> MailOptions,
    pub(crate) has_failed: bool,
    pub(crate) when: Option<fn(&crate::config::AppConfig) -> bool>,
    pub(crate) preview: super::preview::PreviewFn,
    pub(crate) send_preview: super::preview::SendFn,
}

impl MailableRegistration {
    pub const fn new<M: Mailable>(type_name: &'static str, module_path: &'static str) -> Self {
        Self {
            name: M::NAME,
            type_name,
            module_path,
            options: M::options,
            has_failed: M::HAS_FAILED,
            when: M::WHEN,
            preview: super::preview::preview_erased::<M>,
            send_preview: super::preview::send_erased::<M>,
        }
    }

    /// Whether the mail is on in the app of `config`.
    pub(crate) fn is_on(&self, config: &crate::config::AppConfig) -> bool {
        self.when.is_none_or(|when| when(config))
    }

    /// `mod_billing::mail::Receipt`.
    pub(crate) fn qualified(&self) -> String {
        let ty = self.type_name.trim();
        if ty.contains("::") {
            ty.to_string()
        } else {
            format!("{}::{ty}", self.module_path)
        }
    }
}

inventory::collect!(MailableRegistration);

/// Every Mailable the binary links, on or off, by name.
pub(crate) fn linked() -> Vec<&'static MailableRegistration> {
    let mut all: Vec<&'static MailableRegistration> = inventory::iter::<MailableRegistration>
        .into_iter()
        .collect();
    all.sort_by_key(|registration| registration.name);
    all
}

/// The Mailables that are on in the app of `config` (their `when`), by name.
pub(crate) fn registered(config: &crate::config::AppConfig) -> Vec<&'static MailableRegistration> {
    linked()
        .into_iter()
        .filter(|registration| registration.is_on(config))
        .collect()
}

/// The names of the Mailables that are off in the app of `config`.
pub(crate) fn off_names(
    config: &crate::config::AppConfig,
) -> std::collections::BTreeSet<&'static str> {
    linked()
        .into_iter()
        .filter(|registration| !registration.is_on(config))
        .map(|registration| registration.name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_enqueued_before_the_locale_is_still_read() {
        let id = MailId::new();
        let job: MailJob<String> = serde_json::from_value(serde_json::json!({
            "id": id,
            "message_id": "<a@example.com>",
            "data": "x",
        }))
        .unwrap();
        assert_eq!(job.locale, None);
        assert!(!job.from_failed);
    }
}
