//! What the boot does for the storage (sections 1, 15 and 16 of the spec): the disks from
//! `storage:`, the swap of the tests, the checks of the environment, the signing key, the local
//! disks' folder, layer and identity, and the warning about a public domain next to the app's.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use hmac::{Hmac, Mac};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection};
use uuid::Uuid;

use super::driver::Driver;
use super::local::{self, Local};
use super::memory::Memory;
use super::pending::{Table, disks_table, now_sql, uuid_sql};
use super::{DiskConfig, Shared, Storage, StorageConfig, TARGET};
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::sql::sql;

/// The file of a local disk's identity, at its root.
pub(crate) const IDENTITY_FILE: &str = ".rwfw-disk";

/// The storage of the app: not configured without the `storage:` section.
pub(crate) async fn setup(
    app: &AppConfig,
    service_db: &DatabaseConnection,
    clock: Clock,
) -> anyhow::Result<Storage> {
    let Some(mut config) = app.storage()? else {
        return Ok(Storage::default());
    };
    // Before the harness's swap: the tests see the URL the config gives.
    let public_urls = config
        .disks
        .iter()
        .filter_map(|(name, disk)| match disk {
            DiskConfig::S3(s3) => s3.public_url.clone().map(|url| (name.clone(), url)),
            _ => None,
        })
        .collect();
    let no_direct_upload = config
        .disks
        .iter()
        .filter(|(_, disk)| matches!(disk, DiskConfig::S3(s3) if !s3.direct_upload))
        .map(|(name, _)| name.clone())
        .collect();
    // The checks that do not depend on the environment ran in `read`. Under the harness every
    // disk is a `memory` with its name: a CI without the credentials, or without the folder,
    // boots.
    if app.is_test_harness() {
        super::config::for_harness(&mut config);
    } else {
        super::config::check_environment(&config, app)?;
    }
    let key = resolve_key(app)?;
    let strict = is_strict(app);
    let mut disks: BTreeMap<String, Arc<dyn Driver>> = BTreeMap::new();
    let mut memories = BTreeMap::new();
    let mut locals = Vec::new();
    // The memory of the S3 parts in flight, in MiB, shared by every S3 disk of the process.
    #[cfg(feature = "s3")]
    let upload_memory = Arc::new(tokio::sync::Semaphore::new(
        usize::try_from(config.upload_memory_mb).unwrap_or(usize::MAX),
    ));
    for (name, disk) in &config.disks {
        let driver: Arc<dyn Driver> = match disk {
            DiskConfig::Memory => {
                let memory = Memory::default();
                memories.insert(name.clone(), memory.clone());
                Arc::new(memory)
            }
            DiskConfig::Local(local) => {
                let root = local::prepare_root(&local.root).await.with_context(|| {
                    format!(
                        "storage: the disk `{name}` cannot use the folder {}",
                        local.root.display()
                    )
                })?;
                tracing::info!(target: TARGET, disk = %name, root = %root.display(),
                    "the local disk's folder");
                if strict && !local.ephemeral {
                    check_layer(name, &root)?;
                }
                locals.push((name.clone(), root.clone()));
                Arc::new(Local::new(root))
            }
            #[cfg(feature = "s3")]
            DiskConfig::S3(s3) => {
                // Read once, here; `check_environment` already said they exist.
                let read = |variable: &str| {
                    std::env::var(variable).with_context(|| {
                        format!("storage: the disk `{name}` needs {variable} in the environment")
                    })
                };
                let key_id = read(&s3.access_key_id_env)?;
                let secret = read(&s3.secret_access_key_env)?;
                let driver = super::s3::S3::new(
                    s3,
                    &key_id,
                    &secret,
                    upload_memory.clone(),
                    config.upload_memory_mb,
                )
                .with_context(|| format!("storage: the disk `{name}`"))?;
                Arc::new(driver)
            }
            // `config::read` refuses an s3 disk without the feature.
            #[cfg(not(feature = "s3"))]
            DiskConfig::S3(_) => anyhow::bail!(
                "storage.disks.{name} uses driver s3, which needs the `s3` feature of rwfw-core"
            ),
        };
        disks.insert(name.clone(), driver);
    }
    let table = Table::new(service_db.clone(), clock);
    let present = table.present().await;
    if present {
        for (name, root) in &locals {
            identity(&table, name, root, strict).await?;
        }
    } else {
        tracing::error!(
            target: TARGET,
            "the rwfw_storage_pending table is missing: run the app's migrate command"
        );
    }
    warn_public_domains(app, &config);
    Ok(Storage::new(Shared {
        config,
        disks,
        memories,
        table,
        key,
        app_url: app.app_url(),
        public_urls,
        no_direct_upload,
        table_seen: std::sync::atomic::AtomicBool::new(present),
        last_errors: std::sync::Mutex::default(),
    }))
}

/// Outside `development` and `test`: the layer of the container refuses, and a disk that is
/// not the others' too.
fn is_strict(app: &AppConfig) -> bool {
    !app.is_development() && !app.is_test() && !app.is_test_harness()
}

/// The key of the local URLs and of the tickets: the `secret_key`, the desktop's, one derived
/// from the app's folder in a declared `development` or `test`; never one of the process,
/// since a ticket the web gives is checked by another instance, and a URL a job signs in the
/// worker opens in the web.
pub(crate) fn resolve_key(app: &AppConfig) -> anyhow::Result<[u8; 32]> {
    let env = app.env();
    let base: Vec<u8> = if let Some(secret) = app.secret_key() {
        secret
    } else if let Some(given) = app.streams_key() {
        given.to_vec()
    } else if app.is_test_harness()
        || (app.is_env_declared() && (app.is_development() || env == "test"))
    {
        use sha2::Digest;
        let root = std::env::current_dir()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| "rwfw-development".to_string());
        sha2::Sha256::digest(format!("rwfw-storage:{root}").as_bytes()).to_vec()
    } else {
        anyhow::bail!("storage: RWFW_SECRET_KEY is required when env is {env}");
    };
    Ok(subkey(&base, &env))
}

fn subkey(base: &[u8], env: &str) -> [u8; 32] {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(base).expect("HMAC takes any key length");
    mac.update(format!("rwfw.storage:{env}").as_bytes());
    mac.finalize().into_bytes().into()
}

/// A local disk in the writable layer of a container loses its files at the next deploy.
fn check_layer(name: &str, root: &Path) -> anyhow::Result<()> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let Ok(mountinfo) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return Ok(());
    };
    if local::mount_fs_type(&mountinfo, root).as_deref() == Some("overlay") {
        anyhow::bail!(
            "storage: the disk `{name}` is in the container's layer: its files go away at the \
             next deploy; mount a volume at {}, or set ephemeral: true on the disk",
            root.display()
        );
    }
    Ok(())
}

/// The identity of a local disk: the UUID in `<root>/.rwfw-disk` and the one in
/// `rwfw_storage_disks` are the same in every process. Outside production, a difference warns
/// and adopts the folder.
async fn identity(table: &Table, name: &str, root: &Path, strict: bool) -> anyhow::Result<()> {
    let file = root.join(IDENTITY_FILE);
    let in_folder = read_identity(&file)?;
    let in_table = table_identity(table, name).await?;
    let adopt = |found: &str| -> anyhow::Result<()> {
        // rwfw: raw sql: an error message that shows the statement to run, never executed.
        let message = format!(
            "storage: the disk `{name}` of this process is not the one of the others ({found}): \
             mount the same volume at {} in every role and replica; to adopt a new folder on \
             purpose, delete the disk's row (DELETE FROM rwfw_storage_disks WHERE disk = \
             '{name}')",
            root.display()
        );
        if strict {
            anyhow::bail!(message);
        }
        tracing::warn!(target: TARGET, "{message}; outside production the folder is adopted");
        Ok(())
    };
    match (in_folder, in_table) {
        (Some(folder), Some(stored)) if folder == stored => Ok(()),
        (Some(folder), Some(stored)) => {
            adopt(&format!(
                "its folder has the id {folder}, the database {stored}"
            ))?;
            set_identity(table, name, folder, true).await
        }
        (Some(folder), None) => set_identity(table, name, folder, false).await,
        (None, Some(stored)) => {
            adopt(&format!(
                "the database has the id {stored}, and its folder has no {IDENTITY_FILE}"
            ))?;
            let created = create_identity(&file)?;
            set_identity(table, name, created, true).await
        }
        (None, None) => {
            let created = create_identity(&file)?;
            set_identity(table, name, created, false).await?;
            // Another process may have won both races: the row is what counts.
            match table_identity(table, name).await? {
                Some(stored) if stored != created => adopt(&format!(
                    "its folder has the id {created}, the database {stored}"
                )),
                _ => Ok(()),
            }
        }
    }
}

fn read_identity(file: &Path) -> anyhow::Result<Option<Uuid>> {
    match std::fs::read_to_string(file) {
        Ok(text) => text
            .trim()
            .parse()
            .map(Some)
            .with_context(|| format!("storage: {} is not a UUID", file.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("storage: cannot read {}", file.display()))
        }
    }
}

/// Create the identity file, only if it is not there; another process that created it first
/// wins.
fn create_identity(file: &Path) -> anyhow::Result<Uuid> {
    use std::io::Write;
    let id = Uuid::new_v4();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(file) {
        Ok(mut handle) => {
            writeln!(handle, "{id}")
                .and_then(|()| handle.sync_all())
                .with_context(|| format!("storage: cannot write {}", file.display()))?;
            Ok(id)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            read_identity(file)?.with_context(|| format!("storage: {} is empty", file.display()))
        }
        Err(error) => {
            Err(error).with_context(|| format!("storage: cannot create {}", file.display()))
        }
    }
}

async fn table_identity(table: &Table, name: &str) -> anyhow::Result<Option<Uuid>> {
    let db = table.db();
    let backend = db.get_database_backend();
    let t = disks_table(backend);
    let column = match backend {
        DatabaseBackend::Sqlite => sql!("local_id"),
        _ => sql!("local_id::text AS local_id"),
    };
    let row = sql!("SELECT {column} FROM {t} WHERE disk = {name}")
        .optional(db)
        .await
        .context("storage: cannot read rwfw_storage_disks")?;
    let Some(row) = row else {
        return Ok(None);
    };
    let text: String = row.try_get("", "local_id")?;
    Ok(Some(text.parse().with_context(|| {
        format!("storage: rwfw_storage_disks has `{text}` for the disk `{name}`, not a UUID")
    })?))
}

async fn set_identity(table: &Table, name: &str, id: Uuid, replace: bool) -> anyhow::Result<()> {
    let db = table.db();
    let backend = db.get_database_backend();
    let (t, id) = (disks_table(backend), uuid_sql(backend, id));
    let now = now_sql(table.clock(), backend);
    let on_conflict = if replace {
        sql!("DO UPDATE SET local_id = excluded.local_id")
    } else {
        sql!("DO NOTHING")
    };
    sql!(
        "INSERT INTO {t} (disk, local_id, created_at) VALUES ({name}, {id}, {now})
         ON CONFLICT (disk) {on_conflict}"
    )
    .execute(db)
    .await
    .context("storage: cannot write rwfw_storage_disks")?;
    Ok(())
}

/// A `public_url` or a `public_endpoint` on the app's domain can read and write its cookies.
fn warn_public_domains(app: &AppConfig, config: &StorageConfig) {
    let Some(app_host) = app.app_url().as_deref().and_then(host_of) else {
        return;
    };
    let labels: Vec<&str> = app_host.rsplit('.').take(2).collect();
    if labels.len() < 2 {
        return;
    }
    let site = format!("{}.{}", labels[1], labels[0]);
    for (name, disk) in &config.disks {
        let DiskConfig::S3(s3) = disk else {
            continue;
        };
        for (field, url) in [
            ("public_url", s3.public_url.as_deref()),
            ("public_endpoint", s3.public_endpoint.as_deref()),
        ] {
            let Some(host) = url.and_then(host_of) else {
                continue;
            };
            if host == site || host.ends_with(&format!(".{site}")) {
                tracing::warn!(
                    target: TARGET,
                    "storage: disks.{name}.{field} ({host}) is on the app's domain ({site}): a \
                     file served there can read and write the app's cookies; use another domain"
                );
            }
        }
    }
}

/// The host of an `http(s)` URL, in lowercase, without the port.
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if host.starts_with('[') {
        host.split_once(']').map(|(inside, _)| &inside[1..])?
    } else {
        host.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_of_a_url() {
        assert_eq!(
            host_of("https://Media.Example.com:8443/a").as_deref(),
            Some("media.example.com")
        );
        assert_eq!(
            host_of("https://user@cdn.example.net").as_deref(),
            Some("cdn.example.net")
        );
        assert_eq!(host_of("http://[::1]:9000/").as_deref(), Some("::1"));
        assert_eq!(host_of("no-scheme"), None);
    }

    #[test]
    fn the_key_depends_on_the_environment() {
        assert_ne!(
            subkey(b"secret", "production"),
            subkey(b"secret", "staging")
        );
        assert_eq!(subkey(b"secret", "test"), subkey(b"secret", "test"));
    }

    fn config(pairs: &[(&str, &str)]) -> AppConfig {
        let mut config = AppConfig::for_test("sqlite::memory:")
            .unwrap()
            .outside_the_harness();
        for (key, value) in pairs {
            config = config.with_override(key, *value).unwrap();
        }
        config
    }

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("rwfw-storage-{name}-{}", Uuid::new_v4()))
    }

    async fn migrated() -> DatabaseConnection {
        let db = crate::db::connect_url_with("sqlite::memory:", None)
            .await
            .unwrap();
        crate::migration::run_pending_migrations(&db, &[])
            .await
            .unwrap();
        db
    }

    #[test]
    fn the_key_needs_the_secret_outside_development_and_test() {
        let error = resolve_key(&config(&[("env", "production")]))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("RWFW_SECRET_KEY is required when env is production"),
            "{error}"
        );
        let production =
            resolve_key(&config(&[("env", "production"), ("secret_key", "s3cr3t")])).unwrap();
        let staging =
            resolve_key(&config(&[("env", "staging"), ("secret_key", "s3cr3t")])).unwrap();
        assert_ne!(production, staging);
        // Declared development and test derive one from the folder, the same every time.
        let development = config(&[("env", "development")]);
        assert_eq!(
            resolve_key(&development).unwrap(),
            resolve_key(&development).unwrap()
        );
        resolve_key(&config(&[("env", "test")])).unwrap();
        // The desktop gives one.
        resolve_key(&config(&[("env", "production")]).with_random_streams_key()).unwrap();
    }

    #[tokio::test]
    async fn the_disk_identity_is_the_same_everywhere() {
        let table = Table::new(migrated().await, Clock::default());
        let (root, other) = (temp("root"), temp("other"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        identity(&table, "files", &root, true).await.unwrap();
        let first = read_identity(&root.join(IDENTITY_FILE)).unwrap().unwrap();
        assert_eq!(table_identity(&table, "files").await.unwrap(), Some(first));
        identity(&table, "files", &root, true).await.unwrap();

        // Another folder: production refuses, and leaves it as it was.
        let error = identity(&table, "files", &other, true)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("is not the one of the others"), "{error}");
        assert!(error.contains("DELETE FROM rwfw_storage_disks"), "{error}");
        assert!(!other.join(IDENTITY_FILE).exists());
        // Outside production it adopts the folder.
        identity(&table, "files", &other, false).await.unwrap();
        let adopted = read_identity(&other.join(IDENTITY_FILE)).unwrap().unwrap();
        assert_eq!(
            table_identity(&table, "files").await.unwrap(),
            Some(adopted)
        );
        // The first folder is now the stranger.
        assert!(identity(&table, "files", &root, true).await.is_err());

        // A new database adopts the folder there is.
        sql!("DELETE FROM rwfw_storage_disks")
            .execute(table.db())
            .await
            .unwrap();
        identity(&table, "files", &root, true).await.unwrap();
        assert_eq!(table_identity(&table, "files").await.unwrap(), Some(first));

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&other).unwrap();
    }

    #[tokio::test]
    async fn a_local_disk_boots_outside_the_harness() {
        let db = migrated().await;
        let root = temp("boot");
        let root_text = root.display().to_string();
        let app = config(&[
            ("env", "development"),
            ("storage.disks.files.driver", "local"),
            ("storage.disks.files.root", root_text.as_str()),
        ]);
        let storage = setup(&app, &db, Clock::default()).await.unwrap();
        assert!(storage.is_configured());
        assert!(root.join(IDENTITY_FILE).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&root).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // Twice is the same disk.
        setup(&app, &db, Clock::default()).await.unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        // Without the section, nothing.
        let off = setup(&config(&[("env", "production")]), &db, Clock::default())
            .await
            .unwrap();
        assert!(!off.is_configured());

        // `memory` only in development and test.
        let error = setup(
            &config(&[
                ("env", "production"),
                ("secret_key", "s3cr3t"),
                ("storage.disks.files.driver", "memory"),
            ]),
            &db,
            Clock::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("only for development and test"), "{error}");
    }

    #[test]
    fn the_identity_file_is_created_once() {
        let dir = std::env::temp_dir().join(format!("rwfw-storage-identity-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(IDENTITY_FILE);
        assert_eq!(read_identity(&file).unwrap(), None);
        let first = create_identity(&file).unwrap();
        assert_eq!(create_identity(&file).unwrap(), first);
        assert_eq!(read_identity(&file).unwrap(), Some(first));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
