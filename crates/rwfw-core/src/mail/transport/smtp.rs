//! `driver: smtp`: rwfw drives the conversation over lettre's low-level connection, with a
//! deadline on each call, so it knows the phase of every failure (`docs/specs/r22-email.md`,
//! sections 5 and 6). One connection per send, ended with `QUIT`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Rcpt, Rset};
use lettre::transport::smtp::extension::ClientId;

use super::{Delivered, Gate, OutgoingMessage, Refusal};
use crate::mail::MailConfig;
use crate::mail::classify::{Phase, rcpt_precedence, smtp_reply};
use crate::mail::config::{SmtpConfig, Tls};

/// The size of each piece of the body handed to lettre.
const CHUNK: usize = 64 * 1024;
/// How long the `QUIT` and the `RSET` of a send that is over may take.
const GOODBYE: Duration = Duration::from_secs(5);

pub(crate) struct Smtp {
    name: String,
    config: SmtpConfig,
    /// From `password_env`, read once at the boot.
    password: Option<String>,
}

impl Smtp {
    pub(crate) fn new(name: &str, config: SmtpConfig, _mail: &MailConfig) -> anyhow::Result<Self> {
        let password = config
            .password_env
            .as_deref()
            .and_then(|variable| std::env::var(variable).ok());
        Ok(Self {
            name: name.to_string(),
            config,
            password,
        })
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.config.timeout_secs)
    }

    /// The longest one send may take, before the 1 s per MB of the body: the connection,
    /// TLS, greeting and EHLO (2×), STARTTLS (1×), AUTH (1×), `MAIL`, `RCPT` and `DATA`
    /// together (2×), the body (1×) and the reply to the end of data.
    pub(crate) fn worst_case(&self) -> Duration {
        self.timeout() * 7 + Duration::from_secs(self.config.final_timeout_secs)
    }

    /// The name in the EHLO: `hello_name`, or the domain of the sender, in ASCII.
    fn hello(&self, message: &OutgoingMessage) -> ClientId {
        let name = self
            .config
            .hello_name
            .clone()
            .or_else(|| {
                message
                    .sender
                    .rsplit_once('@')
                    .map(|(_, domain)| domain.to_string())
            })
            .unwrap_or_else(|| "localhost".to_string());
        ClientId::Domain(name)
    }

    fn tls_parameters(&self) -> Result<TlsParameters, Refusal> {
        TlsParameters::new(self.config.host.trim().to_string()).map_err(|error| {
            Refusal::not_taken(format!("TLS for {}: {error}", self.config.host), true)
        })
    }

    pub(crate) async fn deliver(
        &self,
        message: &OutgoingMessage,
        gate: &dyn Gate,
    ) -> Result<Delivered, Refusal> {
        let timeout = self.timeout();
        let host = self.config.host.trim().to_string();
        let port = self.config.port();
        let hello = self.hello(message);

        // The connection, implicit TLS, the greeting and EHLO: one call of lettre.
        let implicit = match self.config.tls {
            Tls::Tls => Some(self.tls_parameters()?),
            _ => None,
        };
        let connect = AsyncSmtpConnection::connect_tokio1(
            (host.as_str(), port),
            Some(timeout),
            &hello,
            implicit,
            None,
        );
        let mut conn = match tokio::time::timeout(timeout * 2, connect).await {
            Err(_) => {
                return Err(Refusal::not_taken(
                    format!(
                        "connect to {host}:{port}: no greeting in {}s",
                        (timeout * 2).as_secs()
                    ),
                    true,
                ));
            }
            Ok(Err(error)) => {
                return Err(session_error(&format!("connect to {host}:{port}"), &error));
            }
            Ok(Ok(conn)) => conn,
        };

        if self.config.tls == Tls::Starttls {
            if !conn.can_starttls() {
                goodbye(&mut conn).await;
                return Err(Refusal::not_taken(
                    format!(
                        "{host}:{port} does not offer STARTTLS, which tls: starttls requires \
                         (rwfw never falls back to plain text)"
                    ),
                    true,
                ));
            }
            let parameters = self.tls_parameters()?;
            match tokio::time::timeout(timeout, conn.starttls(parameters, &hello)).await {
                Err(_) => return Err(Refusal::not_taken("STARTTLS: no answer in time", true)),
                Ok(Err(error)) => return Err(session_error("STARTTLS", &error)),
                Ok(Ok(())) => {}
            }
        }

        if let Some(username) = &self.config.username {
            let Some(password) = self.password.clone() else {
                goodbye(&mut conn).await;
                return Err(Refusal::not_taken(
                    format!(
                        "the password of mail transport `{}` is not set ({})",
                        self.name,
                        self.config
                            .password_env
                            .as_deref()
                            .unwrap_or("password_env")
                    ),
                    true,
                ));
            };
            let credentials = Credentials::new(username.clone(), password);
            let auth = conn.auth(&[Mechanism::Plain, Mechanism::Login], &credentials);
            match tokio::time::timeout(timeout, auth).await {
                Err(_) => return Err(Refusal::not_taken("AUTH: no answer in time", true)),
                Ok(Err(error)) => {
                    goodbye(&mut conn).await;
                    return Err(session_error("AUTH", &error));
                }
                Ok(Ok(_)) => {}
            }
        }

        // `MAIL`, the `RCPT`s and `DATA` share one deadline, whatever the number of recipients.
        let envelope_deadline = tokio::time::Instant::now() + timeout * 2;
        let late = || Refusal::not_taken("the envelope's commands took too long", true);
        let Ok(from) = message.sender.parse::<lettre::Address>() else {
            goodbye(&mut conn).await;
            return Err(Refusal::not_taken(
                format!("the sender `{}` is not an address", message.sender),
                false,
            ));
        };
        match tokio::time::timeout_at(
            envelope_deadline,
            conn.command(Mail::new(Some(from), vec![])),
        )
        .await
        {
            Err(_) => return Err(late()),
            Ok(Err(error)) => {
                let refusal = reply_error(Phase::Mail, &error);
                goodbye(&mut conn).await;
                return Err(refusal);
            }
            Ok(Ok(_)) => {}
        }

        let mut accepted = 0usize;
        let mut refused: Vec<(String, String)> = Vec::new();
        let mut worst: Option<Refusal> = None;
        for recipient in &message.recipients {
            let Ok(to) = recipient.parse::<lettre::Address>() else {
                refused.push((recipient.clone(), "not an address".to_string()));
                continue;
            };
            match tokio::time::timeout_at(envelope_deadline, conn.command(Rcpt::new(to, vec![])))
                .await
            {
                Err(_) => return Err(late()),
                Ok(Ok(_)) => accepted += 1,
                Ok(Err(error)) => match reply_error(Phase::Rcpt, &error) {
                    Refusal::RecipientsRefused { error } => {
                        refused.push((recipient.clone(), error));
                    }
                    other => {
                        if worst
                            .as_ref()
                            .is_none_or(|worst| rcpt_precedence(&other) > rcpt_precedence(worst))
                        {
                            worst = Some(other);
                        }
                    }
                },
            }
        }
        if let Some(refusal) = worst {
            let _ = tokio::time::timeout(GOODBYE, conn.command(Rset)).await;
            goodbye(&mut conn).await;
            return Err(refusal);
        }
        if accepted == 0 {
            goodbye(&mut conn).await;
            let reasons: Vec<&str> = refused.iter().map(|(_, reason)| reason.as_str()).collect();
            return Err(Refusal::RecipientsRefused {
                error: reasons.join("; "),
            });
        }
        match tokio::time::timeout_at(envelope_deadline, conn.command(Data)).await {
            Err(_) => return Err(late()),
            Ok(Err(error)) => {
                let refusal = reply_error(Phase::Data, &error);
                goodbye(&mut conn).await;
                return Err(refusal);
            }
            Ok(Ok(_)) => {}
        }

        // The point of no return: the server waits minutes for the body, and the ledger's
        // `sending` fits here. Without it, the connection closes before the end of data, and
        // the server has no message.
        if !gate.open().await {
            drop(conn);
            return Err(Refusal::Fenced);
        }

        let ended = Arc::new(AtomicBool::new(false));
        let flag = ended.clone();
        let mut chunks = message.raw.chunks(CHUNK);
        let parts = std::iter::from_fn(move || {
            let next = chunks.next();
            if next.is_none() {
                flag.store(true, Ordering::SeqCst);
            }
            next
        });
        let megabytes = (message.raw.len() as u64).div_ceil(1 << 20);
        let body_deadline = timeout
            + Duration::from_secs(megabytes)
            + Duration::from_secs(self.config.final_timeout_secs);
        let started = Instant::now();
        let reply = tokio::time::timeout(body_deadline, conn.message_iter(parts)).await;
        let past_end = ended.load(Ordering::SeqCst);
        match reply {
            Err(_) if past_end => Err(Refusal::Uncertain {
                error: format!(
                    "no reply to the end of data in {}s",
                    started.elapsed().as_secs()
                ),
            }),
            Err(_) => Err(Refusal::not_taken(
                "the body did not go out in time; the end of data was not sent",
                true,
            )),
            Ok(Err(error)) if error.status().is_some() => {
                let refusal = reply_error(Phase::Final, &error);
                goodbye(&mut conn).await;
                Err(refusal)
            }
            Ok(Err(error)) if past_end => Err(Refusal::Uncertain {
                error: format!("the connection failed after the end of data: {error}"),
            }),
            Ok(Err(error)) => Err(Refusal::not_taken(
                format!("the connection failed during the body: {error}"),
                true,
            )),
            Ok(Ok(response)) => {
                let provider: Vec<&str> = response.message().collect();
                let provider = provider.join(" ");
                goodbye(&mut conn).await;
                Ok(Delivered {
                    provider_id: (!provider.trim().is_empty())
                        .then(|| provider.trim().chars().take(200).collect()),
                    refused,
                })
            }
        }
    }
}

/// `QUIT`, briefly, and close.
async fn goodbye(conn: &mut AsyncSmtpConnection) {
    let _ = tokio::time::timeout(GOODBYE, conn.quit()).await;
}

/// The code and the text of a negative reply in lettre's error: `permanent error (550): 5.1.1
/// <ana@..>: user unknown` → `(550, "5.1.1 <ana@..>: user unknown")`.
pub(crate) fn reply_of(error: &lettre::transport::smtp::Error) -> Option<(u16, String)> {
    let code = u16::from(error.status()?);
    let display = error.to_string();
    let text = display
        .split_once("): ")
        .map(|(_, text)| text.to_string())
        .unwrap_or_default();
    Some((code, text))
}

/// A failure of the session: a negative reply goes by the table, the rest is not taken.
fn session_error(what: &str, error: &lettre::transport::smtp::Error) -> Refusal {
    match reply_of(error) {
        Some((code, text)) => match smtp_reply(Phase::Session, code, &text) {
            Refusal::NotTaken { .. } => {
                Refusal::not_taken(format!("{what}: {code} {}", text.trim()), true)
            }
            other => other,
        },
        None => Refusal::not_taken(format!("{what}: {error}"), true),
    }
}

/// A failure of a command in `phase`: a negative reply goes by the table; anything else (the
/// network, a reply that does not parse) is not taken, the transport at fault.
fn reply_error(phase: Phase, error: &lettre::transport::smtp::Error) -> Refusal {
    match reply_of(error) {
        Some((code, text)) => smtp_reply(phase, code, &text),
        None => Refusal::not_taken(format!("{}: {error}", phase.label()), true),
    }
}

#[cfg(test)]
#[path = "smtp_tests.rs"]
mod tests;
