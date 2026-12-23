//! The S3 driver against a real provider (AWS, R2, MinIO, another S3): what the stub cannot
//! answer (docs/specs/r27-storage.md, "O que fica aberto"). The gate runs every check against the
//! stub (`the_contract_holds_against_the_stub`), which proves the checks; against a provider,
//! out of the gate, each test returns at once unless these are set:
//!
//! - `RWFW_S3_TEST_ENDPOINT`: `https://s3.us-east-1.amazonaws.com`,
//!   `https://<account>.r2.cloudflarestorage.com`, or `http://127.0.0.1:9000`;
//! - `RWFW_S3_TEST_BUCKET`: a bucket the credentials can write, read, list and delete in;
//! - `RWFW_S3_TEST_ACCESS_KEY_ID` and `RWFW_S3_TEST_SECRET_ACCESS_KEY`;
//! - `RWFW_S3_TEST_REGION`, `us-east-1` by default (`auto` on R2).
//!
//! Everything goes under `rwfw-contract/<uuid>/` and is deleted at the end, a failed test
//! included:
//!
//! ```text
//! cargo test -p rwfw-core --features testing,sqlite,s3 --lib storage::s3::contract -- --nocapture
//! ```

use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use futures_util::{FutureExt, StreamExt};

use super::S3;
use crate::storage::StorageError;
use crate::storage::config::{DiskConfig, S3Config};
use crate::storage::driver::{Driver, Write};
use crate::storage::read::ByteStream;

const MIB: usize = 1024 * 1024;

/// The provider of the environment, or `None` (and a line saying why) without it.
fn provider() -> Option<(S3Config, String, String)> {
    let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let (Some(endpoint), Some(bucket), Some(key_id), Some(secret)) = (
        var("RWFW_S3_TEST_ENDPOINT"),
        var("RWFW_S3_TEST_BUCKET"),
        var("RWFW_S3_TEST_ACCESS_KEY_ID"),
        var("RWFW_S3_TEST_SECRET_ACCESS_KEY"),
    ) else {
        eprintln!(
            "skipping the S3 contract: set RWFW_S3_TEST_ENDPOINT, RWFW_S3_TEST_BUCKET, \
             RWFW_S3_TEST_ACCESS_KEY_ID and RWFW_S3_TEST_SECRET_ACCESS_KEY"
        );
        return None;
    };
    let config = S3Config {
        bucket,
        region: var("RWFW_S3_TEST_REGION").unwrap_or_else(|| "us-east-1".to_string()),
        endpoint: Some(endpoint),
        public_endpoint: None,
        path_style: true,
        access_key_id_env: "RWFW_S3_TEST_ACCESS_KEY_ID".to_string(),
        secret_access_key_env: "RWFW_S3_TEST_SECRET_ACCESS_KEY".to_string(),
        direct_upload: false,
        public_url: None,
        timeout_secs: 30,
        part_mb: 5,
    };
    Some((config, key_id, secret))
}

fn driver(config: &S3Config, key_id: &str, secret: &str) -> Arc<S3> {
    Arc::new(
        S3::new(
            config,
            key_id,
            secret,
            Arc::new(tokio::sync::Semaphore::new(64)),
            64,
        )
        .expect("the driver"),
    )
}

/// Run `check` against the provider of the environment; nothing without one.
async fn on_provider<F, Fut>(check: F)
where
    F: FnOnce(Arc<S3>, S3Config, String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let Some((config, key_id, secret)) = provider() else {
        return;
    };
    let s3 = driver(&config, &key_id, &secret);
    run(s3, config, check).await;
}

/// Run `check` with a prefix of its own, then delete what is under the prefix, whether it
/// passed or not.
async fn run<F, Fut>(s3: Arc<S3>, config: S3Config, check: F)
where
    F: FnOnce(Arc<S3>, S3Config, String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let prefix = format!("rwfw-contract/{}/", uuid::Uuid::new_v4().simple());
    let outcome = AssertUnwindSafe(check(s3.clone(), config, prefix.clone()))
        .catch_unwind()
        .await;
    let mut after = None;
    loop {
        let listing = s3
            .list(&prefix, after.as_deref(), 1000)
            .await
            .expect("list what the check left");
        for entry in &listing.entries {
            let _ = s3.delete(&entry.key).await;
        }
        match listing.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

fn write(content_type: &str, exclusive: bool) -> Write {
    Write {
        content_type: content_type.to_string(),
        attachment: false,
        exclusive,
        note: None,
    }
}

/// `size` bytes in chunks of `chunk`, each byte its index modulo `seed`.
fn body(size: usize, chunk: usize, seed: u8) -> (Vec<u8>, ByteStream) {
    let bytes: Vec<u8> = (0..size)
        .map(|index| (index % usize::from(seed)) as u8)
        .collect();
    let chunks: Vec<Result<Bytes, StorageError>> = bytes
        .chunks(chunk.max(1))
        .map(|piece| Ok(Bytes::copy_from_slice(piece)))
        .collect();
    (bytes, futures_util::stream::iter(chunks).boxed())
}

async fn read(s3: &S3, key: &str) -> Vec<u8> {
    s3.get(key, None)
        .await
        .expect("get")
        .bytes(64 * MIB as u64)
        .await
        .expect("the bytes")
        .to_vec()
}

#[tokio::test]
async fn an_object_is_written_read_listed_and_deleted() {
    on_provider(an_object_is_written_read_listed_and_deleted_check).await;
}

async fn an_object_is_written_read_listed_and_deleted_check(
    s3: Arc<S3>,
    _: S3Config,
    prefix: String,
) {
    let key = format!("{prefix}notes/a.txt");
    let (bytes, stream) = body(1000, 100, 251);
    s3.create(&key, stream, &write("text/plain", false))
        .await
        .expect("create");
    let meta = s3.head(&key).await.expect("head").expect("there");
    assert_eq!(meta.size, 1000);
    assert_eq!(read(&s3, &key).await, bytes);
    let listing = s3.list(&prefix, None, 1000).await.expect("list");
    let keys: Vec<_> = listing.entries.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, [key.as_str()]);
    s3.delete(&key).await.expect("delete");
    assert!(s3.head(&key).await.expect("head").is_none());
}

/// `Put::at` and a ticket rely on `If-None-Match: *`: a taken key is `Exists`, and the object
/// stays as it was. The open question of R2.
#[tokio::test]
async fn put_object_does_not_replace_a_taken_key() {
    on_provider(put_object_does_not_replace_a_taken_key_check).await;
}

async fn put_object_does_not_replace_a_taken_key_check(s3: Arc<S3>, _: S3Config, prefix: String) {
    let key = format!("{prefix}taken.bin");
    let (first, stream) = body(100, 100, 251);
    s3.create(&key, stream, &write("application/octet-stream", true))
        .await
        .expect("the first");
    let (_, again) = body(100, 100, 13);
    let error = s3
        .create(&key, again, &write("application/octet-stream", true))
        .await
        .expect_err("the provider replaced a taken key: If-None-Match is not honored");
    assert!(matches!(error, StorageError::Exists(_)), "{error}");
    assert_eq!(read(&s3, &key).await, first);
}

/// The same with a multipart upload: the `CompleteMultipartUpload` is refused.
#[tokio::test]
async fn complete_multipart_does_not_replace_a_taken_key() {
    on_provider(complete_multipart_does_not_replace_a_taken_key_check).await;
}

async fn complete_multipart_does_not_replace_a_taken_key_check(
    s3: Arc<S3>,
    _: S3Config,
    prefix: String,
) {
    let key = format!("{prefix}taken-big.bin");
    let (first, stream) = body(100, 100, 251);
    s3.create(&key, stream, &write("application/octet-stream", true))
        .await
        .expect("the first");
    // Above one part of 5 MiB: a multipart upload.
    let (_, big) = body(6 * MIB, MIB, 13);
    let error = s3
        .create(&key, big, &write("application/octet-stream", true))
        .await
        .expect_err("the provider completed over a taken key: If-None-Match is not honored");
    assert!(matches!(error, StorageError::Exists(_)), "{error}");
    assert_eq!(read(&s3, &key).await, first);
    s3.abort_uploads(&key, None).await.expect("abort");
}

/// A free key in parts: the bytes come back whole.
#[tokio::test]
async fn a_multipart_upload_reads_back_the_same() {
    on_provider(a_multipart_upload_reads_back_the_same_check).await;
}

async fn a_multipart_upload_reads_back_the_same_check(s3: Arc<S3>, _: S3Config, prefix: String) {
    let key = format!("{prefix}big.bin");
    let (bytes, stream) = body(11 * MIB, 256 * 1024, 251);
    s3.create(&key, stream, &write("application/octet-stream", true))
        .await
        .expect("create in parts");
    assert_eq!(
        s3.head(&key).await.unwrap().unwrap().size,
        bytes.len() as u64
    );
    assert_eq!(read(&s3, &key).await, bytes);
}

/// `Serve::attachment` on S3 asks the provider for the headers by `response-*`. The open
/// question of R2: if it ignores them, the object's own (written with `attachment`) still
/// serve it safely, and `respond` serves the chosen name.
#[tokio::test]
async fn the_presigned_get_answers_with_the_response_headers() {
    on_provider(the_presigned_get_answers_with_the_response_headers_check).await;
}

async fn the_presigned_get_answers_with_the_response_headers_check(
    s3: Arc<S3>,
    _: S3Config,
    prefix: String,
) {
    let key = format!("{prefix}report.csv");
    let (bytes, stream) = body(64, 64, 251);
    s3.create(&key, stream, &write("text/csv", false))
        .await
        .expect("create");
    let disposition = "attachment; filename=\"a b.csv\"; filename*=UTF-8''a%20b.csv";
    let url = s3
        .presigned_get(
            &key,
            "text/csv",
            Some(disposition),
            SystemTime::now() - Duration::from_secs(60),
            Duration::from_secs(600),
        )
        .expect("presign");
    let response = reqwest::get(&url).await.expect("GET");
    assert_eq!(response.status(), 200);
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    assert_eq!(header("content-disposition").as_deref(), Some(disposition));
    assert_eq!(header("content-type").as_deref(), Some("text/csv"));
    assert_eq!(response.bytes().await.unwrap().as_ref(), bytes);
}

/// A ticket's presigned `PUT`: the size is signed, and the same URL does not replace what it
/// sent.
#[tokio::test]
async fn the_presigned_put_signs_the_size_and_works_once() {
    on_provider(the_presigned_put_signs_the_size_and_works_once_check).await;
}

async fn the_presigned_put_signs_the_size_and_works_once_check(
    s3: Arc<S3>,
    _: S3Config,
    prefix: String,
) {
    let key = format!("{prefix}cover.png");
    let png: &'static [u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRpixels";
    let headers = BTreeMap::from([
        ("content-type".to_string(), "image/png".to_string()),
        ("if-none-match".to_string(), "*".to_string()),
    ]);
    let url = s3
        .presigned_put(
            &key,
            &headers,
            png.len() as u64,
            SystemTime::now() - Duration::from_secs(60),
            Duration::from_secs(600),
        )
        .expect("presign");
    let http = reqwest::Client::new();
    let send = |bytes: &'static [u8]| {
        let mut request = http.put(&url).body(bytes);
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        request.send()
    };
    let other_size = send(&png[..5]).await.expect("PUT").status();
    assert!(
        other_size.is_client_error(),
        "a PUT of another size than signed went through: {other_size}"
    );
    assert!(s3.head(&key).await.unwrap().is_none());
    assert_eq!(send(png).await.expect("PUT").status(), 200);
    let again = send(png).await.expect("PUT").status();
    assert_eq!(
        again, 412,
        "the same URL replaced what it sent: If-None-Match is not honored"
    );
    assert_eq!(read(&s3, &key).await, png);
}

/// `rwfw storage check` against the provider: the bucket, the probe written, read and deleted.
#[tokio::test]
async fn storage_check_passes() {
    on_provider(storage_check_passes_check).await;
}

async fn storage_check_passes_check(s3: Arc<S3>, config: S3Config, _: String) {
    let disk = DiskConfig::S3(config);
    let steps = crate::storage::admin::probe(s3.as_ref(), &disk, None)
        .await
        .expect("the check");
    assert_eq!(steps, ["bucket ok", "write ok", "read ok", "delete ok"]);
}

/// Every check against the stub, in the gate: the checks themselves are right, and the stub
/// says what the contract asks of a provider.
#[tokio::test]
async fn the_contract_holds_against_the_stub() {
    const KEY_ID: &str = "AKIDCONTRACTEXAMPLE";
    const SECRET: &str = "contract/secret/EXAMPLEKEY";
    let stub = super::stub::Stub::start("contract", KEY_ID, SECRET, "us-east-1").await;
    let config = S3Config {
        bucket: "contract".to_string(),
        region: "us-east-1".to_string(),
        endpoint: Some(stub.endpoint()),
        public_endpoint: None,
        path_style: true,
        access_key_id_env: "RWFW_TEST_S3_KEY_THAT_IS_NOT_SET".to_string(),
        secret_access_key_env: "RWFW_TEST_S3_SECRET_THAT_IS_NOT_SET".to_string(),
        direct_upload: false,
        public_url: None,
        timeout_secs: 5,
        part_mb: 5,
    };
    let s3 = driver(&config, KEY_ID, SECRET);
    run(
        s3.clone(),
        config.clone(),
        an_object_is_written_read_listed_and_deleted_check,
    )
    .await;
    run(
        s3.clone(),
        config.clone(),
        put_object_does_not_replace_a_taken_key_check,
    )
    .await;
    run(
        s3.clone(),
        config.clone(),
        complete_multipart_does_not_replace_a_taken_key_check,
    )
    .await;
    run(
        s3.clone(),
        config.clone(),
        a_multipart_upload_reads_back_the_same_check,
    )
    .await;
    run(
        s3.clone(),
        config.clone(),
        the_presigned_get_answers_with_the_response_headers_check,
    )
    .await;
    run(
        s3.clone(),
        config.clone(),
        the_presigned_put_signs_the_size_and_works_once_check,
    )
    .await;
    run(s3, config, storage_check_passes_check).await;
    // Each check cleaned up after itself, the probe of the storage check included.
    assert!(stub.keys().is_empty(), "{:?}", stub.keys());
    assert!(stub.uploads().is_empty());
}
