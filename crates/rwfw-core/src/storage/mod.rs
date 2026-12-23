//! Files on named disks: a folder of the server (`local`), S3 and compatible (`s3`, with the
//! `s3` feature), or memory (the tests). The guide is `docs/STORAGE.md`; the design,
//! `docs/specs/r27-storage.md`.
//!
//! ```ignore
//! let pending = state.storage.put(Put::new("exports", csv).content_type("text/csv")).await?;
//! let tx = db.begin().await?;
//! let file = pending.claim_in(&tx).await?;
//! Export::insert(&tx, id, file.locator()).await?;
//! tx.commit().await?;
//! ```

// The stage 1 skeleton: the parts land one by one.
#![allow(dead_code)]

pub(crate) mod admin;
mod body;
pub(crate) mod boot;
pub(crate) mod config;
mod conn;
pub(crate) mod csp;
mod direct;
mod driver;
mod error;
mod filename;
pub(crate) mod form;
mod http;
mod key;
mod local;
pub(crate) mod maintain;
pub(crate) mod memory;
pub(crate) mod pending;
mod put;
mod read;
#[cfg(feature = "s3")]
mod s3;
pub(crate) mod serve;
mod sniff;
mod types;
mod upload;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

pub use body::Body;
pub use config::{DiskConfig, LocalConfig, S3Config, StorageConfig};
pub use conn::StorageConnection;
pub use direct::{DirectUpload, TicketRequest, UploadTicket};
pub use error::StorageError;
pub use form::{FileRule, Form, FormData, Rules};
pub use put::{Pending, Put, StoredFile};
pub use read::{ByteRange, ByteStream, Entry, Listing, Metadata, Object};
pub use serve::Serve;

use crate::scope::Scope;
use driver::{Driver, Write};
use pending::{Kind, NewRow, Table};
use put::Target;

pub(crate) const TARGET: &str = "rwfw::storage";
const MIB: u64 = 1024 * 1024;

/// The app's storage: `state.storage`. Clones share it. Without the `storage:` section every
/// call is [`StorageError::NotConfigured`].
#[derive(Clone, Default)]
pub struct Storage {
    shared: Option<Arc<Shared>>,
    /// The disk of [`Storage::disk`]; the default one when `None`.
    disk: Option<String>,
    /// The tenant of [`Storage::for_tenant`].
    tenant: Option<Tenant>,
}

#[derive(Clone, Debug)]
struct Tenant {
    id: String,
    /// `tenants/<segment>/`.
    prefix: String,
}

pub(crate) struct Shared {
    pub(crate) config: StorageConfig,
    pub(crate) disks: BTreeMap<String, Arc<dyn Driver>>,
    /// The `memory` disks, for the tests' helpers.
    pub(crate) memories: BTreeMap<String, memory::Memory>,
    pub(crate) table: Table,
    /// The key of the local URLs and of the tickets (`boot::resolve_key`).
    pub(crate) key: [u8; 32],
    /// `app.url`, for `Serve::absolute()`.
    pub(crate) app_url: Option<String>,
    /// The `public_url` of each disk that has one, read before the harness's swap.
    pub(crate) public_urls: BTreeMap<String, String>,
    /// The S3 disks without `direct_upload: true`, read before the harness's swap.
    pub(crate) no_direct_upload: BTreeSet<String>,
    /// Whether the boot, or a later round, saw the tables.
    pub(crate) table_seen: AtomicBool,
    /// The last error of each disk, for `/health`.
    pub(crate) last_errors: Mutex<BTreeMap<String, LastError>>,
}

/// The last error a disk gave, kept in the process.
#[derive(Clone, Debug)]
pub(crate) struct LastError {
    pub at: chrono::DateTime<chrono::Utc>,
    pub message: String,
}

impl Shared {
    pub(crate) fn note_error(&self, disk: &str, message: &str) {
        let mut errors = self.last_errors.lock().unwrap_or_else(|e| e.into_inner());
        errors.insert(
            disk.to_string(),
            LastError {
                at: self.table.clock().now(),
                message: message.chars().take(500).collect(),
            },
        );
    }

    pub(crate) fn driver(&self, disk: &str) -> Result<Arc<dyn Driver>, StorageError> {
        self.disks
            .get(disk)
            .cloned()
            .ok_or_else(|| StorageError::UnknownDisk(disk.to_string()))
    }
}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.shared {
            None => f.write_str("Storage(not configured)"),
            Some(shared) => f
                .debug_struct("Storage")
                .field("disks", &shared.disks.keys().collect::<Vec<_>>())
                .field("disk", &self.disk)
                .field("tenant", &self.tenant.as_ref().map(|tenant| &tenant.id))
                .finish(),
        }
    }
}

/// A key or a locator, resolved: the disk's name, its driver, the key.
struct Resolved {
    disk: String,
    driver: Arc<dyn Driver>,
    key: String,
}

impl Storage {
    pub(crate) fn new(shared: Shared) -> Self {
        Self {
            shared: Some(Arc::new(shared)),
            disk: None,
            tenant: None,
        }
    }

    /// Whether the config has the `storage:` section.
    pub fn is_configured(&self) -> bool {
        self.shared.is_some()
    }

    pub(crate) fn shared(&self) -> Result<&Arc<Shared>, StorageError> {
        self.shared.as_ref().ok_or(StorageError::NotConfigured)
    }

    /// The config, when the section is there.
    pub fn config(&self) -> Option<&StorageConfig> {
        self.shared.as_ref().map(|shared| &shared.config)
    }

    /// The same storage on the disk `name`.
    pub fn disk(&self, name: &str) -> Result<Storage, StorageError> {
        let shared = self.shared()?;
        if !shared.disks.contains_key(name) {
            return Err(StorageError::UnknownDisk(name.to_string()));
        }
        Ok(Storage {
            disk: Some(name.to_string()),
            ..self.clone()
        })
    }

    /// The same storage, held to the tenant of `scope`: new keys go under
    /// `tenants/<segment>/`, and a key outside it is [`StorageError::OtherTenant`].
    ///
    /// # Panics
    /// With a scope without a tenant, as `cache.for_tenant`.
    pub fn for_tenant(&self, scope: &Scope) -> Storage {
        let Some(tenant) = scope.tenant_id() else {
            panic!("storage: for_tenant needs a scope with a tenant");
        };
        Storage {
            tenant: Some(Tenant {
                id: tenant.to_string(),
                prefix: key::tenant_prefix(tenant),
            }),
            ..self.clone()
        }
    }

    fn default_disk(&self, shared: &Shared) -> String {
        self.disk
            .clone()
            .unwrap_or_else(|| shared.config.default.clone())
    }

    fn tenant_id(&self) -> &str {
        self.tenant.as_ref().map_or("", |tenant| tenant.id.as_str())
    }

    /// A key or a locator, checked, on its disk, inside the tenant's prefix.
    fn resolve(&self, text: &str) -> Result<Resolved, StorageError> {
        let shared = self.shared()?;
        let (disk, key) = key::split_locator(text)?;
        let disk = disk.map_or_else(|| self.default_disk(shared), str::to_string);
        let driver = shared.driver(&disk)?;
        key::check_key(key)?;
        if let Some(tenant) = &self.tenant
            && !key.starts_with(&tenant.prefix)
        {
            return Err(StorageError::OtherTenant(key.to_string()));
        }
        Ok(Resolved {
            disk,
            driver,
            key: key.to_string(),
        })
    }

    /// Write an object; it is pending until [`Pending::claim_in`]. See [`Put`].
    pub async fn put(&self, put: Put) -> Result<Pending, StorageError> {
        let shared = self.shared()?.clone();
        let disk = self.default_disk(&shared);
        let driver = shared.driver(&disk)?;
        let prefix = self
            .tenant
            .as_ref()
            .map_or("", |tenant| tenant.prefix.as_str());
        let declared = match &put.content_type {
            None => None,
            Some(mime) => Some(
                types::normalize(mime).ok_or_else(|| StorageError::TypeNotAllowed(mime.clone()))?,
            ),
        };
        let (key, content_type) = match &put.target {
            Target::New(folder) => {
                key::check_folder(folder)?;
                let extension = declared.as_deref().and_then(types::extension_for_type);
                let key = key::generated_key(
                    &format!("{prefix}{folder}"),
                    uuid::Uuid::now_v7(),
                    extension.as_deref(),
                );
                key::check_key(&key)?;
                let content_type = declared.unwrap_or_else(|| types::type_of_key(&key));
                (key, content_type)
            }
            Target::At(at) => {
                let key = format!("{prefix}{at}");
                key::check_key(&key)?;
                let of_key = types::type_of_key(&key);
                if let Some(declared) = &declared
                    && *declared != of_key
                {
                    return Err(StorageError::TypeMismatch(of_key));
                }
                // A key nobody has a row for and that holds nothing stays free until our row
                // goes: every writer notes its key first.
                if driver.head(&key).await?.is_some() {
                    return Err(StorageError::Exists(key));
                }
                (key, of_key)
            }
        };
        let max = put
            .max_bytes
            .unwrap_or(shared.config.max_file_mb.saturating_mul(MIB));
        // On S3, a limit above 10 000 parts could not be kept: refused before anything starts.
        if let Some(most) = driver.max_object()
            && max > most
        {
            return Err(StorageError::TooLarge { max: most });
        }
        if put.body.known_size().is_some_and(|size| size > max) {
            return Err(StorageError::TooLarge { max });
        }
        let exclusive = matches!(put.target, Target::At(_));
        let filename = put.filename.as_deref().and_then(filename::clean);
        let lives = chrono::TimeDelta::hours(i64::from(shared.config.pending_hours));
        let row = NewRow {
            disk: &disk,
            key: &key,
            kind: Kind::Put,
            tenant: self.tenant_id(),
            user: None,
            byte_size: None,
            content_type: None,
            filename: None,
            lives,
        };
        let Some(id) = shared.table.insert(row).await? else {
            return Err(StorageError::Exists(key));
        };

        let stored = types::type_of_key(&key);
        let write = Write {
            content_type: types::served_type(&stored).to_string(),
            attachment: !types::is_inline(&stored),
            exclusive,
            note: Some(driver::UploadNote {
                table: shared.table.clone(),
                id,
            }),
        };
        let written = async {
            let stream = put.body.into_stream().await?;
            let (stream, meter) = put::metered(stream, max, None);
            driver.create(&key, stream, &write).await?;
            let meter = std::mem::take(&mut *meter.lock().unwrap_or_else(|e| e.into_inner()));
            // A type that may be served inline holds what it says (section 13): the error path
            // below deletes what was written.
            if types::is_inline(&stored) {
                if meter.size == 0 {
                    return Err(StorageError::Empty);
                }
                if !sniff::bytes_match(&stored, &meter.head) {
                    return Err(StorageError::TypeMismatch(stored.clone()));
                }
            }
            Ok::<_, StorageError>(meter)
        }
        .await;
        let meter = match written {
            Ok(meter) => meter,
            Err(error) => {
                // A key taken (or a folder of another key) is someone else's: only our row goes.
                // Anything else may have left bytes of ours (no other writer has the key while
                // our row holds it); the row stays for the maintenance if its removal fails.
                let error = match error {
                    StorageError::Exists(_) => StorageError::Exists(key.clone()),
                    StorageError::KeyConflict(_) => error,
                    error => {
                        let _ = driver.delete(&key).await;
                        error
                    }
                };
                if let Err(cleanup) = shared.table.remove(id).await {
                    tracing::warn!(
                        target: TARGET,
                        "a failed put left its row ({cleanup}); the maintenance deletes the key \
                         `{key}` when it expires"
                    );
                }
                return Err(error);
            }
        };
        let file = StoredFile {
            disk,
            key,
            size: meter.size,
            content_type,
            sha256: Some(put::hex(&sha2::Digest::finalize(meter.hasher))),
            filename,
        };
        Ok(Pending {
            inner: Some(put::Inner {
                shared,
                id,
                file,
                discard_on_drop: true,
            }),
        })
    }

    /// The object's metadata, `None` when it does not exist.
    pub async fn head(&self, key: &str) -> Result<Option<Metadata>, StorageError> {
        let resolved = self.resolve(key)?;
        resolved.driver.head(&resolved.key).await
    }

    pub async fn exists(&self, key: &str) -> Result<bool, StorageError> {
        Ok(self.head(key).await?.is_some())
    }

    /// The object; [`StorageError::NotFound`] when it does not exist.
    pub async fn get(&self, key: &str) -> Result<Object, StorageError> {
        let resolved = self.resolve(key)?;
        resolved.driver.get(&resolved.key, None).await
    }

    /// A part of the object. A range that covers no byte reads it whole.
    pub async fn get_range(&self, key: &str, range: ByteRange) -> Result<Object, StorageError> {
        let resolved = self.resolve(key)?;
        resolved.driver.get(&resolved.key, Some(range)).await
    }

    /// Up to 1000 keys under `prefix` (under the tenant's, with `for_tenant`), in the byte order
    /// of the keys, after `after`.
    pub async fn list(&self, prefix: &str, after: Option<&str>) -> Result<Listing, StorageError> {
        let shared = self.shared()?;
        let (disk, prefix) = key::split_locator(prefix)?;
        let disk = disk.map_or_else(|| self.default_disk(shared), str::to_string);
        let driver = shared.driver(&disk)?;
        let prefix = match &self.tenant {
            Some(tenant) if !prefix.starts_with(&tenant.prefix) => {
                format!("{}{prefix}", tenant.prefix)
            }
            _ => prefix.to_string(),
        };
        driver.list(&prefix, after, driver::LIST_LIMIT).await
    }

    /// Delete the object now, outside any transaction: for tools and tests. The app deletes
    /// with [`delete_in`](Self::delete_in). Nothing there counts as done.
    pub async fn delete(&self, key: &str) -> Result<(), StorageError> {
        let resolved = self.resolve(key)?;
        resolved.driver.delete(&resolved.key).await.map(drop)
    }

    /// Delete the object after the commit of `conn`'s transaction: the maintenance deletes it,
    /// and tries until it can. A rollback deletes nothing. Outside a transaction it is
    /// [`StorageError::NeedsTransaction`]: the delete would commit before the app's own.
    pub async fn delete_in<C: StorageConnection>(
        &self,
        conn: &C,
        key: &str,
    ) -> Result<(), StorageError> {
        if !conn.__in_transaction() {
            return Err(StorageError::NeedsTransaction);
        }
        let shared = self.shared()?;
        let resolved = self.resolve(key)?;
        shared
            .table
            .delete_in(
                conn.__connection(),
                &resolved.disk,
                &resolved.key,
                self.tenant_id(),
            )
            .await
    }

    /// Delete everything under `prefix` (which ends with `/`; under the tenant's, with
    /// `for_tenant`) after the commit, in batches.
    pub async fn delete_prefix_in<C: StorageConnection>(
        &self,
        conn: &C,
        prefix: &str,
    ) -> Result<(), StorageError> {
        if !conn.__in_transaction() {
            return Err(StorageError::NeedsTransaction);
        }
        let shared = self.shared()?;
        let (disk, prefix) = key::split_locator(prefix)?;
        let disk = disk.map_or_else(|| self.default_disk(shared), str::to_string);
        shared.driver(&disk)?;
        // As `list`: under `for_tenant`, a prefix outside the tenant's is inside it.
        let prefix = match &self.tenant {
            Some(tenant) if !prefix.starts_with(&tenant.prefix) => {
                format!("{}{prefix}", tenant.prefix)
            }
            _ => prefix.to_string(),
        };
        let Some(folder) = prefix.strip_suffix('/') else {
            return Err(StorageError::invalid_key(
                &prefix,
                "a prefix to delete ends with /",
            ));
        };
        key::check_key(folder)?;
        shared
            .table
            .delete_prefix_in(conn.__connection(), &disk, &prefix, self.tenant_id())
            .await
    }

    /// Delete every object of the tenant of [`for_tenant`](Self::for_tenant), after the commit.
    ///
    /// # Panics
    /// On a storage not held to a tenant.
    pub async fn delete_all_in<C: StorageConnection>(&self, conn: &C) -> Result<(), StorageError> {
        let Some(tenant) = &self.tenant else {
            panic!("storage: delete_all_in is for a storage of for_tenant");
        };
        let prefix = tenant.prefix.clone();
        self.delete_prefix_in(conn, &prefix).await
    }
}
