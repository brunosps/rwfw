//! R19 and R20: the app's binary under `rwfw_core::process::run`: its arguments, SIGTERM with a
//! long job, the refusal of a second app's worker on the same database, the scheduler of
//! the roles, and a job in steps whose worker is killed. Each test runs the real
//! binary on a SQLite file of its own; the test enqueues as a `web` instance would.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

use mod_demo::batch::Stepped;
use mod_demo::export::ExportDemo;
use rwfw_core::app::App;
use rwfw_core::config::AppConfig;
use rwfw_core::sql::sql;

const BIN: &str = env!("CARGO_BIN_EXE_rwfw-app");

/// A folder and a database of the test's own, migrated by the binary.
struct Place {
    dir: PathBuf,
    url: String,
}

impl Place {
    fn new(name: &str) -> Place {
        let dir = std::env::temp_dir().join(format!("rwfw-process-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite://{}?mode=rwc", dir.join("app.db").display());
        let place = Place { dir, url };
        let migrated = place.command(&["__rwfw", "migrate"]).output().unwrap();
        assert!(migrated.status.success(), "{}", text(&migrated));
        place
    }

    /// The binary, in the folder (no config files there), with the database from the env.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command
            .args(args)
            .current_dir(&self.dir)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("RWFW__DATABASE__URL", &self.url)
            .env("RWFW__LOGGING__LEVEL", "info")
            .env("RWFW__LOGGING__FORMAT", "compact")
            .env("RWFW__JOBS__SHUTDOWN_SECS", "2")
            // The app has a Mailable: outside the declared development it boots with a
            // transport and its URL. The log keeps the mails off the network.
            .env("RWFW__MAIL__TRANSPORTS__LOG__DRIVER", "log")
            .env("RWFW__APP__URL", "http://localhost:8080")
            .env("NO_COLOR", "1");
        command
    }

    fn spawn(&self, args: &[&str], log: &str, envs: &[(&str, &str)]) -> Child {
        let file = std::fs::File::create(self.dir.join(log)).unwrap();
        let mut command = self.command(args);
        command
            .envs(envs.iter().copied())
            .stdout(file.try_clone().unwrap())
            .stderr(file);
        command.spawn().unwrap()
    }

    fn log(&self, log: &str) -> String {
        std::fs::read_to_string(self.dir.join(log)).unwrap_or_default()
    }

    /// The app in this process, as a `web` instance on the same database.
    async fn web(&self) -> App {
        let config = AppConfig::for_test(&self.url)
            .unwrap()
            .with_override("role", "web")
            .unwrap();
        rwfw_app::build_app(config).await.unwrap()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn terminate(child: &Child) {
    let status = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

/// The waits count their looks, and not the clock: a machine that stops the test and its
/// children for a minute to cool down takes one look from them, and not the whole wait.
const LOOK: Duration = Duration::from_millis(50);

fn looks(within: Duration) -> u128 {
    within.as_millis() / LOOK.as_millis()
}

/// Wait for the child to exit, up to `within`; its exit code.
fn exit_within(child: &mut Child, within: Duration) -> Option<i32> {
    for _ in 0..=looks(within) {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        std::thread::sleep(LOOK);
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

async fn until(what: &str, mut check: impl AsyncFnMut() -> bool) {
    for _ in 0..=looks(Duration::from_secs(30)) {
        if check().await {
            return;
        }
        tokio::time::sleep(LOOK).await;
    }
    panic!("waited 30 s for {what}");
}

async fn job_row(app: &App) -> Option<(String, i32, i32)> {
    let row = sql!("SELECT state, attempt, releases FROM rwfw_jobs WHERE name = 'demo.export'")
        .optional(&app.state().db)
        .await
        .unwrap()?;
    Some((
        row.try_get("", "state").unwrap(),
        row.try_get("", "attempt").unwrap(),
        row.try_get("", "releases").unwrap(),
    ))
}

#[test]
fn an_argument_the_app_does_not_know_is_an_error() {
    let place = Place::new("arguments");
    let output = place.command(&["wroker"]).output().unwrap();
    assert!(!output.status.success());
    assert!(
        text(&output)
            .contains("unknown command `wroker`; use web, worker, all or __rwfw <command>"),
        "{}",
        text(&output)
    );
    let output = place.command(&["worker", "now"]).output().unwrap();
    assert!(!output.status.success());
    assert!(
        text(&output).contains("the role `worker` takes no more arguments (got `now`)"),
        "{}",
        text(&output)
    );
    let output = place
        .command(&[])
        .env("RWFW__ROLE", "wroker")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        text(&output).contains("role `wroker` is not one of web, worker, all"),
        "{}",
        text(&output)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_gives_a_long_job_back_and_exits_zero() {
    let place = Place::new("sigterm");
    let web = place.web().await;
    // 40 s of work: far past the 2 s the shutdown gives.
    web.state()
        .jobs
        .enqueue(ExportDemo {
            rows: 40_000,
            user: None,
            notify: None,
            locale: None,
        })
        .await
        .unwrap();
    let mut worker = place.spawn(&["worker"], "worker.log", &[]);
    until("the job to run", async || {
        job_row(&web)
            .await
            .is_some_and(|(state, ..)| state == "running")
    })
    .await;
    let sent = Instant::now();
    terminate(&worker);
    let code = exit_within(&mut worker, Duration::from_secs(6));
    let log = place.log("worker.log");
    assert_eq!(code, Some(0), "{log}");
    assert!(
        sent.elapsed() < Duration::from_secs(4),
        "{:?}\n{log}",
        sent.elapsed()
    );
    // Back in the queue, without spending its attempt.
    assert_eq!(
        job_row(&web).await,
        Some(("available".to_string(), 0, 1)),
        "{log}"
    );
    assert!(log.contains("shutting down"), "{log}");
}

/// R29: the worker dies with SIGKILL while the job waits between two steps. Another one goes on
/// from the record, and no step runs twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_in_steps_goes_on_in_another_process_and_repeats_no_step() {
    let place = Place::new("steps-kill");
    let web = place.web().await;
    let db = &web.state().db;
    let now = rwfw_core::sql::Sql::now();
    let run: i64 = sql!(
        "INSERT INTO demo_batch_runs (kind, total, created_at) VALUES ('steps', 3, {now}) \
         RETURNING id"
    )
    .one(db)
    .await
    .unwrap()
    .try_get("", "id")
    .unwrap();
    web.state()
        .jobs
        .enqueue(Stepped {
            run,
            wait_ms: 2_000,
        })
        .await
        .unwrap();
    let state = async || -> String {
        sql!("SELECT state FROM rwfw_jobs WHERE name = 'demo.stepped'")
            .one(db)
            .await
            .unwrap()
            .try_get("", "state")
            .unwrap()
    };
    let lines = async || -> Vec<String> {
        sql!("SELECT label FROM demo_batch_log WHERE run = {run} ORDER BY id")
            .all(db)
            .await
            .unwrap()
            .iter()
            .map(|row| row.try_get("", "label").unwrap())
            .collect()
    };

    let mut first = place.spawn(&["worker"], "first.log", &[]);
    until("the job to sleep", async || state().await == "scheduled").await;
    // SIGKILL: nothing of the first process is left to finish the job.
    first.kill().unwrap();
    first.wait().unwrap();
    assert_eq!(lines().await, ["provision"], "{}", place.log("first.log"));

    let mut second = place.spawn(&["worker"], "second.log", &[]);
    until("the job to complete", async || state().await == "completed").await;
    assert_eq!(
        lines().await,
        ["provision", "mailboxes", "welcome"],
        "{}",
        place.log("second.log")
    );
    terminate(&second);
    assert_eq!(
        exit_within(&mut second, Duration::from_secs(6)),
        Some(0),
        "{}",
        place.log("second.log")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_of_another_app_on_the_same_database_is_refused() {
    let place = Place::new("two-apps");
    let web = place.web().await;
    let mut first = place.spawn(
        &["worker"],
        "first.log",
        &[("RWFW__JOBS__APP_NAME", "shop")],
    );
    until("the first worker to serve its queues", async || {
        sql!("SELECT COUNT(*) AS n FROM rwfw_job_queues WHERE worked_by IS NOT NULL")
            .one(&web.state().db)
            .await
            .unwrap()
            .try_get::<i64>("", "n")
            .unwrap()
            > 0
    })
    .await;
    let mut second = place.spawn(
        &["worker"],
        "second.log",
        &[("RWFW__JOBS__APP_NAME", "blog")],
    );
    let code = exit_within(&mut second, Duration::from_secs(20));
    let log = place.log("second.log");
    assert!(matches!(code, Some(code) if code != 0), "{code:?}\n{log}");
    assert!(log.contains("shop"), "{log}");
    terminate(&first);
    assert_eq!(exit_within(&mut first, Duration::from_secs(6)), Some(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_all_role_serves_http_and_says_its_role() {
    let place = Place::new("health");
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port().to_string()
    };
    let mut all = place.spawn(
        &[],
        "all.log",
        &[
            ("RWFW__SERVER__HOST", "127.0.0.1"),
            ("RWFW__SERVER__PORT", &port),
        ],
    );
    let url = format!("http://127.0.0.1:{port}/health");
    let mut body = serde_json::Value::Null;
    until("the server to answer", async || {
        match reqwest::get(&url).await {
            Ok(response) => {
                body = response.json().await.unwrap();
                true
            }
            Err(_) => false,
        }
    })
    .await;
    assert_eq!(body["role"], "all", "{body}");
    assert_eq!(body["jobs"]["worker"], "running", "{body}");
    // Its scheduler registers the schedule `build_app` declares.
    let web = place.web().await;
    until("the schedule's row", async || {
        sql!("SELECT name FROM rwfw_schedules WHERE name = 'app.prune_sessions'")
            .optional(&web.state().db)
            .await
            .unwrap()
            .is_some()
    })
    .await;
    let body: serde_json::Value = reqwest::get(&url).await.unwrap().json().await.unwrap();
    assert_eq!(body["jobs"]["scheduler"], "running", "{body}");
    // The command reads the rows: it sees the schedule of `build_app`, which `__rwfw` does not
    // build.
    let list = place
        .command(&["__rwfw", "schedule:list"])
        .output()
        .unwrap();
    assert!(
        text(&list).contains("app.prune_sessions  (app.prune_sessions)  every 1h"),
        "{}",
        text(&list)
    );
    terminate(&all);
    assert_eq!(
        exit_within(&mut all, Duration::from_secs(6)),
        Some(0),
        "{}",
        place.log("all.log")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_web_role_runs_no_scheduler() {
    let place = Place::new("web-role");
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port().to_string()
    };
    let mut web = place.spawn(
        &["web"],
        "web.log",
        &[
            ("RWFW__SERVER__HOST", "127.0.0.1"),
            ("RWFW__SERVER__PORT", &port),
        ],
    );
    let url = format!("http://127.0.0.1:{port}/health");
    let mut body = serde_json::Value::Null;
    until("the server to answer", async || {
        match reqwest::get(&url).await {
            Ok(response) => {
                body = response.json().await.unwrap();
                true
            }
            Err(_) => false,
        }
    })
    .await;
    assert_eq!(body["role"], "web", "{body}");
    assert_eq!(body["jobs"]["scheduler"], "off", "{body}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let app = place.web().await;
    let row = sql!("SELECT name FROM rwfw_schedules")
        .optional(&app.state().db)
        .await
        .unwrap();
    assert!(row.is_none(), "{}", place.log("web.log"));
    terminate(&web);
    assert_eq!(
        exit_within(&mut web, Duration::from_secs(6)),
        Some(0),
        "{}",
        place.log("web.log")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_shutdown_leaves_the_presence_in_its_grace() {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let place = Place::new("presence-shutdown");
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port().to_string()
    };
    let mut all = place.spawn(
        &[],
        "all.log",
        &[
            ("RWFW__SERVER__HOST", "127.0.0.1"),
            ("RWFW__SERVER__PORT", &port),
        ],
    );
    let url = format!("http://127.0.0.1:{port}/health");
    until("the server to answer", async || {
        reqwest::get(&url).await.is_ok()
    })
    .await;

    // A device of the demo, by its row: only the hash of its token is stored.
    let web = place.web().await;
    let hash = rwfw_core::auth::token_hash("demo_shutdown");
    let now = rwfw_core::sql::Sql::now();
    sql!(
        "INSERT INTO demo_devices (name, token_hash, created_at) VALUES ('shutdown', {hash}, {now})"
    )
    .execute(&web.state().db)
    .await
    .unwrap();
    let id = sql!("SELECT id FROM demo_devices WHERE token_hash = {hash}")
        .one(&web.state().db)
        .await
        .unwrap()
        .try_get::<i64>("", "id")
        .unwrap();

    let mut request = format!("ws://127.0.0.1:{port}/api/demo/devices/socket")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer demo_shutdown".parse().unwrap());
    let tcp = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::client_async(request, tcp).await.unwrap();
    let Some(Ok(Message::Text(open))) = socket.next().await else {
        panic!("no open frame\n{}", place.log("all.log"));
    };
    let open: serde_json::Value = serde_json::from_str(open.as_str()).unwrap();
    assert_eq!(open["t"], "open", "{open}");

    // The presence actor writes the connection's row shortly after the open.
    let key = format!("device:{id}");
    until("the presence row", async || {
        sql!("SELECT id FROM rwfw_presence WHERE key = {key}")
            .optional(&web.state().db)
            .await
            .unwrap()
            .is_some()
    })
    .await;

    terminate(&all);
    // The server asks the client to come back (`renew`), then closes with 4012.
    let mut stop = None;
    let mut close = None;
    while close.is_none() {
        match tokio::time::timeout(Duration::from_secs(6), socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let frame: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
                if frame["t"] == "stop" {
                    stop = Some(frame);
                }
            }
            Ok(Some(Ok(Message::Close(frame)))) => {
                close = Some(frame.map(|frame| u16::from(frame.code)));
            }
            Ok(Some(Ok(_))) => {}
            other => panic!("the socket ended without a Close: {other:?}"),
        }
    }
    let stop = stop.expect("a stop frame before the Close");
    assert_eq!(stop["reason"], "renew", "{stop}");
    assert_eq!(close, Some(Some(4012)));
    assert_eq!(
        exit_within(&mut all, Duration::from_secs(6)),
        Some(0),
        "{}",
        place.log("all.log")
    );

    // The row stays, closing, for the grace (15 s by default).
    let row = sql!("SELECT closing, expires_at FROM rwfw_presence WHERE key = {key}")
        .one(&web.state().db)
        .await
        .unwrap_or_else(|error| panic!("the row is gone: {error}\n{}", place.log("all.log")));
    let closing = row
        .try_get::<i64>("", "closing")
        .map(|n| n != 0)
        .or_else(|_| row.try_get::<bool>("", "closing"))
        .unwrap();
    assert!(closing, "{}", place.log("all.log"));
    let expires: String = row.try_get("", "expires_at").unwrap();
    let expires = chrono::DateTime::parse_from_rfc3339(&expires).unwrap();
    let left = expires.signed_duration_since(chrono::Utc::now());
    assert!(
        left <= chrono::Duration::seconds(16),
        "expires_at is {left} away"
    );
}

/// The same for the guests' links, which the app would make from two numbers of its log. A short
/// key is still a key here.
#[test]
fn guests_without_a_key_stop_the_boot() {
    let place = Place::new("guests-key");
    let on = ("RWFW__AUTH__GUESTS", "true");
    let mut child = place.spawn(&["web"], "guests.log", &[on]);
    let code = exit_within(&mut child, Duration::from_secs(20));
    let log = place.log("guests.log");
    assert!(code.is_some_and(|code| code != 0), "{code:?}: {log}");
    assert!(log.contains("auth.guests makes the links"), "{log}");
    let commands = place
        .command(&["__rwfw", "migrate"])
        .env(on.0, on.1)
        .output();
    assert!(commands.unwrap().status.success());
    for declared in [
        ("RWFW_SECRET_KEY", "0123456789abcdef"),
        ("RWFW_ENV", "development"),
    ] {
        let mut child = place.spawn(&["web"], "declared.log", &[on, declared]);
        let code = exit_within(&mut child, Duration::from_secs(3));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(code, None, "{declared:?}: {}", place.log("declared.log"));
    }
}

/// Nobody said this machine is `development`, and there is no key: the app does not serve a setup
/// page that cannot encrypt. The commands (the `migrate` of the place) still run.
#[test]
fn two_step_sign_in_without_a_key_stops_the_boot() {
    let place = Place::new("second-factor-key");
    let on = ("RWFW__AUTH__SECOND_FACTOR__ENABLED", "true");
    let serve = |envs: &[(&str, &str)]| {
        let mut child = place.spawn(&["web"], "key.log", envs);
        (
            exit_within(&mut child, Duration::from_secs(20)),
            place.log("key.log"),
        )
    };
    let (code, log) = serve(&[on]);
    assert!(code.is_some_and(|code| code != 0), "{code:?}: {log}");
    assert!(log.contains("auth.second_factor"), "{log}");
    assert!(log.contains("RWFW_ENV=development"), "{log}");
    // A key too short is no key.
    let (code, log) = serve(&[on, ("RWFW_SECRET_KEY", "0123456789abcdef")]);
    assert!(code.is_some_and(|code| code != 0), "{code:?}: {log}");
    assert!(log.contains("auth.second_factor"), "{log}");
    let migrate = place
        .command(&["__rwfw", "migrate"])
        .env(on.0, on.1)
        .output();
    assert!(migrate.unwrap().status.success());
}
