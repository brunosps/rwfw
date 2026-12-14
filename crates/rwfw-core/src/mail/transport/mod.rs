//! The transports: the [`Transport`] trait an app implements, and the framework's drivers
//! (`smtp`, `ses`, `log`, `memory`), each saying what a failure means for the failover
//! (`docs/specs/r22-email.md`, section 6).

pub(crate) mod log;
pub(crate) mod memory;
#[cfg(feature = "ses")]
pub(crate) mod ses;
pub(crate) mod smtp;
#[cfg(test)]
pub(crate) mod testkit;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::render::Rendered;
use super::{MailConfig, MailId, TransportConfig};
use crate::budget::Outcome;

/// A message ready to go: its bytes and its SMTP envelope.
#[derive(Clone)]
pub struct OutgoingMessage {
    pub(crate) raw: Arc<Vec<u8>>,
    pub(crate) sender: String,
    pub(crate) recipients: Vec<String>,
    pub(crate) message_id: String,
    pub(crate) mail_id: MailId,
    pub(crate) mailable: &'static str,
    /// What the `memory` transport keeps for the tests.
    pub(crate) rendered: Arc<Rendered>,
}

impl OutgoingMessage {
    /// The message, MIME-encoded: headers and parts, ASCII only.
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// The envelope's sender (`MAIL FROM`).
    pub fn sender(&self) -> &str {
        &self.sender
    }

    /// The envelope's recipients (`RCPT TO`): To, Cc and Bcc.
    pub fn recipients(&self) -> &[String] {
        &self.recipients
    }

    /// `<id@domain>`, the same in every attempt.
    pub fn message_id(&self) -> &str {
        &self.message_id
    }

    pub fn mail_id(&self) -> MailId {
        self.mail_id
    }

    /// The Mailable's name.
    pub fn mailable(&self) -> &str {
        self.mailable
    }
}

impl fmt::Debug for OutgoingMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutgoingMessage")
            .field("mail_id", &self.mail_id)
            .field("mailable", &self.mailable)
            .field("recipients", &self.recipients.len())
            .field("bytes", &self.raw.len())
            .finish_non_exhaustive()
    }
}

/// A transport's accept.
#[derive(Debug, Clone, Default)]
pub struct Accepted {
    pub(crate) provider_id: Option<String>,
    pub(crate) refused: Vec<String>,
}

impl Accepted {
    pub fn new() -> Self {
        Self::default()
    }

    /// The provider's id of the message, kept in the ledger.
    pub fn provider_id(mut self, id: impl Into<String>) -> Self {
        self.provider_id = Some(id.into());
        self
    }

    /// A recipient the provider refused while it took the others.
    pub fn refused(mut self, email: impl Into<String>) -> Self {
        self.refused.push(email.into());
        self
    }
}

/// Why an app's transport did not take a message: the class decides the failover.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum TransportError {
    /// Not taken, by a fault of the transport (down, credentials): the next transport, and one
    /// failure for its circuit.
    Down(String),
    /// Not taken, about this message: the next transport, no failure for the circuit.
    NotTaken(String),
    /// The provider asked to wait: its budget pauses, and the next transport goes.
    Throttled {
        retry_after: Option<Duration>,
        reason: String,
    },
    /// Refused for now, for something of this message: the attempt fails and is tried again.
    Deferred(String),
    /// It may have taken the message: `on_uncertain` decides.
    Uncertain(String),
    /// Every recipient refused: the mail dies with `rejected`.
    RefusedRecipients(Vec<String>),
    /// This transport does not take this message: the next one; refused by all, it dies.
    RefusedMessage { reason: String, too_large: bool },
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Down(reason) | TransportError::NotTaken(reason) => {
                write!(f, "not taken: {reason}")
            }
            TransportError::Throttled { reason, .. } => write!(f, "asked to wait: {reason}"),
            TransportError::Deferred(reason) => write!(f, "deferred: {reason}"),
            TransportError::Uncertain(reason) => write!(f, "may have been taken: {reason}"),
            TransportError::RefusedRecipients(list) => {
                write!(f, "every recipient refused ({})", list.len())
            }
            TransportError::RefusedMessage { reason, .. } => {
                write!(f, "message refused: {reason}")
            }
        }
    }
}

impl std::error::Error for TransportError {}

/// A transport of the app, given with `RwfwApp::mail_transport(name, ..)` and named in
/// `mail.transports` with `driver: app`. The worker writes the ledger's `sending` before it
/// calls `send`: it cannot know where the point of no return of the transport is.
#[async_trait]
pub trait Transport: Send + Sync + 'static {
    async fn send(&self, message: &OutgoingMessage) -> Result<Accepted, TransportError>;
}

/// What one call to a transport gave, when it did not accept.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Refusal {
    /// Certainly not taken. `sick`: the transport is at fault (the circuit counts it);
    /// `alarm`: the sender was refused, an `error` in the log.
    NotTaken {
        error: String,
        sick: bool,
        alarm: bool,
    },
    /// The provider limited the rate (`quota`: its quota): its budget pauses.
    Throttled {
        error: String,
        retry_after: Option<Duration>,
        quota: bool,
    },
    /// Refused for now, for this message.
    Deferred { error: String },
    /// It may have been taken.
    Uncertain { error: String },
    /// Every recipient refused.
    RecipientsRefused { error: String },
    /// This transport refuses this message.
    MessageRefused { error: String, too_large: bool },
    /// Another execution owns the mail now: this one stops without sending.
    Fenced,
}

impl Refusal {
    pub(crate) fn not_taken(error: impl Into<String>, sick: bool) -> Self {
        Refusal::NotTaken {
            error: error.into(),
            sick,
            alarm: false,
        }
    }

    /// The text kept in the ledger.
    pub(crate) fn error(&self) -> &str {
        match self {
            Refusal::NotTaken { error, .. }
            | Refusal::Throttled { error, .. }
            | Refusal::Deferred { error }
            | Refusal::Uncertain { error }
            | Refusal::RecipientsRefused { error }
            | Refusal::MessageRefused { error, .. } => error,
            Refusal::Fenced => "another execution took the mail",
        }
    }

    /// `not taken`, `asked to wait`, ..: the class in the log.
    pub(crate) fn class(&self) -> &'static str {
        match self {
            Refusal::NotTaken { .. } => "not taken",
            Refusal::Throttled { .. } => "asked to wait",
            Refusal::Deferred { .. } => "deferred",
            Refusal::Uncertain { .. } => "may have been taken",
            Refusal::RecipientsRefused { .. } => "recipients refused",
            Refusal::MessageRefused { .. } => "message refused",
            Refusal::Fenced => "fenced",
        }
    }

    /// What the transport's budget learns: the circuit counts the sick transport, never the
    /// server's answer about this message.
    pub(crate) fn outcome(&self, max_pause: Duration) -> Outcome {
        match self {
            Refusal::NotTaken { sick: true, .. } | Refusal::Uncertain { .. } => Outcome::Failed,
            Refusal::Throttled { quota: true, .. } => Outcome::RetryAfter(max_pause),
            Refusal::Throttled {
                retry_after: Some(wait),
                ..
            } => Outcome::RetryAfter(*wait),
            Refusal::Throttled { .. } => Outcome::Throttled,
            _ => Outcome::Ok,
        }
    }
}

impl From<TransportError> for Refusal {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Down(reason) => Refusal::not_taken(reason, true),
            TransportError::NotTaken(reason) => Refusal::not_taken(reason, false),
            TransportError::Throttled {
                retry_after,
                reason,
            } => Refusal::Throttled {
                error: reason,
                retry_after,
                quota: false,
            },
            TransportError::Deferred(reason) => Refusal::Deferred { error: reason },
            TransportError::Uncertain(reason) => Refusal::Uncertain { error: reason },
            TransportError::RefusedRecipients(list) => Refusal::RecipientsRefused {
                error: format!("every recipient refused: {}", list.join(", ")),
            },
            TransportError::RefusedMessage { reason, too_large } => Refusal::MessageRefused {
                error: reason,
                too_large,
            },
        }
    }
}

/// What a transport's accept gave the worker.
#[derive(Debug, Clone, Default)]
pub(crate) struct Delivered {
    pub(crate) provider_id: Option<String>,
    /// The recipients refused while the others were taken, with the server's reply.
    pub(crate) refused: Vec<(String, String)>,
}

/// A boxed future that is `Send`.
pub(crate) type BoxFuture<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The point of no return: the worker writes `sending` when a transport is about to let the
/// message go. `false`: another execution owns the mail, or the job is asked to stop, and the
/// transport stops without sending.
pub(crate) trait Gate: Send + Sync {
    fn open(&self) -> BoxFuture<'_, bool>;
}

/// A gate that always opens: `rwfw mail send-test`, which has no ledger.
pub(crate) struct Open;

impl Gate for Open {
    fn open(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
}

/// One transport, built from its config at the boot.
#[derive(Clone)]
pub(crate) enum Driver {
    Smtp(Arc<smtp::Smtp>),
    #[cfg(feature = "ses")]
    Ses(Arc<ses::Ses>),
    Log(Arc<log::Log>),
    Memory(Arc<memory::Memory>),
    App(Arc<dyn Transport>),
}

impl Driver {
    /// Send `message`, opening `gate` at the point of no return.
    pub(crate) async fn deliver(
        &self,
        message: &OutgoingMessage,
        gate: &dyn Gate,
    ) -> Result<Delivered, Refusal> {
        match self {
            Driver::Smtp(smtp) => smtp.deliver(message, gate).await,
            #[cfg(feature = "ses")]
            Driver::Ses(ses) => ses.deliver(message, gate).await,
            Driver::Log(log) => {
                if !gate.open().await {
                    return Err(Refusal::Fenced);
                }
                Ok(log.deliver(message))
            }
            Driver::Memory(memory) => {
                if !gate.open().await {
                    return Err(Refusal::Fenced);
                }
                memory.deliver(message)
            }
            Driver::App(transport) => {
                if !gate.open().await {
                    return Err(Refusal::Fenced);
                }
                match transport.send(message).await {
                    Ok(accepted) => Ok(Delivered {
                        provider_id: accepted.provider_id,
                        refused: accepted
                            .refused
                            .into_iter()
                            .map(|email| (email, "refused by the transport".to_string()))
                            .collect(),
                    }),
                    Err(error) => Err(error.into()),
                }
            }
        }
    }

    /// The longest one call may take, to start it only when the attempt has the time.
    pub(crate) fn worst_case(&self, bytes: usize) -> Duration {
        let per_mb = Duration::from_secs((bytes as u64).div_ceil(1 << 20));
        match self {
            Driver::Smtp(smtp) => smtp.worst_case() + per_mb,
            #[cfg(feature = "ses")]
            Driver::Ses(ses) => ses.worst_case() + per_mb,
            _ => Duration::from_secs(5),
        }
    }

    /// The largest message this transport takes without calling it: SES's 40 MB.
    pub(crate) fn max_bytes(&self) -> Option<usize> {
        match self {
            #[cfg(feature = "ses")]
            Driver::Ses(_) => Some(ses::MAX_BYTES),
            _ => None,
        }
    }

    #[cfg(feature = "testing")]
    pub(crate) fn memory(&self) -> Option<&Arc<memory::Memory>> {
        match self {
            Driver::Memory(memory) => Some(memory),
            _ => None,
        }
    }
}

/// The transports of the app, by name, with whether each has a budget.
#[derive(Clone, Default)]
pub(crate) struct Transports {
    pub(crate) drivers: std::collections::BTreeMap<String, Driver>,
    /// The names that have the budget `rwfw.mail.<name>`.
    pub(crate) budgeted: std::collections::BTreeSet<String>,
}

impl Transports {
    /// Build the transports of `config`; `app` has those of `RwfwApp::mail_transport`.
    pub(crate) fn build(
        config: &MailConfig,
        app: &std::collections::HashMap<String, Arc<dyn Transport>>,
        declared_development: bool,
    ) -> anyhow::Result<Self> {
        let mut transports = Transports::default();
        for (name, transport) in &config.transports {
            let driver = match transport {
                TransportConfig::Smtp(smtp) => {
                    Driver::Smtp(Arc::new(smtp::Smtp::new(name, smtp.clone(), config)?))
                }
                #[cfg(feature = "ses")]
                TransportConfig::Ses(ses) => {
                    Driver::Ses(Arc::new(ses::Ses::new(name, ses.clone())?))
                }
                #[cfg(not(feature = "ses"))]
                TransportConfig::Ses(_) => {
                    anyhow::bail!("the `ses` driver needs the feature `ses` of rwfw-core")
                }
                TransportConfig::Log => {
                    Driver::Log(Arc::new(log::Log::new(name, declared_development)))
                }
                TransportConfig::Memory => Driver::Memory(Arc::new(memory::Memory::new(name))),
                TransportConfig::App => match app.get(name) {
                    Some(transport) => Driver::App(transport.clone()),
                    None => anyhow::bail!(
                        "mail transport `{name}` has driver: app, but the app gives none with \
                         that name: RwfwApp::mail_transport(\"{name}\", ..)"
                    ),
                },
            };
            if !config.implicit && !matches!(transport, TransportConfig::Log) {
                transports.budgeted.insert(name.clone());
            }
            transports.drivers.insert(name.clone(), driver);
        }
        Ok(transports)
    }

    pub(crate) fn get(&self, name: &str) -> Option<&Driver> {
        self.drivers.get(name)
    }
}

/// The budget of a transport.
pub(crate) fn budget_name(transport: &str) -> String {
    format!("rwfw.mail.{transport}")
}
