//! `state.mail`: the enqueue of a mail, with its ledger row in the same transaction
//! (`docs/specs/r22-email.md`, section 3).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{DatabaseConnection, DbErr};

use super::ledger::{self, NewRecord};
use super::transport::Transports;
use super::{MailConfig, MailId, MailJob, Mailable, render};
use crate::i18n::I18n;
use crate::jobs::{Enqueue, JobConnection, Jobs, QueueError};
use crate::scope::Scope;

/// The app's mail: `state.mail`. Clones share it. The guide is `docs/MAIL.md`.
#[derive(Clone, Default)]
pub struct Mail {
    /// `None` in an app without mail transports.
    pub(crate) inner: Option<Arc<Inner>>,
    /// The Mailables the binary links whose `when` is false in this app: `send_in` refuses
    /// them before anything else, with or without transports.
    pub(crate) off: Arc<std::collections::BTreeSet<&'static str>>,
}

pub(crate) struct Inner {
    pub(crate) config: MailConfig,
    pub(crate) transports: Transports,
    pub(crate) jobs: Jobs,
    /// The app's pool: the check that `rwfw_mails` exists runs on it, out of the sender's
    /// transaction.
    pub(crate) db: DatabaseConnection,
    pub(crate) app_title: String,
    /// `app.url` (or the default of the declared development and of the tests), without the
    /// trailing slash.
    pub(crate) app_url: Option<String>,
    /// `rwfw_mails` was seen.
    pub(crate) table_seen: AtomicBool,
    /// The app's locales, for the language of the envelope.
    pub(crate) i18n: Arc<I18n>,
}

impl std::fmt::Debug for Mail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mail")
            .field("enabled", &self.inner.is_some())
            .finish_non_exhaustive()
    }
}

/// A mail with when and how to send it, as [`Enqueue`] is for a job.
#[derive(Debug, Clone)]
#[must_use]
pub struct Delivery<M> {
    mail: M,
    delay: Option<Duration>,
    run_at: Option<DateTime<Utc>>,
    scope: Option<Scope>,
    expire_after: Option<Duration>,
}

impl<M: Mailable> Delivery<M> {
    pub fn new(mail: M) -> Self {
        Self {
            mail,
            delay: None,
            run_at: None,
            scope: None,
            expire_after: None,
        }
    }

    /// This mail dies, without being sent, when it is still waiting `expire_after` past its
    /// time, instead of the Mailable's `expire`: a link that dies before the mail is old.
    pub fn expire_after(mut self, expire_after: Duration) -> Self {
        self.expire_after = Some(expire_after);
        self
    }

    /// Send no sooner than `delay` from now.
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self.run_at = None;
        self
    }

    /// Send no sooner than `at`, a time on the app's clock.
    pub fn run_at(mut self, at: DateTime<Utc>) -> Self {
        self.run_at = Some(at);
        self.delay = None;
        self
    }

    /// The scope the mail's `context` runs with, instead of the connection's.
    pub fn scope(mut self, scope: Scope) -> Self {
        self.scope = Some(scope);
        self
    }
}

impl<M: Mailable> From<M> for Delivery<M> {
    fn from(mail: M) -> Self {
        Delivery::new(mail)
    }
}

/// Why a mail did not go in the queue. Nothing was written: on Postgres, the sender's
/// transaction is still good.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MailSendError {
    #[error(
        "mail is not set up: the app has no mail transports (set mail.transports, docs/MAIL.md)"
    )]
    NotConfigured,
    #[error("mail `{name}`: {reason}")]
    Invalid { name: &'static str, reason: String },
    #[error("mail `{0}` has no sender: set mail.from, or .from(..) in its envelope")]
    NoSender(&'static str),
    #[error("the table rwfw_mails is missing: run migrate")]
    NotMigrated,
    #[error(transparent)]
    Queue(#[from] QueueError),
    #[error("the mail ledger: {0}")]
    Database(#[from] DbErr),
    #[error("mail `{name}` is off in this app: its `when` is false for the app's config")]
    Off { name: &'static str },
}

impl Mail {
    pub(crate) fn new(inner: Inner) -> Self {
        Self {
            inner: Some(Arc::new(inner)),
            off: Arc::default(),
        }
    }

    /// The names of the Mailables that are off in this app.
    pub(crate) fn with_off(mut self, off: std::collections::BTreeSet<&'static str>) -> Self {
        self.off = Arc::new(off);
        self
    }

    /// Whether the app has mail transports.
    pub fn is_enabled(&self) -> bool {
        self.inner.is_some()
    }

    fn inner(&self) -> Result<&Arc<Inner>, MailSendError> {
        self.inner.as_ref().ok_or(MailSendError::NotConfigured)
    }

    /// Enqueue the mail in `conn`'s transaction, with its scope, and write its ledger row in the
    /// same transaction: a rollback takes both. Inside a request that writes, pass its
    /// `ScopedDb`.
    ///
    /// ```ignore
    /// state.mail.send_in(&db, Receipt { to: order.email.clone(), order_id: order.id }).await?;
    /// state.mail.send_in(&db, Delivery::new(Reminder { .. }).delay(Duration::from_secs(3600))).await?;
    /// ```
    pub async fn send_in<C: JobConnection, M: Mailable>(
        &self,
        conn: &C,
        mail: impl Into<Delivery<M>>,
    ) -> Result<MailId, MailSendError> {
        if self.off.contains(M::NAME) {
            return Err(MailSendError::Off { name: M::NAME });
        }
        let inner = self.inner()?;
        let delivery = mail.into();
        let options = M::options();
        // The envelope runs in the mail's locale, here as in the worker: the ledger keeps its
        // subject from now on.
        let current = crate::i18n::current().map(|locale| locale.tag().to_string());
        let locale = render::template_tag(
            M::NAME,
            delivery.mail.locale(),
            current.as_deref(),
            inner.i18n.default.tag(),
        );
        let envelope = inner
            .i18n
            .locale_for(locale.as_deref())
            .sync_scope(|| delivery.mail.envelope());
        envelope.check().map_err(|reason| MailSendError::Invalid {
            name: M::NAME,
            reason,
        })?;
        let from = envelope
            .from_address()
            .or(inner.config.from.as_ref())
            .cloned()
            .ok_or(MailSendError::NoSender(M::NAME))?;
        let id = MailId::new();
        let message_id = render::message_id(id, &from);
        let recipients = envelope.recipients_json();
        let subject = super::run::ledger_subject(&options, envelope.subject_line());
        let ledger_name = delivery.mail.__ledger_name().into_owned();
        let job = MailJob {
            id,
            message_id: message_id.clone(),
            data: delivery.mail,
            from_failed: super::hook::in_failed(),
            locale: current,
        };
        let mut enqueue = Enqueue::new(job);
        if let Some(delay) = delivery.delay {
            enqueue = enqueue.delay(delay);
        }
        if let Some(at) = delivery.run_at {
            enqueue = enqueue.run_at(at);
        }
        if let Some(scope) = delivery.scope {
            enqueue = enqueue.scope(scope);
        }
        if let Some(expire_after) = delivery.expire_after {
            enqueue = enqueue.expire_after(expire_after);
        }
        // Everything is checked before the first statement: on Postgres an error of SQL aborts
        // the sender's whole transaction.
        let prepared = inner.jobs.prepare(conn.__scope(), enqueue)?;
        self.check_table(inner).await?;
        let enqueued = inner
            .jobs
            .enqueue_prepared(conn.__connection(), &prepared)
            .await?;
        ledger::insert(
            conn.__connection(),
            &NewRecord {
                id,
                mailable: &ledger_name,
                tenant: prepared.tenant(),
                job_id: enqueued.id().map(|job| job.0),
                message_id: &message_id,
                sender: from.email(),
                recipients,
                subject: &subject,
            },
            inner.jobs.clock().now(),
        )
        .await?;
        Ok(id)
    }

    /// Enqueue the mail now, on the app's pool, as a statement of its own, with the empty scope
    /// unless the delivery has `.scope(..)`. Inside a request that writes, use
    /// [`send_in`](Self::send_in): this one may send the mail before the request commits.
    pub async fn send<M: Mailable>(
        &self,
        mail: impl Into<Delivery<M>>,
    ) -> Result<MailId, MailSendError> {
        let db = self.inner()?.db.clone();
        self.send_in(&db, mail).await
    }

    /// `rwfw_mails` exists: checked on the pool, out of the sender's transaction, until seen.
    async fn check_table(&self, inner: &Inner) -> Result<(), MailSendError> {
        if inner.table_seen.load(Ordering::Relaxed) {
            return Ok(());
        }
        if ledger::table_exists(&inner.db).await? {
            inner.table_seen.store(true, Ordering::Relaxed);
            Ok(())
        } else {
            Err(MailSendError::NotMigrated)
        }
    }
}
