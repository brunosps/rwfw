//! What each failure of a transport means for the failover: the tables of
//! `docs/specs/r22-email.md`, section 6.

#[cfg(any(feature = "ses", test))]
use std::time::Duration;

use super::transport::Refusal;

/// Where in the SMTP conversation a reply came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The connection, TLS, the greeting, EHLO, STARTTLS and AUTH.
    Session,
    Mail,
    Rcpt,
    /// `DATA`, before the 354.
    Data,
    /// The reply to the end of data.
    Final,
}

impl Phase {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Phase::Session => "session",
            Phase::Mail => "MAIL FROM",
            Phase::Rcpt => "RCPT TO",
            Phase::Data => "DATA",
            Phase::Final => "end of data",
        }
    }
}

/// The enhanced status code at the start of a reply's text: `5.1.1 ..` → `(5, 1, 1)`.
pub(crate) fn enhanced(text: &str) -> Option<(u16, u16, u16)> {
    let word = text.split_whitespace().next()?;
    let mut parts = word.split('.');
    let class: u16 = parts.next()?.parse().ok()?;
    let subject: u16 = parts.next()?.parse().ok()?;
    let detail: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !matches!(class, 2 | 4 | 5) || subject > 999 || detail > 999 {
        return None;
    }
    Some((class, subject, detail))
}

/// A quota: `5.4.5`, or a 4xx or 5xx whose text speaks of a quota or of a sending limit. It
/// comes before every other line, in any phase.
fn is_quota(code: u16, text: &str) -> bool {
    if enhanced(text) == Some((5, 4, 5)) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    (400..600).contains(&code)
        && (lower.contains("quota")
            || lower.contains("limit exceeded")
            || lower.contains("sending limit"))
}

/// A rate: a 421, or a 4xx with `4.7.0`, `4.7.1` or `4.7.28` and a text of limits.
fn is_rate(code: u16, text: &str) -> bool {
    if code == 421 {
        return true;
    }
    if !(400..500).contains(&code) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    matches!(enhanced(text), Some((4, 7, 0 | 1 | 28)))
        && (lower.contains("rate") || lower.contains("throttl") || lower.contains("too many"))
}

/// The class of a reply `code text` in `phase`.
pub(crate) fn smtp_reply(phase: Phase, code: u16, text: &str) -> Refusal {
    let error = format!("{}: {code} {}", phase.label(), text.trim());
    if is_quota(code, text) {
        return Refusal::Throttled {
            error,
            retry_after: None,
            quota: true,
        };
    }
    if is_rate(code, text) {
        return Refusal::Throttled {
            error,
            retry_after: None,
            quota: false,
        };
    }
    let permanent = (500..600).contains(&code);
    let extended = enhanced(text);
    match phase {
        Phase::Session => Refusal::not_taken(error, true),
        Phase::Mail if permanent => Refusal::NotTaken {
            error,
            sick: true,
            alarm: true,
        },
        Phase::Mail => Refusal::not_taken(error, false),
        Phase::Rcpt => {
            let refused = match extended {
                Some((5, 1, 1 | 2 | 3 | 6 | 10)) | Some((5, 2, 1)) => true,
                None => matches!(code, 550 | 551 | 553),
                _ => false,
            };
            if refused {
                Refusal::RecipientsRefused { error }
            } else if !permanent || code == 552 || extended == Some((5, 2, 2)) {
                Refusal::Deferred { error }
            } else {
                Refusal::not_taken(error, false)
            }
        }
        Phase::Data => Refusal::not_taken(error, false),
        Phase::Final => {
            let size = code == 552 || extended == Some((5, 3, 4));
            let content = code == 554 || matches!(extended, Some((5, 6, _)) | Some((5, 7, _)));
            if permanent && size {
                Refusal::MessageRefused {
                    error,
                    too_large: true,
                }
            } else if permanent && content {
                Refusal::MessageRefused {
                    error,
                    too_large: false,
                }
            } else {
                Refusal::not_taken(error, false)
            }
        }
    }
}

/// Of the recipients' classes, the one the message takes: asked to wait, then not taken, then
/// deferred.
pub(crate) fn rcpt_precedence(refusal: &Refusal) -> u8 {
    match refusal {
        Refusal::Throttled { .. } => 3,
        Refusal::NotTaken { .. } => 2,
        Refusal::Deferred { .. } => 1,
        _ => 0,
    }
}

/// The class of an answer of SES's API that is not a 200: `status`, the error's type (from
/// `x-amzn-ErrorType` or the body), its message and the `Retry-After`.
#[cfg(any(feature = "ses", test))]
pub(crate) fn ses(
    status: u16,
    error_type: Option<&str>,
    message: &str,
    retry_after: Option<Duration>,
) -> Refusal {
    let kind = error_type.unwrap_or_default();
    let error = match error_type {
        Some(kind) => format!("SES {status} {kind}: {message}"),
        None => format!("SES {status}: {message}"),
    };
    let lower = message.to_ascii_lowercase();
    if lower.contains("daily message quota exceeded") {
        return Refusal::Throttled {
            error,
            retry_after: Some(Duration::from_secs(600)),
            quota: false,
        };
    }
    if status == 429
        || matches!(
            kind,
            "TooManyRequestsException" | "ThrottlingException" | "LimitExceededException"
        )
        || lower.contains("maximum sending rate exceeded")
    {
        return Refusal::Throttled {
            error,
            retry_after,
            quota: false,
        };
    }
    if kind == "MessageRejected" {
        if lower.contains("not verified") {
            return Refusal::not_taken(error, true);
        }
        return Refusal::MessageRefused {
            error,
            too_large: false,
        };
    }
    if status == 413 || kind == "RequestEntityTooLargeException" {
        return Refusal::MessageRefused {
            error,
            too_large: true,
        };
    }
    if matches!(
        kind,
        "SendingPausedException"
            | "AccountSuspendedException"
            | "MailFromDomainNotVerifiedException"
            | "NotFoundException"
    ) || matches!(status, 401 | 403)
    {
        return Refusal::not_taken(error, true);
    }
    if (400..500).contains(&status) {
        return Refusal::NotTaken {
            error,
            sick: true,
            alarm: true,
        };
    }
    if status == 503 {
        return Refusal::not_taken(error, true);
    }
    Refusal::Uncertain { error }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(refusal: &Refusal) -> &'static str {
        match refusal {
            Refusal::NotTaken { sick: true, .. } => "not taken (sick)",
            Refusal::NotTaken { .. } => "not taken",
            Refusal::Throttled { quota: true, .. } => "quota",
            Refusal::Throttled { .. } => "asked to wait",
            Refusal::Deferred { .. } => "deferred",
            Refusal::Uncertain { .. } => "uncertain",
            Refusal::RecipientsRefused { .. } => "recipient refused",
            Refusal::MessageRefused {
                too_large: true, ..
            } => "too large",
            Refusal::MessageRefused { .. } => "message refused",
            Refusal::Fenced => "fenced",
        }
    }

    #[test]
    fn the_enhanced_code_starts_the_text() {
        assert_eq!(
            enhanced("5.1.1 <ana@example.com>: user unknown"),
            Some((5, 1, 1))
        );
        assert_eq!(enhanced("4.7.28 rate limited"), Some((4, 7, 28)));
        assert_eq!(enhanced("user unknown 5.1.1"), None);
        assert_eq!(enhanced("Ok"), None);
    }

    #[test]
    fn the_smtp_table_by_phase() {
        use Phase::*;
        for (phase, code, text, expected) in [
            (
                Session,
                535,
                "5.7.8 authentication failed",
                "not taken (sick)",
            ),
            (Session, 421, "4.7.0 too many connections", "asked to wait"),
            (Mail, 550, "5.7.1 sender not verified", "not taken (sick)"),
            (Mail, 451, "4.3.0 try later", "not taken"),
            (Mail, 450, "4.7.1 rate limit exceeded, slow down", "quota"),
            (
                Rcpt,
                550,
                "5.1.1 <ana@example.com>: user unknown",
                "recipient refused",
            ),
            (Rcpt, 550, "mailbox unavailable", "recipient refused"),
            (Rcpt, 553, "no such user", "recipient refused"),
            (Rcpt, 452, "4.2.2 mailbox full", "deferred"),
            (Rcpt, 450, "4.2.0 greylisted", "deferred"),
            (Rcpt, 552, "5.2.2 mailbox full", "deferred"),
            (Rcpt, 554, "5.7.1 relay access denied", "not taken"),
            (
                Rcpt,
                451,
                "4.7.1 too many recipients, rate",
                "asked to wait",
            ),
            (Data, 554, "5.5.1 no valid recipients", "not taken"),
            (Final, 552, "5.3.4 message too big", "too large"),
            (Final, 550, "5.3.4 message size exceeds limit", "too large"),
            (Final, 554, "5.7.1 spam detected", "message refused"),
            (Final, 550, "5.6.0 bad content", "message refused"),
            (Final, 451, "4.3.0 local error", "not taken"),
        ] {
            assert_eq!(
                class(&smtp_reply(phase, code, text)),
                expected,
                "{phase:?} {code} {text}"
            );
        }
    }

    #[test]
    fn the_quotas_of_google_and_office_365_pause() {
        let google = smtp_reply(
            Phase::Mail,
            550,
            "5.4.5 Daily user sending limit exceeded. For more information on Gmail sending \
             limits go to https://support.google.com/a/answer/166852",
        );
        assert_eq!(class(&google), "quota");
        let office = smtp_reply(
            Phase::Final,
            554,
            "5.2.0 STOREDRV.Submission.Exception:SubmissionQuotaExceededException; Failed to \
             process message due to a permanent exception",
        );
        assert_eq!(class(&office), "quota");
        assert_eq!(
            google.outcome(Duration::from_secs(900)),
            crate::budget::Outcome::RetryAfter(Duration::from_secs(900))
        );
    }

    #[test]
    fn the_ses_table() {
        for (status, kind, message, expected) in [
            (
                400,
                Some("MessageRejected"),
                "Daily message quota exceeded.",
                "asked to wait",
            ),
            (
                429,
                Some("TooManyRequestsException"),
                "Too many requests",
                "asked to wait",
            ),
            (
                400,
                Some("ThrottlingException"),
                "Maximum sending rate exceeded.",
                "asked to wait",
            ),
            (
                400,
                Some("MessageRejected"),
                "Email address is not verified. The following identities failed",
                "not taken (sick)",
            ),
            (
                400,
                Some("MessageRejected"),
                "Illegal header",
                "message refused",
            ),
            (
                413,
                Some("RequestEntityTooLargeException"),
                "too large",
                "too large",
            ),
            (
                400,
                Some("AccountSuspendedException"),
                "suspended",
                "not taken (sick)",
            ),
            (
                403,
                None,
                "The security token included in the request is invalid",
                "not taken (sick)",
            ),
            (400, Some("BadRequestException"), "bad", "not taken (sick)"),
            (503, None, "unavailable", "not taken (sick)"),
            (500, None, "internal", "uncertain"),
            (504, None, "gateway timeout", "uncertain"),
        ] {
            assert_eq!(
                class(&ses(status, kind, message, None)),
                expected,
                "{status} {message}"
            );
        }
        let daily = ses(
            400,
            Some("LimitExceededException"),
            "Daily message quota exceeded",
            None,
        );
        assert_eq!(
            daily.outcome(Duration::from_secs(900)),
            crate::budget::Outcome::RetryAfter(Duration::from_secs(600))
        );
    }
}
