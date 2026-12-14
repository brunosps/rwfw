//! The `ses` driver against a scripted HTTP server on the loopback: the SigV4 signature with
//! the system's time, the raw message in base64, the error's type from the header or the body,
//! and each row of the SES table (`docs/specs/r22-email.md`, section 6).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::{MAX_BYTES, Ses};
use crate::budget::Outcome;
use crate::mail::config::SesConfig;
use crate::mail::transport::testkit::{Probe, class, message};
use crate::mail::transport::{Open, Refusal};

const KEY_ID: &str = "AKIDEXAMPLE";
const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

#[derive(Clone, Debug)]
struct Request {
    line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> &str {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .unwrap_or_else(|| panic!("no header {name}: {:?}", self.headers))
    }
}

/// What the server does once it read a whole request.
#[derive(Clone)]
enum Answer {
    /// The status, the extra headers and the body.
    Respond(u16, Vec<(&'static str, String)>, String),
    /// The status and the headers, then a body shorter than its `content-length`, and the end.
    Cut(u16, Vec<(&'static str, String)>),
    Hang,
    Close,
}

struct Api {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Api {
    async fn start(answer: Answer) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = requests.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(handle(stream, answer.clone(), kept.clone()));
            }
        });
        Api { addr, requests }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn only_request(&self) -> Request {
        let requests = self.requests();
        assert_eq!(
            requests.len(),
            1,
            "one request, never a retry: {requests:?}"
        );
        requests.into_iter().next().unwrap()
    }
}

async fn handle(stream: TcpStream, answer: Answer, requests: Arc<Mutex<Vec<Request>>>) {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let mut line = String::new();
    if read.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }
    let request_line = line.trim_end().to_string();
    let mut headers = Vec::new();
    loop {
        line.clear();
        if read.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.trim_end().split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let length: usize = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    if read.read_exact(&mut body).await.is_err() {
        return;
    }
    requests.lock().unwrap().push(Request {
        line: request_line,
        headers,
        body,
    });
    let head = |status: u16, extra: &[(&str, String)], length: usize| {
        let mut head = format!(
            "HTTP/1.1 {status} Answer\r\ncontent-type: application/json\r\ncontent-length: \
             {length}\r\nconnection: close\r\n"
        );
        for (name, value) in extra {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        head
    };
    match answer {
        Answer::Respond(status, extra, body) => {
            let text = head(status, &extra, body.len()) + &body;
            let _ = write.write_all(text.as_bytes()).await;
            let _ = write.shutdown().await;
        }
        Answer::Cut(status, extra) => {
            let text = head(status, &extra, 200) + "{\"message\":\"Daily";
            let _ = write.write_all(text.as_bytes()).await;
            let _ = write.flush().await;
        }
        Answer::Hang => std::future::pending::<()>().await,
        Answer::Close => {}
    }
}

fn config(addr: SocketAddr) -> SesConfig {
    SesConfig {
        region: "us-east-1".to_string(),
        access_key_id_env: "RWFW_TEST_SES_KEY_THAT_IS_NOT_SET".to_string(),
        secret_access_key_env: "RWFW_TEST_SES_SECRET_THAT_IS_NOT_SET".to_string(),
        configuration_set: None,
        endpoint: Some(format!("http://{addr}/")),
        timeout_secs: 1,
    }
}

/// The driver with its credentials, which `new` reads from the variables.
fn ses(config: SesConfig) -> Ses {
    let mut ses = Ses::new("ses", config).expect("the driver");
    assert!(
        ses.credentials.is_none(),
        "the test's variables are not set"
    );
    ses.credentials = Some((KEY_ID.to_string(), SECRET.to_string()));
    ses
}

fn json(message: &str) -> String {
    serde_json::json!({ "message": message }).to_string()
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The signature of `request`, computed again from what the server received.
fn check_signature(request: &Request) -> (String, String) {
    let authorization = request.header("authorization");
    let fields: HashMap<&str, &str> = authorization
        .strip_prefix("AWS4-HMAC-SHA256 ")
        .unwrap_or_else(|| panic!("not SigV4: {authorization}"))
        .split(", ")
        .filter_map(|field| field.split_once('='))
        .collect();
    let (key_id, scope) = fields["Credential"].split_once('/').expect("a credential");
    assert_eq!(key_id, KEY_ID);
    let signed = fields["SignedHeaders"];
    for name in ["content-type", "host", "x-amz-date"] {
        assert!(
            signed.split(';').any(|signed| signed == name),
            "{name} is signed: {signed}"
        );
    }
    let amz_date = request.header("x-amz-date");
    let headers: String = signed
        .split(';')
        .map(|name| format!("{name}:{}\n", request.header(name).trim()))
        .collect();
    let canonical = format!(
        "POST\n/v2/email/outbound-emails\n\n{headers}\n{signed}\n{}",
        hex(&Sha256::digest(&request.body))
    );
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mut parts = scope.split('/');
    let date = parts.next().expect("the date");
    let mut key = hmac(format!("AWS4{SECRET}").as_bytes(), date);
    for part in parts {
        key = hmac(&key, part);
    }
    assert_eq!(
        hex(&hmac(&key, &to_sign)),
        fields["Signature"],
        "the signature"
    );
    (scope.to_string(), amz_date.to_string())
}

#[tokio::test]
async fn the_request_is_signed_with_the_system_time_and_carries_the_raw_message() {
    let api = Api::start(Answer::Respond(
        200,
        Vec::new(),
        r#"{"MessageId":"0100018c-ses-id"}"#.to_string(),
    ))
    .await;
    let driver = ses(SesConfig {
        configuration_set: Some("transactional".to_string()),
        ..config(api.addr)
    });
    let message = message();
    // A test's clock a month ahead: the signature still takes the system's time.
    let clock = crate::clock::Clock::controlled();
    clock.travel(chrono::Duration::days(30));
    let delivered = clock
        .scope(driver.deliver(&message, &Open))
        .await
        .expect("SES took it");
    assert_eq!(delivered.provider_id.as_deref(), Some("0100018c-ses-id"));

    let request = api.only_request();
    assert_eq!(request.line, "POST /v2/email/outbound-emails HTTP/1.1");
    assert_eq!(request.header("content-type"), "application/json");
    let (scope, amz_date) = check_signature(&request);
    let now = chrono::Utc::now();
    assert_eq!(
        scope,
        format!("{}/us-east-1/ses/aws4_request", now.format("%Y%m%d"))
    );
    let signed_at = chrono::NaiveDateTime::parse_from_str(&amz_date, "%Y%m%dT%H%M%SZ")
        .expect("x-amz-date")
        .and_utc();
    assert!(
        (now - signed_at).num_seconds().abs() < 300,
        "{amz_date} vs {now}"
    );

    let body: serde_json::Value = serde_json::from_slice(&request.body).expect("JSON");
    assert_eq!(body["FromEmailAddress"], "noreply@example.com");
    assert_eq!(
        body["Destination"]["ToAddresses"],
        serde_json::json!(["ana@example.com"])
    );
    assert_eq!(body["ConfigurationSetName"], "transactional");
    let raw = base64::engine::general_purpose::STANDARD
        .decode(
            body["Content"]["Raw"]["Data"]
                .as_str()
                .expect("the raw data"),
        )
        .expect("base64");
    assert_eq!(raw, message.raw.as_slice());
}

#[tokio::test]
async fn the_error_type_comes_from_the_header_or_the_body() {
    let cases = [
        // The header, without what follows the `:`.
        (
            vec![(
                "x-amzn-ErrorType",
                "MessageRejected:http://internal.amazon.com/coral/com.amazonaws.ses/".to_string(),
            )],
            json("Illegal header"),
            "message refused",
            "MessageRejected",
        ),
        // The body's `__type`, without what comes before the `#`.
        (
            Vec::new(),
            r#"{"__type":"com.amazonaws.ses.v2#MessageRejected","message":"Email address is not verified."}"#
                .to_string(),
            "not taken (sick)",
            "MessageRejected",
        ),
        // The body's `code`, and its `Message`.
        (
            Vec::new(),
            r#"{"code":"AccountSuspendedException","Message":"Account suspended"}"#.to_string(),
            "not taken (sick)",
            "AccountSuspendedException",
        ),
        (
            Vec::new(),
            r#"{"code":"ValidationError","message":"1 validation error detected"}"#.to_string(),
            "not taken (alarm)",
            "ValidationError",
        ),
    ];
    for (headers, body, expected, kind) in cases {
        let api = Api::start(Answer::Respond(400, headers, body.clone())).await;
        let refusal = ses(config(api.addr))
            .deliver(&message(), &Open)
            .await
            .expect_err("refused");
        assert_eq!(class(&refusal), expected, "{body}: {}", refusal.error());
        assert!(refusal.error().contains(kind), "{}", refusal.error());
        assert!(
            !refusal.error().contains('{'),
            "the message, not the JSON: {}",
            refusal.error()
        );
    }
}

#[tokio::test]
async fn each_answer_goes_by_the_ses_table() {
    let wait = |seconds| Outcome::RetryAfter(Duration::from_secs(seconds));
    let retry_after = |seconds: &str| vec![("retry-after", seconds.to_string())];
    /// The status, the header's type, the body, the other headers, the class and the outcome.
    type Row = (
        u16,
        Option<&'static str>,
        &'static str,
        Vec<(&'static str, String)>,
        &'static str,
        Outcome,
    );
    let rows: Vec<Row> = vec![
        // The daily quota before the rate: its text matches both.
        (
            400,
            Some("LimitExceededException"),
            "Daily message quota exceeded.",
            Vec::new(),
            "asked to wait",
            wait(600),
        ),
        (
            429,
            Some("TooManyRequestsException"),
            "Daily message quota exceeded.",
            retry_after("7"),
            "asked to wait",
            wait(600),
        ),
        (
            429,
            Some("TooManyRequestsException"),
            "Maximum sending rate exceeded.",
            retry_after("7"),
            "asked to wait",
            wait(7),
        ),
        (
            429,
            None,
            "Too Many Requests",
            Vec::new(),
            "asked to wait",
            Outcome::Throttled,
        ),
        (
            400,
            Some("ThrottlingException"),
            "Rate exceeded",
            Vec::new(),
            "asked to wait",
            Outcome::Throttled,
        ),
        (
            400,
            Some("LimitExceededException"),
            "Maximum sending rate exceeded.",
            Vec::new(),
            "asked to wait",
            Outcome::Throttled,
        ),
        (
            400,
            Some("MessageRejected"),
            "Email address is not verified. The following identities failed the check in region US-EAST-1: noreply@example.com",
            Vec::new(),
            "not taken (sick)",
            Outcome::Failed,
        ),
        (
            400,
            Some("MessageRejected"),
            "Illegal address",
            Vec::new(),
            "message refused",
            Outcome::Ok,
        ),
        (
            413,
            Some("RequestEntityTooLargeException"),
            "Request too large",
            Vec::new(),
            "too large",
            Outcome::Ok,
        ),
        (
            413,
            None,
            "Request Entity Too Large",
            Vec::new(),
            "too large",
            Outcome::Ok,
        ),
        (
            400,
            Some("SendingPausedException"),
            "Sending is paused",
            Vec::new(),
            "not taken (sick)",
            Outcome::Failed,
        ),
        (
            400,
            Some("AccountSuspendedException"),
            "Account suspended",
            Vec::new(),
            "not taken (sick)",
            Outcome::Failed,
        ),
        (
            400,
            Some("MailFromDomainNotVerifiedException"),
            "Not verified",
            Vec::new(),
            "not taken (sick)",
            Outcome::Failed,
        ),
        (
            404,
            Some("NotFoundException"),
            "Configuration set does not exist",
            Vec::new(),
            "not taken (sick)",
            Outcome::Failed,
        ),
        (
            401,
            None,
            "Unauthorized",
            Vec::new(),
            "not taken (sick)",
            Outcome::Failed,
        ),
        (
            403,
            Some("UnrecognizedClientException"),
            "The security token included in the request is invalid.",
            Vec::new(),
            "not taken (sick)",
            Outcome::Failed,
        ),
        (
            400,
            Some("BadRequestException"),
            "Invalid input",
            Vec::new(),
            "not taken (alarm)",
            Outcome::Failed,
        ),
        (
            408,
            None,
            "Request Timeout",
            Vec::new(),
            "not taken (alarm)",
            Outcome::Failed,
        ),
        (
            503,
            None,
            "Service Unavailable",
            Vec::new(),
            "not taken (sick)",
            Outcome::Failed,
        ),
        (
            500,
            Some("InternalFailure"),
            "Internal failure",
            Vec::new(),
            "uncertain",
            Outcome::Failed,
        ),
        (
            502,
            None,
            "Bad Gateway",
            Vec::new(),
            "uncertain",
            Outcome::Failed,
        ),
        // A gateway that ran out of time may have handed the request on.
        (
            504,
            None,
            "Gateway Timeout",
            Vec::new(),
            "uncertain",
            Outcome::Failed,
        ),
    ];
    for (status, kind, text, mut headers, expected, outcome) in rows {
        if let Some(kind) = kind {
            headers.push((
                "x-amzn-ErrorType",
                format!("{kind}:http://internal.amazon.com/coral/"),
            ));
        }
        let api = Api::start(Answer::Respond(status, headers, json(text))).await;
        let refusal = ses(config(api.addr))
            .deliver(&message(), &Open)
            .await
            .expect_err("refused");
        assert_eq!(
            class(&refusal),
            expected,
            "{status} {kind:?} {text}: {}",
            refusal.error()
        );
        assert_eq!(
            refusal.outcome(Duration::from_secs(900)),
            outcome,
            "{status} {kind:?} {text}"
        );
        api.only_request();
    }
}

#[tokio::test]
async fn a_200_is_taken_even_when_its_body_does_not_read() {
    for answer in [
        Answer::Respond(200, Vec::new(), "<html>ok</html>".to_string()),
        Answer::Respond(200, Vec::new(), String::new()),
        Answer::Cut(200, Vec::new()),
    ] {
        let api = Api::start(answer).await;
        let delivered = ses(config(api.addr))
            .deliver(&message(), &Open)
            .await
            .expect("SES took it");
        assert_eq!(delivered.provider_id, None);
    }
}

#[tokio::test]
async fn an_error_whose_body_does_not_read_goes_by_its_status_and_type() {
    for (status, headers, expected) in [
        (429, Vec::new(), "asked to wait"),
        (503, Vec::new(), "not taken (sick)"),
        (403, Vec::new(), "not taken (sick)"),
        (
            400,
            vec![(
                "x-amzn-ErrorType",
                "MessageRejected:http://internal".to_string(),
            )],
            "message refused",
        ),
        (500, Vec::new(), "uncertain"),
    ] {
        let api = Api::start(Answer::Cut(status, headers)).await;
        let refusal = ses(config(api.addr))
            .deliver(&message(), &Open)
            .await
            .expect_err("refused");
        assert_eq!(class(&refusal), expected, "{status}: {}", refusal.error());
    }
}

#[tokio::test]
async fn no_answer_after_the_request_is_uncertain() {
    for answer in [Answer::Hang, Answer::Close] {
        let api = Api::start(answer).await;
        let started = std::time::Instant::now();
        let refusal = ses(config(api.addr))
            .deliver(&message(), &Open)
            .await
            .expect_err("no answer");
        assert_eq!(class(&refusal), "uncertain", "{}", refusal.error());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        api.only_request();
    }
}

#[tokio::test]
async fn a_refused_connection_is_not_taken() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let refusal = ses(config(addr))
        .deliver(&message(), &Open)
        .await
        .expect_err("nobody listens");
    assert_eq!(class(&refusal), "not taken (sick)", "{}", refusal.error());
}

#[tokio::test]
async fn over_40_mb_is_refused_without_a_call() {
    let api = Api::start(Answer::Respond(200, Vec::new(), "{}".to_string())).await;
    let mut message = message();
    message.raw = Arc::new(vec![b'a'; MAX_BYTES + 1]);
    let refusal = ses(config(api.addr))
        .deliver(&message, &Open)
        .await
        .expect_err("too large");
    assert_eq!(class(&refusal), "too large");
    assert_eq!(refusal.outcome(Duration::from_secs(900)), Outcome::Ok);
    assert!(api.requests().is_empty());
}

#[tokio::test]
async fn without_credentials_nothing_goes() {
    let api = Api::start(Answer::Respond(200, Vec::new(), "{}".to_string())).await;
    let mut driver = ses(config(api.addr));
    driver.credentials = None;
    let refusal = driver
        .deliver(&message(), &Open)
        .await
        .expect_err("no credentials");
    assert_eq!(class(&refusal), "not taken (sick)");
    assert!(
        refusal
            .error()
            .contains("RWFW_TEST_SES_KEY_THAT_IS_NOT_SET"),
        "{}",
        refusal.error()
    );
    assert!(api.requests().is_empty());
}

#[tokio::test]
async fn the_gate_opens_before_the_request_and_a_closed_one_sends_nothing() {
    let api = Api::start(Answer::Respond(200, Vec::new(), "{}".to_string())).await;
    let requests = api.requests.clone();
    let seen = Arc::new(Mutex::new(None));
    let kept = seen.clone();
    let gate = Probe(move || {
        *kept.lock().unwrap() = Some(requests.lock().unwrap().len());
        true
    });
    ses(config(api.addr))
        .deliver(&message(), &gate)
        .await
        .expect("sent");
    assert_eq!(*seen.lock().unwrap(), Some(0), "no request before the gate");
    api.only_request();

    let api = Api::start(Answer::Respond(200, Vec::new(), "{}".to_string())).await;
    let refusal = ses(config(api.addr))
        .deliver(&message(), &Probe(|| false))
        .await
        .expect_err("fenced");
    assert_eq!(refusal, Refusal::Fenced);
    assert!(api.requests().is_empty());
}
