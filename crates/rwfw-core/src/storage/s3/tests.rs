//! The S3 driver against the stub (`stub.rs`), which checks every signature on its own.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use futures_util::StreamExt;
use sea_orm::DatabaseConnection;

use super::sign::{Address, query_value};
use super::stub::Stub;
use super::{MAX_PARTS, S3};
use crate::clock::Clock;
use crate::storage::config::{DiskConfig, S3Config, StorageConfig};
use crate::storage::driver::{Driver, Write};
use crate::storage::pending::Table;
use crate::storage::read::{ByteRange, ByteStream};
use crate::storage::{Put, Serve, Shared, Storage, StorageError};

const KEY_ID: &str = "AKIDSTUBEXAMPLE";
const SECRET: &str = "stub/secret/EXAMPLEKEY";
const BUCKET: &str = "media";
const REGION: &str = "us-east-1";
const MIB: usize = 1024 * 1024;

fn config(stub: &Stub) -> S3Config {
    S3Config {
        bucket: BUCKET.to_string(),
        region: REGION.to_string(),
        endpoint: Some(stub.endpoint()),
        public_endpoint: None,
        path_style: true,
        access_key_id_env: "RWFW_TEST_S3_KEY_THAT_IS_NOT_SET".to_string(),
        secret_access_key_env: "RWFW_TEST_S3_SECRET_THAT_IS_NOT_SET".to_string(),
        direct_upload: false,
        public_url: None,
        timeout_secs: 5,
        part_mb: 5,
    }
}

fn driver(config: &S3Config) -> S3 {
    S3::new(
        config,
        KEY_ID,
        SECRET,
        Arc::new(tokio::sync::Semaphore::new(64)),
        64,
    )
    .expect("the driver")
}

async fn start() -> (Stub, S3) {
    let stub = Stub::start(BUCKET, KEY_ID, SECRET, REGION).await;
    let s3 = driver(&config(&stub));
    (stub, s3)
}

fn write(content_type: &str, attachment: bool, exclusive: bool) -> Write {
    Write {
        content_type: content_type.to_string(),
        attachment,
        exclusive,
        note: None,
    }
}

/// `size` bytes in chunks of `chunk`, each byte its index modulo 251.
fn body(size: usize, chunk: usize) -> (Vec<u8>, ByteStream) {
    let bytes: Vec<u8> = (0..size).map(|index| (index % 251) as u8).collect();
    let chunks: Vec<Result<Bytes, StorageError>> = bytes
        .chunks(chunk.max(1))
        .map(|piece| Ok(Bytes::copy_from_slice(piece)))
        .collect();
    (bytes, futures_util::stream::iter(chunks).boxed())
}

async fn read_all(stream: ByteStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut stream = stream;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.expect("a chunk"));
    }
    bytes
}

fn methods(stub: &Stub) -> Vec<String> {
    stub.requests()
        .iter()
        .map(|seen| {
            let query = seen.query.split('&').next().unwrap_or_default();
            let query = query.split('=').next().unwrap_or_default();
            format!("{} {query}", seen.method).trim().to_string()
        })
        .collect()
}

fn assert_no_checksum_header(stub: &Stub) {
    for seen in stub.requests() {
        for (name, _) in &seen.headers {
            let name = name.to_ascii_lowercase();
            assert!(
                !name.starts_with("x-amz-checksum")
                    && name != "x-amz-sdk-checksum-algorithm"
                    && name != "content-md5",
                "{name} on {} {}",
                seen.method,
                seen.path
            );
        }
    }
}

#[tokio::test]
async fn a_body_below_a_part_is_one_put_object() {
    let (stub, s3) = start().await;
    let (bytes, stream) = body(1000, 100);
    s3.create("docs/a.csv", stream, &write("text/csv", true, false))
        .await
        .unwrap();
    let object = stub.object("docs/a.csv").expect("stored");
    assert_eq!(object.bytes.as_slice(), bytes.as_slice());
    assert_eq!(object.content_type, "text/csv");
    assert_eq!(object.content_disposition.as_deref(), Some("attachment"));
    assert_eq!(methods(&stub), ["PUT"]);
    let put = &stub.requests()[0];
    assert_eq!(put.path, "/media/docs/a.csv");
    assert!(
        !put.headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("if-none-match"))
    );
    assert_no_checksum_header(&stub);
    // An inline type is stored without the disposition.
    let (_, stream) = body(10, 10);
    s3.create("img/a.png", stream, &write("image/png", false, false))
        .await
        .unwrap();
    assert_eq!(stub.object("img/a.png").unwrap().content_disposition, None);
    // The empty body too.
    s3.create(
        "docs/empty.csv",
        body(0, 1).1,
        &write("text/csv", true, false),
    )
    .await
    .unwrap();
    assert!(stub.object("docs/empty.csv").unwrap().bytes.is_empty());
}

#[tokio::test]
async fn a_body_above_a_part_is_a_multipart_upload() {
    let (stub, s3) = start().await;
    let (bytes, stream) = body(11 * MIB + 123, 64 * 1024);
    s3.create(
        "big/a.bin",
        stream,
        &write("application/octet-stream", true, false),
    )
    .await
    .unwrap();
    assert_eq!(
        stub.object("big/a.bin").expect("stored").bytes.as_slice(),
        bytes.as_slice()
    );
    assert_eq!(
        methods(&stub),
        [
            "POST uploads",
            "PUT partNumber",
            "PUT partNumber",
            "PUT partNumber",
            "POST uploadId"
        ]
    );
    assert!(stub.uploads().is_empty());
    assert_no_checksum_header(&stub);
    // One chunk larger than the part is cut without trouble.
    let (bytes, stream) = body(7 * MIB, 7 * MIB);
    s3.create(
        "big/b.bin",
        stream,
        &write("application/octet-stream", true, false),
    )
    .await
    .unwrap();
    assert_eq!(
        stub.object("big/b.bin").unwrap().bytes.as_slice(),
        bytes.as_slice()
    );
}

#[tokio::test]
async fn put_at_sends_if_none_match_and_a_taken_key_is_exists() {
    let (stub, s3) = start().await;
    stub.seed("docs/taken.csv", b"old", "text/csv");
    let error = s3
        .create(
            "docs/taken.csv",
            body(10, 10).1,
            &write("text/csv", true, true),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Exists(_)), "{error}");
    assert_eq!(
        stub.object("docs/taken.csv").unwrap().bytes.as_slice(),
        b"old"
    );
    // Multipart: the `Complete` refuses, and the upload is aborted.
    stub.seed("big/taken.bin", b"old", "application/octet-stream");
    let error = s3
        .create(
            "big/taken.bin",
            body(6 * MIB, MIB).1,
            &write("application/octet-stream", true, true),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::Exists(_)), "{error}");
    assert!(stub.uploads().is_empty());
    assert_eq!(
        stub.object("big/taken.bin").unwrap().bytes.as_slice(),
        b"old"
    );
    // A free key goes.
    s3.create(
        "docs/free.csv",
        body(10, 10).1,
        &write("text/csv", true, true),
    )
    .await
    .unwrap();
    let put = stub.requests().last().cloned().unwrap();
    assert!(
        put.headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("if-none-match") && value == "*")
    );
}

#[tokio::test]
async fn the_complete_answers() {
    let (stub, s3) = start().await;
    let big = || body(6 * MIB, MIB);
    // A 200 with an <Error> is a failure, and the upload is aborted.
    stub.complete_error_once();
    let error = s3
        .create(
            "big/a.bin",
            big().1,
            &write("application/octet-stream", true, false),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, StorageError::Provider { status: 200, code, .. } if code == "InternalError"),
        "{error}"
    );
    assert!(stub.object("big/a.bin").is_none());
    assert!(stub.uploads().is_empty());
    // Spaces before the XML.
    stub.complete_whitespace_once();
    s3.create(
        "big/b.bin",
        big().1,
        &write("application/octet-stream", true, false),
    )
    .await
    .unwrap();
    assert!(stub.object("big/b.bin").is_some());
    // Done, but the answer lost: the retry finds no upload, and the HEAD says it was done.
    stub.complete_lost_once();
    let (bytes, stream) = big();
    s3.create(
        "big/c.bin",
        stream,
        &write("application/octet-stream", true, false),
    )
    .await
    .unwrap();
    assert_eq!(
        stub.object("big/c.bin").unwrap().bytes.as_slice(),
        bytes.as_slice()
    );
}

#[tokio::test]
async fn a_failure_midway_aborts_the_upload() {
    let (stub, s3) = start().await;
    let first: Vec<Result<Bytes, StorageError>> = vec![
        Ok(Bytes::from(vec![1u8; 6 * MIB])),
        Err(StorageError::TooLarge {
            max: 6 * MIB as u64,
        }),
    ];
    let error = s3
        .create(
            "big/a.bin",
            futures_util::stream::iter(first).boxed(),
            &write("application/octet-stream", true, false),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::TooLarge { .. }), "{error}");
    assert!(stub.uploads().is_empty());
    assert!(stub.object("big/a.bin").is_none());
    assert!(methods(&stub).contains(&"DELETE uploadId".to_string()));
}

#[tokio::test]
async fn reading_heading_listing_deleting() {
    let (stub, s3) = start().await;
    stub.seed("docs/a.csv", b"0123456789", "text/csv");
    let metadata = s3.head("docs/a.csv").await.unwrap().expect("there");
    assert_eq!(metadata.size, 10);
    assert_eq!(metadata.content_type, "text/csv");
    assert!(!metadata.etag.is_empty() && !metadata.etag.contains('"'));
    assert_eq!(s3.head("docs/none.csv").await.unwrap(), None);

    let object = s3.get("docs/a.csv", None).await.unwrap();
    assert_eq!(object.range(), None);
    assert_eq!(read_all(object.into_stream()).await, b"0123456789");
    let object = s3
        .get("docs/a.csv", Some(ByteRange::FromTo(2, 5)))
        .await
        .unwrap();
    assert_eq!(object.range(), Some(2..6));
    assert_eq!(object.metadata().size, 10);
    assert_eq!(read_all(object.into_stream()).await, b"2345");
    let object = s3
        .get("docs/a.csv", Some(ByteRange::Last(3)))
        .await
        .unwrap();
    assert_eq!(read_all(object.into_stream()).await, b"789");
    let error = s3.get("docs/none.csv", None).await.err().unwrap();
    assert!(matches!(error, StorageError::NotFound(_)), "{error}");

    for key in ["docs/b.csv", "docs/c.csv", "other/d.csv"] {
        stub.seed(key, b"x", "text/csv");
    }
    let page = s3.list("docs/", None, 2).await.unwrap();
    let keys: Vec<_> = page
        .entries
        .iter()
        .map(|entry| entry.key.as_str())
        .collect();
    assert_eq!(keys, ["docs/a.csv", "docs/b.csv"]);
    assert_eq!(page.next.as_deref(), Some("docs/b.csv"));
    let rest = s3.list("docs/", page.next.as_deref(), 2).await.unwrap();
    let keys: Vec<_> = rest
        .entries
        .iter()
        .map(|entry| entry.key.as_str())
        .collect();
    assert_eq!(keys, ["docs/c.csv"]);
    assert_eq!(rest.next, None);

    assert!(s3.delete("docs/a.csv").await.unwrap());
    assert!(stub.object("docs/a.csv").is_none());
    s3.delete("docs/a.csv").await.unwrap();
}

#[tokio::test]
async fn abort_uploads_with_and_without_the_id() {
    let (stub, s3) = start().await;
    let w = write("application/octet-stream", true, false);
    let first = s3.create_upload("big/a.bin", &w).await.unwrap();
    s3.create_upload("big/a.bin", &w).await.unwrap();
    s3.create_upload("big/a.bin.other", &w).await.unwrap();
    assert_eq!(stub.uploads().len(), 3);
    s3.abort_uploads("big/a.bin", Some(&first)).await.unwrap();
    assert_eq!(stub.uploads().len(), 2);
    // Aborted already: done.
    s3.abort_uploads("big/a.bin", Some(&first)).await.unwrap();
    // Without the id, every upload of the key, and only of it.
    s3.abort_uploads("big/a.bin", None).await.unwrap();
    let left: Vec<_> = stub.uploads().into_iter().map(|(key, _)| key).collect();
    assert_eq!(left, ["big/a.bin.other"]);
}

#[tokio::test]
async fn the_retries() {
    let (stub, s3) = start().await;
    stub.seed("docs/a.csv", b"x", "text/csv");
    // Two 503s, then the answer.
    stub.fail_next(2, 503);
    assert!(s3.head("docs/a.csv").await.unwrap().is_some());
    assert_eq!(stub.requests().len(), 3);
    // Three 500s: the third is the error.
    stub.fail_next(3, 500);
    let error = s3.delete("docs/a.csv").await.unwrap_err();
    assert!(
        matches!(&error, StorageError::Provider { status: 500, .. }),
        "{error}"
    );
    assert_eq!(stub.requests().len(), 6);
    // A 429 is tried again; a 403 is not.
    stub.fail_next(1, 429);
    s3.create("docs/b.csv", body(5, 5).1, &write("text/csv", true, false))
        .await
        .unwrap();
    assert_eq!(stub.requests().len(), 8);
    stub.fail_next(1, 403);
    s3.head("docs/b.csv").await.unwrap_err();
    assert_eq!(stub.requests().len(), 9);
    // The `Create` is not tried again.
    stub.fail_next(1, 500);
    s3.create_upload("big/a.bin", &write("application/octet-stream", true, false))
        .await
        .unwrap_err();
    assert_eq!(stub.requests().len(), 10);
}

#[tokio::test]
async fn a_hanging_provider_times_out_without_the_url_in_the_error() {
    let stub = Stub::start(BUCKET, KEY_ID, SECRET, REGION).await;
    let s3 = driver(&S3Config {
        timeout_secs: 1,
        ..config(&stub)
    });
    stub.hang_next();
    let started = std::time::Instant::now();
    let error = s3
        .create("docs/a.csv", body(5, 5).1, &write("text/csv", true, false))
        .await;
    // The hung try times out; the retry goes through.
    assert!(error.is_ok(), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    for _ in 0..3 {
        stub.hang_next();
    }
    let error = s3.head("docs/a.csv").await.unwrap_err();
    let text = error.to_string();
    assert!(
        matches!(&error, StorageError::Provider { status: 0, code, .. } if code == "Timeout"),
        "{text}"
    );
    assert!(
        !text.contains("127.0.0.1") && !text.contains("media"),
        "{text}"
    );
}

#[tokio::test]
async fn the_presigned_get_is_signed_for_its_host() {
    let (stub, s3) = start().await;
    stub.seed(
        "docs/a b.csv".replace(' ', "_").as_str(),
        b"hello",
        "text/csv",
    );
    let at = SystemTime::now() - Duration::from_secs(60);
    let url = s3
        .presigned_get(
            "docs/a_b.csv",
            "text/csv",
            Some("attachment; filename=\"a b.csv\"; filename*=UTF-8''a%20b.csv"),
            at,
            Duration::from_secs(3600),
        )
        .unwrap();
    assert!(
        url.starts_with(&format!("{}/media/docs/a_b.csv?", stub.endpoint())),
        "{url}"
    );
    assert!(url.contains("X-Amz-Expires=3600"), "{url}");
    assert!(url.contains("%20") && !url.contains('+'), "{url}");
    let response = reqwest::get(&url).await.unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    // With the public endpoint, the URL carries its host and is signed with it.
    let public = driver(&S3Config {
        public_endpoint: Some(format!("http://localhost:{}", stub.port())),
        ..config(&stub)
    });
    let url = public
        .presigned_get(
            "docs/a_b.csv",
            "text/csv",
            None,
            at,
            Duration::from_secs(3600),
        )
        .unwrap();
    assert!(
        url.starts_with(&format!("http://localhost:{}/media/", stub.port())),
        "{url}"
    );
    assert_eq!(reqwest::get(&url).await.unwrap().status(), 200);
    let elsewhere = url.replace("localhost", "127.0.0.1");
    assert_eq!(reqwest::get(&elsewhere).await.unwrap().status(), 403);
    // Expired.
    let old = SystemTime::now() - Duration::from_secs(7200);
    let url = s3
        .presigned_get(
            "docs/a_b.csv",
            "text/csv",
            None,
            old,
            Duration::from_secs(3600),
        )
        .unwrap();
    assert_eq!(reqwest::get(&url).await.unwrap().status(), 403);
}

#[test]
fn the_addresses() {
    let aws = Address::new(None, "media", "eu-west-1", false).unwrap();
    assert_eq!(
        aws.object("a/b.png"),
        "https://media.s3.eu-west-1.amazonaws.com/a/b.png"
    );
    assert_eq!(aws.bucket(), "https://media.s3.eu-west-1.amazonaws.com/");
    let aws_path = Address::new(None, "my.media", "eu-west-1", true).unwrap();
    assert_eq!(
        aws_path.object("a/b.png"),
        "https://s3.eu-west-1.amazonaws.com/my.media/a/b.png"
    );
    let minio = Address::new(Some("http://127.0.0.1:9000/"), "media", "us-east-1", true).unwrap();
    assert_eq!(minio.object("a.png"), "http://127.0.0.1:9000/media/a.png");
    assert_eq!(minio.bucket(), "http://127.0.0.1:9000/media/");
    let virtual_host =
        Address::new(Some("https://s3.example.com:8443"), "media", "auto", false).unwrap();
    assert_eq!(
        virtual_host.object("a.png"),
        "https://media.s3.example.com:8443/a.png"
    );
}

#[test]
fn the_query_has_no_plus() {
    assert_eq!(query_value("a b+c/d"), "a%20b%2Bc%2Fd");
    assert_eq!(query_value("A-z_0.9~"), "A-z_0.9~");
}

#[tokio::test]
async fn the_largest_object_is_ten_thousand_parts() {
    let (_stub, s3) = start().await;
    assert_eq!(s3.max_object(), Some(5 * MIB as u64 * MAX_PARTS));
}

// --- through `Storage`, with a database -----------------------------------------------------

async fn migrated() -> DatabaseConnection {
    let db = crate::db::connect_url_with("sqlite::memory:", None)
        .await
        .unwrap();
    crate::migration::run_pending_migrations(&db, &[])
        .await
        .unwrap();
    db
}

async fn storage(stub: &Stub, clock: Clock) -> (Storage, DatabaseConnection) {
    let db = migrated().await;
    let s3 = config(stub);
    let config = StorageConfig {
        default: "media".to_string(),
        disks: BTreeMap::from([("media".to_string(), DiskConfig::S3(s3.clone()))]),
        pending_hours: 24,
        ticket_minutes: 15,
        url_minutes: 60,
        max_file_mb: 64,
        form_max_mb: 50,
        upload_memory_mb: 64,
        read_idle_secs: 30,
        open_tickets_per_user: 50,
    };
    let driver: Arc<dyn Driver> = Arc::new(driver(&s3));
    let storage = Storage::new(Shared {
        config,
        disks: BTreeMap::from([("media".to_string(), driver)]),
        memories: BTreeMap::new(),
        table: Table::new(db.clone(), clock),
        key: [7; 32],
        app_url: None,
        public_urls: BTreeMap::new(),
        no_direct_upload: Default::default(),
        table_seen: AtomicBool::new(true),
        last_errors: Mutex::new(BTreeMap::new()),
    });
    (storage, db)
}

#[tokio::test]
async fn put_claim_url_and_respond_on_s3() {
    let stub = Stub::start(BUCKET, KEY_ID, SECRET, REGION).await;
    let (storage, db) = storage(&stub, Clock::default()).await;
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRpixels".as_slice();
    let file = storage
        .put(Put::new("covers", png).content_type("image/png"))
        .await
        .unwrap()
        .claim_in(&db)
        .await
        .unwrap();
    let object = stub.object(file.key()).expect("stored");
    assert_eq!(object.content_type, "image/png");
    assert_eq!(object.content_disposition, None);

    let url = storage.url(&file.locator(), Serve::inline()).unwrap();
    assert!(url.contains("response-content-type=image%2Fpng"), "{url}");
    assert!(url.contains("response-content-disposition=inline"), "{url}");
    // The same URL through the half window.
    assert_eq!(storage.url(&file.locator(), Serve::inline()).unwrap(), url);
    let response = reqwest::get(&url).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.bytes().await.unwrap().as_ref(), png);

    let mut headers = axum::http::HeaderMap::new();
    headers.insert("range", "bytes=0-3".parse().unwrap());
    let response = storage
        .respond(file.key(), Serve::default(), &headers)
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(
        response.headers()["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    let bytes = axum::body::to_bytes(response.into_body(), 100)
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), &png[..4]);
}

#[tokio::test]
async fn a_process_that_dies_midway_leaves_the_upload_id_for_the_maintenance() {
    let stub = Stub::start(BUCKET, KEY_ID, SECRET, REGION).await;
    let clock = Clock::controlled();
    let (storage, _db) = storage(&stub, clock.clone()).await;
    // A body that sends a part and a half, then never ends: the put is dropped there.
    let first = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(vec![
        1u8;
        7 * MIB
    ]))]);
    let stream = first.chain(futures_util::stream::pending());
    let put = storage.put(Put::at("big/a.bin", crate::storage::Body::stream(stream)));
    let waited = tokio::time::timeout(Duration::from_secs(3), put).await;
    assert!(waited.is_err(), "the put waits for the rest of the body");
    // The future is gone, as with a process that died: the row has the id.
    let rows = storage.shared().unwrap().table.all().await.unwrap();
    assert_eq!(rows.len(), 1);
    let upload_id = rows[0].upload_id.clone().expect("the id was noted");
    assert_eq!(stub.uploads(), [("big/a.bin".to_string(), upload_id)]);
    // After it expires, the maintenance aborts the upload and drops the row.
    clock.travel(chrono::TimeDelta::hours(25));
    crate::storage::maintain::maintain(&storage).await;
    assert!(stub.uploads().is_empty());
    assert!(
        storage
            .shared()
            .unwrap()
            .table
            .all()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_limit_above_ten_thousand_parts_is_refused_before_anything() {
    let stub = Stub::start(BUCKET, KEY_ID, SECRET, REGION).await;
    let (storage, _db) = storage(&stub, Clock::default()).await;
    let error = storage
        .put(Put::new("big", b"x".as_slice()).max_bytes(5 * MIB as u64 * MAX_PARTS + 1))
        .await
        .unwrap_err();
    assert!(matches!(error, StorageError::TooLarge { .. }), "{error}");
    assert!(stub.requests().is_empty());
}

#[tokio::test]
async fn storage_check_against_the_stub() {
    let (stub, s3) = start().await;
    let disk = DiskConfig::S3(config(&stub));
    let steps = crate::storage::admin::probe(&s3, &disk, None)
        .await
        .unwrap();
    assert_eq!(steps, ["bucket ok", "write ok", "read ok", "delete ok"]);
    assert!(stub.keys().is_empty());
    // A bucket that is not there shows here.
    let other = driver(&S3Config {
        bucket: "elsewhere".to_string(),
        ..config(&stub)
    });
    let error = crate::storage::admin::probe(&other, &disk, None)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("NoSuchBucket"), "{error:#}");
    // `direct_upload` without app.url cannot check the CORS.
    let direct = DiskConfig::S3(S3Config {
        direct_upload: true,
        ..config(&stub)
    });
    let error = crate::storage::admin::probe(&s3, &direct, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("app.url"), "{error}");
}

#[tokio::test]
async fn a_ticket_on_s3_is_a_presigned_put_that_works_once() {
    use crate::scope::Scope;
    use crate::storage::{DirectUpload, TicketRequest};

    let stub = Stub::start(BUCKET, KEY_ID, SECRET, REGION).await;
    let (storage, db) = storage(&stub, Clock::default()).await;
    let png: &'static [u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRpixels";
    let scope = Scope::new().user("7");
    let request = TicketRequest {
        filename: "capa.png".to_string(),
        content_type: "image/png".to_string(),
        byte_size: png.len() as u64,
    };
    let ticket = storage
        .direct_upload(
            &scope,
            DirectUpload::new("covers", &request).content_types(["image/*"]),
        )
        .await
        .unwrap();
    assert!(ticket.url.contains("X-Amz-Signature="), "{}", ticket.url);
    assert!(ticket.url.contains("/covers/"), "{}", ticket.url);
    assert_eq!(ticket.method, "PUT");
    assert_eq!(
        ticket.headers,
        BTreeMap::from([
            ("content-type".to_string(), "image/png".to_string()),
            ("if-none-match".to_string(), "*".to_string()),
        ])
    );
    let http = reqwest::Client::new();
    let send = |body: &'static [u8]| {
        let mut request = http.put(&ticket.url).body(body);
        for (name, value) in &ticket.headers {
            request = request.header(name, value);
        }
        request.send()
    };
    // The size is signed: another one breaks the signature.
    assert_eq!(send(&png[..5]).await.unwrap().status(), 403);
    assert_eq!(send(png).await.unwrap().status(), 200);
    // The same URL does not replace what was sent.
    assert_eq!(send(png).await.unwrap().status(), 412);

    let pending = storage.confirm(&scope, &ticket.token).await.unwrap();
    assert_eq!(pending.size(), png.len() as u64);
    assert_eq!(pending.content_type(), "image/png");
    assert_eq!(pending.sha256(), None);
    let file = pending.claim_in(&db).await.unwrap();
    assert_eq!(stub.object(file.key()).unwrap().bytes.as_slice(), png);
    assert!(
        storage
            .shared()
            .unwrap()
            .table
            .all()
            .await
            .unwrap()
            .is_empty()
    );

    // A type served as a download is written with `attachment`.
    let request = TicketRequest {
        filename: "dados.csv".to_string(),
        content_type: String::new(),
        byte_size: 4,
    };
    let ticket = storage
        .direct_upload(&scope, DirectUpload::new("data", &request))
        .await
        .unwrap();
    assert_eq!(ticket.headers["content-type"], "text/csv");
    assert_eq!(ticket.headers["content-disposition"], "attachment");
    assert_eq!(send_with(&ticket, b"a,b\n").await, 200);
    let pending = storage.confirm(&scope, &ticket.token).await.unwrap();
    let object = stub.object(pending.key()).unwrap();
    assert_eq!(object.content_disposition.as_deref(), Some("attachment"));
}

async fn send_with(ticket: &crate::storage::UploadTicket, body: &'static [u8]) -> u16 {
    let mut request = reqwest::Client::new().put(&ticket.url).body(body);
    for (name, value) in &ticket.headers {
        request = request.header(name, value);
    }
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn confirm_on_s3_checks_the_size_and_the_bytes() {
    use crate::scope::Scope;
    use crate::storage::{DirectUpload, TicketRequest};

    let stub = Stub::start(BUCKET, KEY_ID, SECRET, REGION).await;
    let (storage, _db) = storage(&stub, Clock::default()).await;
    let scope = Scope::new().user("7");
    let request = TicketRequest {
        filename: "capa.png".to_string(),
        content_type: "image/png".to_string(),
        byte_size: 8,
    };
    let ticket = storage
        .direct_upload(&scope, DirectUpload::new("covers", &request))
        .await
        .unwrap();
    let key = ticket.url.split('?').next().unwrap();
    let key = &key[key.find("/covers/").unwrap() + 1..];
    // Nothing sent yet.
    assert!(matches!(
        storage.confirm(&scope, &ticket.token).await,
        Err(StorageError::UploadMissing)
    ));
    // Bytes that are not a PNG: refused and deleted; the row stays for another try.
    assert_eq!(send_with(&ticket, b"not png!").await, 200);
    assert!(matches!(
        storage.confirm(&scope, &ticket.token).await,
        Err(StorageError::TypeMismatch(_))
    ));
    assert!(stub.object(key).is_none());
    assert_eq!(
        storage.shared().unwrap().table.all().await.unwrap().len(),
        1
    );
    // Another size than the ticket's, written behind its back.
    stub.seed(key, b"\x89PNG\r\n\x1a\n and more", "image/png");
    assert!(matches!(
        storage.confirm(&scope, &ticket.token).await,
        Err(StorageError::UploadMismatch)
    ));
    assert!(stub.object(key).is_none());
}
