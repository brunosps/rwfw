//! `app.storage()`: the files of the app's disks, which are all `memory` under the harness, for
//! a test's asserts. See `docs/STORAGE.md` and `docs/TESTING.md`.

use std::panic::Location;

use axum::body::Bytes;

use super::TestApp;
use crate::app::AppState;
use crate::storage::{Storage, UploadTicket};

/// The storage of a [`TestApp`]: `app.storage()`.
#[derive(Clone)]
pub struct TestStorage {
    state: AppState,
    app: TestApp,
}

/// A file of a disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestFile {
    pub key: String,
    pub size: u64,
    pub content_type: String,
}

/// A row of `rwfw_storage_pending`: an object not claimed yet, or a delete not done yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingFile {
    pub disk: String,
    pub key: String,
    /// `put`, `ticket`, `delete` or `delete_prefix`.
    pub kind: &'static str,
    /// `''` without a tenant.
    pub tenant: String,
    pub attempts: i32,
    pub last_error: Option<String>,
}

/// An operation of a disk, for [`TestStorage::fail_next`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageOp {
    /// The write of a `put`.
    Write,
    /// `head` and `exists`.
    Head,
    /// `get` and `get_range`.
    Read,
    List,
    Delete,
}

/// What a [`TestStorage::sweep`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// Objects deleted.
    pub deleted: u64,
    /// Objects that were not there: done too.
    pub missing: u64,
    /// Rows whose work failed.
    pub failed: u64,
}

impl TestApp {
    /// The app's storage, to assert and to sweep. Panics when the router did not come from
    /// `RwfwApp::build`, or the config has no `storage:` section.
    #[track_caller]
    pub fn storage(&self) -> TestStorage {
        let caller = Location::caller();
        let Some(state) = self.inner.state.clone() else {
            panic!("{caller}: the app has no storage: its router did not come from RwfwApp::build");
        };
        if !state.storage.is_configured() {
            panic!("{caller}: the app has no storage: the config has no storage: section");
        }
        TestStorage {
            state,
            app: self.clone(),
        }
    }
}

impl TestStorage {
    /// The app's `state.storage`.
    pub fn storage(&self) -> &Storage {
        &self.state.storage
    }

    /// The files of `disk`, by key.
    #[track_caller]
    pub fn files(&self, disk: &str) -> Vec<TestFile> {
        let caller = Location::caller();
        let shared = self
            .state
            .storage
            .shared()
            .expect("checked in app.storage()");
        let Some(memory) = shared.memories.get(disk) else {
            panic!("{caller}: the storage has no disk `{disk}`");
        };
        memory
            .entries()
            .into_iter()
            .map(|(key, metadata)| TestFile {
                key,
                size: metadata.size,
                content_type: metadata.content_type,
            })
            .collect()
    }

    /// The bytes at `key` (a key of the default disk, or a locator), `None` when it holds
    /// nothing.
    #[track_caller]
    pub fn bytes(&self, key: &str) -> Option<Bytes> {
        let (disk, key) = self.split(key);
        let shared = self
            .state
            .storage
            .shared()
            .expect("checked in app.storage()");
        shared.memories.get(&disk)?.bytes(&key)
    }

    /// Panics unless `key` (a key of the default disk, or a locator) holds an object.
    #[track_caller]
    pub fn assert_stored(&self, key: &str) {
        let caller = Location::caller();
        if self.bytes(key).is_none() {
            let (disk, _) = self.split(key);
            let keys: Vec<String> = self.files(&disk).into_iter().map(|file| file.key).collect();
            panic!("{caller}: no object at `{key}`; the disk `{disk}` has {keys:?}");
        }
    }

    /// Panics if `key` (a key of the default disk, or a locator) holds an object.
    #[track_caller]
    pub fn assert_missing(&self, key: &str) {
        let caller = Location::caller();
        if let Some(bytes) = self.bytes(key) {
            panic!("{caller}: `{key}` holds an object of {} bytes", bytes.len());
        }
    }

    /// The rows of `rwfw_storage_pending`, by disk and key.
    #[track_caller]
    pub fn pending(&self) -> impl Future<Output = Vec<PendingFile>> + '_ {
        let caller = Location::caller();
        async move {
            let shared = self
                .state
                .storage
                .shared()
                .expect("checked in app.storage()");
            let rows = shared
                .table
                .all()
                .await
                .unwrap_or_else(|error| panic!("{caller}: rwfw_storage_pending: {error}"));
            rows.into_iter()
                .map(|row| PendingFile {
                    disk: row.disk,
                    key: row.key,
                    kind: row.kind,
                    tenant: row.tenant,
                    attempts: row.attempts,
                    last_error: row.last_error,
                })
                .collect()
        }
    }

    /// The browser's `PUT` of `bytes` to `ticket`, as `<x-upload>` sends it: through the
    /// framework's route, with the ticket's headers, the `Content-Length` and no CSRF token.
    /// Panics unless the route answers 201. A ticket of an S3 disk has no route here: under the
    /// harness every disk is `memory`.
    #[track_caller]
    pub fn upload<'a>(
        &'a self,
        ticket: &'a UploadTicket,
        bytes: impl Into<Bytes>,
    ) -> impl Future<Output = ()> + 'a {
        let caller = Location::caller();
        let bytes = bytes.into();
        async move {
            let mut request = self.app.put(&ticket.url).without_csrf();
            for (name, value) in &ticket.headers {
                request = request.header(name, value);
            }
            let content_type = ticket
                .headers
                .get("content-type")
                .map_or("application/octet-stream", String::as_str);
            let length = bytes.len().to_string();
            let response = request
                .body(bytes, content_type)
                .header("content-length", &length)
                .send()
                .await;
            if response.status() != axum::http::StatusCode::CREATED {
                panic!(
                    "{caller}: the upload's PUT answered {}: {}",
                    response.status(),
                    String::from_utf8_lossy(response.bytes())
                );
            }
        }
    }

    /// Panics if an object is not claimed yet or a delete not done yet: what the app wrote is
    /// either its own or gone.
    #[track_caller]
    pub fn assert_no_pending(&self) -> impl Future<Output = ()> + '_ {
        let caller = Location::caller();
        async move {
            let pending = self.pending().await;
            if !pending.is_empty() {
                panic!("{caller}: the storage has pending rows: {pending:#?}");
            }
        }
    }

    /// The next `op` on the default disk fails once, as a provider's 503.
    #[track_caller]
    pub fn fail_next(&self, op: StorageOp) {
        let shared = self
            .state
            .storage
            .shared()
            .expect("checked in app.storage()");
        let disk = shared.config.default.clone();
        self.fail_next_on(&disk, op);
    }

    /// The next `op` on `disk` fails once, as a provider's 503.
    #[track_caller]
    pub fn fail_next_on(&self, disk: &str, op: StorageOp) {
        let caller = Location::caller();
        let shared = self
            .state
            .storage
            .shared()
            .expect("checked in app.storage()");
        let Some(memory) = shared.memories.get(disk) else {
            panic!("{caller}: the storage has no disk `{disk}`");
        };
        use crate::storage::memory::Op;
        memory.fail_next(match op {
            StorageOp::Write => Op::Create,
            StorageOp::Head => Op::Head,
            StorageOp::Read => Op::Get,
            StorageOp::List => Op::List,
            StorageOp::Delete => Op::Delete,
        });
    }

    /// One round of the storage's maintenance, with the app's clock: after `app.travel(..)`
    /// past `storage.pending_hours`, the objects not claimed go, and the deletes of
    /// `delete_in` are done at once.
    pub async fn sweep(&self) -> Swept {
        let total = crate::storage::maintain::maintain(&self.state.storage)
            .await
            .total();
        Swept {
            deleted: total.deleted,
            missing: total.missing,
            failed: total.failed,
        }
    }

    /// A locator's disk and key, or the default disk's.
    fn split(&self, key: &str) -> (String, String) {
        let shared = self
            .state
            .storage
            .shared()
            .expect("checked in app.storage()");
        match key.split_once(':') {
            Some((disk, key)) => (disk.to_string(), key.to_string()),
            None => (shared.config.default.clone(), key.to_string()),
        }
    }
}
