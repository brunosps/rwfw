//! The `smtp` driver against a scripted server on the loopback: each row of the SMTP table by
//! phase (the R22 spec, section 6), the deadlines, the gate after the 354,
//! STARTTLS and the recipients one by one.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::net::tcp::OwnedWriteHalf;

use super::Smtp;
use crate::mail::MailConfig;
use crate::mail::config::{SmtpConfig, Tls};
use crate::mail::transport::testkit::{Probe, class, message, message_of};
use crate::mail::transport::{Open, OutgoingMessage, Refusal};

/// What the server does at a step of the conversation.
enum Act {
    Reply(String),
    /// Reply, then close the connection.
    ReplyClose(String),
    /// Never answer, and keep the connection open.
    Hang,
    /// Close the connection without a word.
    Close,
}

fn reply(text: &str) -> Act {
    Act::Reply(text.to_string())
}

/// The command's verb: `MAIL FROM:<..>` → `MAIL`. The server calls the script with `CONNECT`
/// for the greeting and `.` for the end of data.
fn verb(command: &str) -> String {
    command
        .split(' ')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
}

/// A server that takes everything.
fn takes(command: &str) -> Act {
    match verb(command).as_str() {
        "CONNECT" => reply("220 mx.test ESMTP"),
        "EHLO" => reply("250-mx.test\r\n250-PIPELINING\r\n250-AUTH PLAIN LOGIN\r\n250 8BITMIME"),
        "AUTH" => reply("235 2.7.0 Authentication successful"),
        "MAIL" => reply("250 2.1.0 Ok"),
        "RCPT" => reply("250 2.1.5 Ok"),
        "DATA" => reply("354 End data with <CR><LF>.<CR><LF>"),
        "." => reply("250 2.0.0 Ok: queued as 4FX9"),
        "RSET" => reply("250 2.0.0 Ok"),
        "QUIT" => Act::ReplyClose("221 2.0.0 Bye".to_string()),
        _ => reply("502 5.5.2 Error: command not recognized"),
    }
}

/// `takes`, except at `step` (a verb, `CONNECT` or `.`), where it does `act`.
fn except(step: &'static str, act: fn() -> Act) -> impl Fn(&str) -> Act + Send + Sync + 'static {
    move |command| {
        if verb(command) == step {
            act()
        } else {
            takes(command)
        }
    }
}

struct Server {
    addr: SocketAddr,
    log: Arc<Mutex<Vec<String>>>,
    body: Arc<Mutex<Vec<u8>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    async fn start(script: impl Fn(&str) -> Act + Send + Sync + 'static) -> Self {
        Self::dropping_body_after(None, script).await
    }

    /// A server that closes the connection once `limit` bytes of the body came in.
    async fn dropping_body_after(
        limit: Option<usize>,
        script: impl Fn(&str) -> Act + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        let log = Arc::new(Mutex::new(Vec::new()));
        let body = Arc::new(Mutex::new(Vec::new()));
        let task = tokio::spawn(serve(listener, script, limit, log.clone(), body.clone()));
        Server {
            addr,
            log,
            body,
            task,
        }
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    /// The commands, once the server saw the connection end.
    async fn finished(self) -> (Vec<String>, Vec<u8>) {
        let _ = tokio::time::timeout(Duration::from_secs(10), self.task).await;
        let log = self.log.lock().unwrap().clone();
        let body = self.body.lock().unwrap().clone();
        (log, body)
    }
}

async fn serve(
    listener: TcpListener,
    script: impl Fn(&str) -> Act,
    limit: Option<usize>,
    log: Arc<Mutex<Vec<String>>>,
    body: Arc<Mutex<Vec<u8>>>,
) {
    let Ok((stream, _)) = listener.accept().await else {
        return;
    };
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    if !answer(&mut write, script("CONNECT")).await {
        return;
    }
    let mut line = Vec::new();
    loop {
        line.clear();
        match read.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let command = String::from_utf8_lossy(&line).trim_end().to_string();
        log.lock().unwrap().push(command.clone());
        let act = script(&command);
        let body_follows =
            verb(&command) == "DATA" && matches!(&act, Act::Reply(text) if text.starts_with("354"));
        if !answer(&mut write, act).await {
            return;
        }
        if !body_follows {
            continue;
        }
        loop {
            line.clear();
            match read.read_until(b'\n', &mut line).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            if line == b".\r\n" {
                break;
            }
            let mut kept = body.lock().unwrap();
            kept.extend_from_slice(&line);
            if limit.is_some_and(|limit| kept.len() >= limit) {
                log.lock()
                    .unwrap()
                    .push("<dropped during the body>".to_string());
                return;
            }
        }
        log.lock().unwrap().push(".".to_string());
        if !answer(&mut write, script(".")).await {
            return;
        }
    }
}

/// Do `act`; `false` when the connection ends.
async fn answer(write: &mut OwnedWriteHalf, act: Act) -> bool {
    match act {
        Act::Reply(text) => write
            .write_all(format!("{text}\r\n").as_bytes())
            .await
            .is_ok(),
        Act::ReplyClose(text) => {
            let _ = write.write_all(format!("{text}\r\n").as_bytes()).await;
            false
        }
        Act::Hang => {
            std::future::pending::<()>().await;
            false
        }
        Act::Close => false,
    }
}

fn config(addr: SocketAddr) -> SmtpConfig {
    SmtpConfig {
        host: addr.ip().to_string(),
        port: Some(addr.port()),
        tls: Tls::None,
        username: None,
        password_env: None,
        timeout_secs: 1,
        final_timeout_secs: 1,
        hello_name: None,
    }
}

fn smtp(config: SmtpConfig) -> Smtp {
    Smtp::new("primary", config, &MailConfig::default()).expect("the driver")
}

/// A driver with a username and its password.
fn smtp_with_password(addr: SocketAddr) -> Smtp {
    let mut driver = smtp(SmtpConfig {
        username: Some("app".to_string()),
        ..config(addr)
    });
    driver.password = Some("secret".to_string());
    driver
}

fn verbs(log: &[String]) -> Vec<String> {
    log.iter().map(|command| verb(command)).collect()
}

#[tokio::test]
async fn a_message_goes_through_the_whole_conversation() {
    let server = Server::start(takes).await;
    let message = message();
    let delivered = smtp(config(server.addr))
        .deliver(&message, &Open)
        .await
        .expect("the server took it");
    assert_eq!(
        delivered.provider_id.as_deref(),
        Some("2.0.0 Ok: queued as 4FX9")
    );
    assert!(delivered.refused.is_empty());
    let (log, body) = server.finished().await;
    assert_eq!(
        log,
        [
            "EHLO example.com",
            "MAIL FROM:<noreply@example.com>",
            "RCPT TO:<ana@example.com>",
            "DATA",
            ".",
            "QUIT",
        ]
    );
    // The body as it went: the line with a lone dot went doubled, and came whole.
    let raw = String::from_utf8(message.raw.to_vec()).unwrap();
    let body = String::from_utf8(body).unwrap();
    assert!(raw.contains("\r\n.\r\n"), "{raw}");
    assert_eq!(
        body.replace("\r\n..\r\n", "\r\n.\r\n").trim_end(),
        raw.trim_end()
    );
}

#[tokio::test]
async fn the_ehlo_says_the_hello_name() {
    let server = Server::start(takes).await;
    let driver = smtp(SmtpConfig {
        hello_name: Some("mta.example.org".to_string()),
        ..config(server.addr)
    });
    driver.deliver(&message(), &Open).await.expect("sent");
    let (log, _) = server.finished().await;
    assert_eq!(log[0], "EHLO mta.example.org");
}

#[tokio::test]
async fn each_reply_goes_by_the_table_of_its_phase() {
    /// The phase, what the server does there, and the class.
    type Row = (&'static str, fn() -> Act, &'static str);
    let rows: [Row; 21] = [
        // The session: the greeting, EHLO and AUTH.
        (
            "CONNECT",
            || reply("421 4.7.0 mx.test Too many connections, slow down"),
            "asked to wait",
        ),
        (
            "CONNECT",
            || reply("554 5.7.1 mx.test No SMTP service here"),
            "not taken (sick)",
        ),
        (
            "EHLO",
            || reply("550 5.7.1 Access denied"),
            "not taken (sick)",
        ),
        (
            "AUTH",
            || reply("535 5.7.8 Error: authentication failed"),
            "not taken (sick)",
        ),
        (
            "AUTH",
            || reply("454 4.7.0 Too many login attempts, rate limited"),
            "asked to wait",
        ),
        // MAIL FROM.
        (
            "MAIL",
            || reply("451 4.7.1 Rate limited, too many messages"),
            "asked to wait",
        ),
        (
            "MAIL",
            || reply("550 5.7.1 Sender address rejected: not verified"),
            "not taken (alarm)",
        ),
        (
            "MAIL",
            || reply("550 5.4.5 Daily user sending limit exceeded"),
            "quota",
        ),
        ("MAIL", || reply("451 4.3.0 Try again later"), "not taken"),
        // RCPT TO, with one recipient.
        (
            "RCPT",
            || reply("550 5.1.1 <ana@example.com>: User unknown"),
            "recipient refused",
        ),
        (
            "RCPT",
            || reply("550 Mailbox unavailable"),
            "recipient refused",
        ),
        ("RCPT", || reply("452 4.2.2 Mailbox full"), "deferred"),
        (
            "RCPT",
            || reply("554 5.7.1 Relay access denied"),
            "not taken",
        ),
        (
            "RCPT",
            || reply("450 4.7.1 Too many recipients, rate exceeded"),
            "asked to wait",
        ),
        // DATA, before the 354.
        (
            "DATA",
            || reply("451 4.7.1 Throttled: too many messages"),
            "asked to wait",
        ),
        (
            "DATA",
            || reply("554 5.5.1 No valid recipients"),
            "not taken",
        ),
        // The reply to the end of data.
        (
            ".",
            || reply("451 4.7.1 Throttled, try later"),
            "asked to wait",
        ),
        (
            ".",
            || reply("552 5.3.4 Message size exceeds fixed limit"),
            "too large",
        ),
        (
            ".",
            || reply("554 5.7.1 Message rejected as spam"),
            "message refused",
        ),
        (
            ".",
            || reply("451 4.3.0 Local error in processing"),
            "not taken",
        ),
        (
            ".",
            || reply("554 5.2.0 STOREDRV.Submission.Exception:SubmissionQuotaExceededException"),
            "quota",
        ),
    ];
    for (step, act, expected) in rows {
        let server = Server::start(except(step, act)).await;
        let refusal = smtp_with_password(server.addr)
            .deliver(&message(), &Open)
            .await
            .expect_err("refused");
        assert_eq!(class(&refusal), expected, "{step}: {}", refusal.error());
        let (log, body) = server.finished().await;
        let verbs = verbs(&log);
        if matches!(step, "MAIL" | "RCPT" | "DATA" | ".") {
            assert_eq!(
                verbs.last().map(String::as_str),
                Some("QUIT"),
                "{step}: {log:?}"
            );
        }
        if step != "." {
            // Refused before the 354: nothing of the body went.
            assert!(body.is_empty(), "{step}: {log:?}");
            assert!(!verbs.iter().any(|verb| verb == "."), "{step}: {log:?}");
        }
        if step == "RCPT" && expected != "recipient refused" {
            assert!(verbs.iter().any(|verb| verb == "RSET"), "{step}: {log:?}");
        }
    }
}

#[tokio::test]
async fn a_server_without_a_greeting_is_not_taken_in_time() {
    let server = Server::start(except("CONNECT", || Act::Hang)).await;
    let started = Instant::now();
    let refusal = smtp(config(server.addr))
        .deliver(&message(), &Open)
        .await
        .expect_err("no greeting");
    assert_eq!(class(&refusal), "not taken (sick)", "{}", refusal.error());
    assert!(
        refusal.error().contains("no greeting"),
        "{}",
        refusal.error()
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert!(server.log().is_empty());
}

#[tokio::test]
async fn a_refused_connection_is_not_taken() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let refusal = smtp(config(addr))
        .deliver(&message(), &Open)
        .await
        .expect_err("nobody listens");
    assert_eq!(class(&refusal), "not taken (sick)", "{}", refusal.error());
}

#[tokio::test]
async fn starttls_is_required_when_the_config_says_so() {
    let server = Server::start(takes).await;
    let refusal = smtp(SmtpConfig {
        tls: Tls::Starttls,
        ..config(server.addr)
    })
    .deliver(&message(), &Open)
    .await
    .expect_err("no STARTTLS offered");
    assert_eq!(class(&refusal), "not taken (sick)");
    assert!(refusal.error().contains("STARTTLS"), "{}", refusal.error());
    let (log, _) = server.finished().await;
    assert_eq!(verbs(&log), ["EHLO", "QUIT"], "never in plain text");
}

/// A server that offers STARTTLS and does `act` when asked for it.
fn offers_starttls(act: fn() -> Act) -> impl Fn(&str) -> Act + Send + Sync + 'static {
    move |command| match verb(command).as_str() {
        "EHLO" => reply("250-mx.test\r\n250-STARTTLS\r\n250 8BITMIME"),
        "STARTTLS" => act(),
        _ => takes(command),
    }
}

#[tokio::test]
async fn a_refused_or_failed_starttls_is_not_taken() {
    for act in [
        (|| reply("454 4.7.0 TLS not available due to local problem")) as fn() -> Act,
        || Act::ReplyClose("220 2.0.0 Ready to start TLS".to_string()),
        || reply("220 2.0.0 Ready to start TLS"),
    ] {
        let server = Server::start(offers_starttls(act)).await;
        let refusal = smtp(SmtpConfig {
            tls: Tls::Starttls,
            ..config(server.addr)
        })
        .deliver(&message(), &Open)
        .await
        .expect_err("no TLS");
        assert_eq!(class(&refusal), "not taken (sick)", "{}", refusal.error());
        let log = server.log();
        assert!(log.iter().any(|command| command == "STARTTLS"), "{log:?}");
        assert!(!verbs(&log).iter().any(|verb| verb == "MAIL"), "{log:?}");
    }
}

#[tokio::test]
async fn implicit_tls_against_a_plain_server_is_not_taken() {
    let server = Server::start(takes).await;
    let refusal = smtp(SmtpConfig {
        tls: Tls::Tls,
        ..config(server.addr)
    })
    .deliver(&message(), &Open)
    .await
    .expect_err("no TLS");
    assert_eq!(class(&refusal), "not taken (sick)", "{}", refusal.error());
    assert!(!verbs(&server.log()).iter().any(|verb| verb == "MAIL"));
}

#[tokio::test]
async fn auth_sends_the_password_and_a_missing_one_sends_nothing() {
    let server = Server::start(takes).await;
    smtp_with_password(server.addr)
        .deliver(&message(), &Open)
        .await
        .expect("sent");
    let (log, _) = server.finished().await;
    // PLAIN: "\0app\0secret".
    assert_eq!(log[1], "AUTH PLAIN AGFwcABzZWNyZXQ=");

    let server = Server::start(takes).await;
    let driver = smtp(SmtpConfig {
        username: Some("app".to_string()),
        password_env: Some("RWFW_TEST_SMTP_PASSWORD_THAT_IS_NOT_SET".to_string()),
        ..config(server.addr)
    });
    let refusal = driver
        .deliver(&message(), &Open)
        .await
        .expect_err("no password");
    assert_eq!(class(&refusal), "not taken (sick)");
    assert!(
        refusal
            .error()
            .contains("RWFW_TEST_SMTP_PASSWORD_THAT_IS_NOT_SET"),
        "{}",
        refusal.error()
    );
    let (log, _) = server.finished().await;
    assert_eq!(verbs(&log), ["EHLO", "QUIT"]);
}

fn to(message: &mut OutgoingMessage, recipients: &[&str]) {
    message.recipients = recipients.iter().map(|email| email.to_string()).collect();
}

#[tokio::test]
async fn a_refused_recipient_leaves_the_others() {
    let server = Server::start(|command: &str| {
        if command == "RCPT TO:<gone@example.com>" {
            reply("550 5.1.1 <gone@example.com>: Recipient address rejected: User unknown")
        } else {
            takes(command)
        }
    })
    .await;
    let mut message = message();
    to(
        &mut message,
        &["ana@example.com", "gone@example.com", "bia@example.com"],
    );
    let delivered = smtp(config(server.addr))
        .deliver(&message, &Open)
        .await
        .expect("two recipients took it");
    assert_eq!(delivered.refused.len(), 1);
    assert_eq!(delivered.refused[0].0, "gone@example.com");
    assert!(
        delivered.refused[0].1.contains("5.1.1"),
        "{:?}",
        delivered.refused
    );
    let (log, _) = server.finished().await;
    assert_eq!(
        verbs(&log),
        ["EHLO", "MAIL", "RCPT", "RCPT", "RCPT", "DATA", ".", "QUIT"]
    );
}

#[tokio::test]
async fn every_recipient_refused_sends_no_data() {
    let server = Server::start(except("RCPT", || reply("550 5.1.1 User unknown"))).await;
    let mut message = message();
    to(&mut message, &["gone@example.com", "left@example.com"]);
    let refusal = smtp(config(server.addr))
        .deliver(&message, &Open)
        .await
        .expect_err("nobody");
    assert_eq!(class(&refusal), "recipient refused");
    let (log, _) = server.finished().await;
    assert_eq!(verbs(&log), ["EHLO", "MAIL", "RCPT", "RCPT", "QUIT"]);
}

#[tokio::test]
async fn the_recipients_classes_go_by_precedence() {
    // Each recipient's reply, and the class the message takes.
    let cases: [(&[(&str, &str)], &str); 4] = [
        (
            &[
                ("ana", "452 4.2.2 Mailbox full"),
                ("bia", "554 5.7.1 Relay access denied"),
                ("caio", "450 4.7.1 Too many recipients, rate exceeded"),
            ],
            "asked to wait",
        ),
        (
            &[
                ("ana", "452 4.2.2 Mailbox full"),
                ("bia", "554 5.7.1 Relay access denied"),
            ],
            "not taken",
        ),
        (
            &[("ana", "250 2.1.5 Ok"), ("bia", "450 4.2.0 Greylisted")],
            "deferred",
        ),
        (
            &[
                ("ana", "550 5.1.1 User unknown"),
                ("bia", "452 4.2.2 Mailbox full"),
            ],
            "deferred",
        ),
    ];
    for (replies, expected) in cases {
        let script: Vec<(String, String)> = replies
            .iter()
            .map(|(name, text)| (format!("RCPT TO:<{name}@example.com>"), text.to_string()))
            .collect();
        let server = Server::start(move |command: &str| {
            match script.iter().find(|(rcpt, _)| rcpt == command) {
                Some((_, text)) => reply(text),
                None => takes(command),
            }
        })
        .await;
        let mut message = message();
        let names: Vec<String> = replies
            .iter()
            .map(|(name, _)| format!("{name}@example.com"))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        to(&mut message, &names);
        let refusal = smtp(config(server.addr))
            .deliver(&message, &Open)
            .await
            .expect_err("refused");
        assert_eq!(
            class(&refusal),
            expected,
            "{replies:?}: {}",
            refusal.error()
        );
        let (log, _) = server.finished().await;
        let verbs = verbs(&log);
        assert_eq!(&verbs[verbs.len() - 2..], ["RSET", "QUIT"], "{log:?}");
        assert!(!verbs.iter().any(|verb| verb == "DATA"), "{log:?}");
    }
}

#[tokio::test]
async fn the_gate_opens_after_the_354() {
    let server = Server::start(takes).await;
    let (log, body) = (server.log.clone(), server.body.clone());
    let seen = Arc::new(Mutex::new(None));
    let kept = seen.clone();
    let gate = Probe(move || {
        *kept.lock().unwrap() = Some((log.lock().unwrap().clone(), body.lock().unwrap().len()));
        true
    });
    smtp(config(server.addr))
        .deliver(&message(), &gate)
        .await
        .expect("sent");
    let (log_then, body_then) = seen.lock().unwrap().clone().expect("the gate opened");
    assert_eq!(verbs(&log_then), ["EHLO", "MAIL", "RCPT", "DATA"]);
    assert_eq!(body_then, 0);
}

#[tokio::test]
async fn a_closed_gate_sends_no_body() {
    let server = Server::start(takes).await;
    let refusal = smtp(config(server.addr))
        .deliver(&message(), &Probe(|| false))
        .await
        .expect_err("fenced");
    assert_eq!(refusal, Refusal::Fenced);
    let (log, body) = server.finished().await;
    assert_eq!(verbs(&log), ["EHLO", "MAIL", "RCPT", "DATA"]);
    assert!(
        body.is_empty(),
        "the server has no message: {} bytes",
        body.len()
    );
}

/// What `work` gives, and how long it took without the time the process was stopped: a machine
/// that freezes it for a minute to cool down takes one beat, and not the minute.
async fn beats<T>(work: impl Future<Output = T>) -> (T, Duration) {
    const BEAT: Duration = Duration::from_millis(50);
    let mut work = std::pin::pin!(work);
    let mut ran = Duration::ZERO;
    loop {
        match tokio::time::timeout(BEAT, &mut work).await {
            Ok(value) => return (value, ran),
            Err(_) => ran += BEAT,
        }
    }
}

#[tokio::test]
async fn no_reply_after_the_end_of_data_is_uncertain() {
    let server = Server::start(except(".", || Act::Hang)).await;
    let driver = smtp(config(server.addr));
    let (refusal, ran) = beats(driver.deliver(&message(), &Open)).await;
    let refusal = refusal.expect_err("no reply");
    assert_eq!(class(&refusal), "uncertain", "{}", refusal.error());
    assert!(
        refusal.error().contains("end of data"),
        "{}",
        refusal.error()
    );
    // The deadline: the timeout, 1 s per MB and final_timeout_secs.
    assert!(ran < Duration::from_secs(6), "{ran:?}");
    assert_eq!(verbs(&server.log()), ["EHLO", "MAIL", "RCPT", "DATA", "."]);
}

#[tokio::test]
async fn a_connection_dropped_after_the_end_of_data_is_uncertain() {
    let server = Server::start(except(".", || Act::Close)).await;
    let refusal = smtp(config(server.addr))
        .deliver(&message(), &Open)
        .await
        .expect_err("dropped");
    assert_eq!(class(&refusal), "uncertain", "{}", refusal.error());
}

#[tokio::test]
async fn a_connection_dropped_during_the_body_is_not_taken() {
    let server = Server::dropping_body_after(Some(4096), takes).await;
    // Far more than the buffers of the loopback hold: the end of data never goes.
    let message = message_of(32 << 20);
    let refusal = smtp(config(server.addr))
        .deliver(&message, &Open)
        .await
        .expect_err("dropped");
    assert_eq!(class(&refusal), "not taken (sick)", "{}", refusal.error());
    assert!(
        refusal.error().contains("during the body"),
        "{}",
        refusal.error()
    );
    let (log, _) = server.finished().await;
    assert_eq!(
        log.last().map(String::as_str),
        Some("<dropped during the body>")
    );
}

#[tokio::test]
async fn the_body_is_sent_whole_in_pieces() {
    let server = Server::start(takes).await;
    let message = message_of(300 * 1024 + 7);
    smtp(config(server.addr))
        .deliver(&message, &Open)
        .await
        .expect("sent");
    let raw = message.raw.to_vec();
    let body = server.finished().await.1;
    assert_eq!(body.len(), raw.len() + 2, "the last line gets its CRLF");
    assert_eq!(&body[..raw.len()], raw.as_slice());
}
