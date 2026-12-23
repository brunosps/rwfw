//! The `storage:` section (section 1 of the spec).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;

/// The `storage:` section, read and checked.
#[derive(Clone, Debug, PartialEq)]
pub struct StorageConfig {
    /// The disk of `state.storage`. With one disk, it.
    pub default: String,
    pub disks: BTreeMap<String, DiskConfig>,
    /// How long an object not claimed, and a ticket, live. Default 24.
    pub pending_hours: u32,
    /// How long the URL of a ticket is good for. Default 15.
    pub ticket_minutes: u32,
    /// The longest a signed URL is good for. Default 60.
    pub url_minutes: u32,
    /// The default limit of a file. Default 10.
    pub max_file_mb: u64,
    /// The limit of a multipart form's body. Default 50.
    pub form_max_mb: u64,
    /// The memory of the parts in flight, in the process. Default 256.
    pub upload_memory_mb: u64,
    /// How long a read of the client may stop. Default 30.
    pub read_idle_secs: u64,
    /// The tickets not confirmed a user may have. Default 50.
    pub open_tickets_per_user: u32,
}

/// A disk, by its `driver:`.
#[derive(Clone, Debug, PartialEq)]
pub enum DiskConfig {
    Local(LocalConfig),
    S3(S3Config),
    Memory,
}

impl DiskConfig {
    /// `local`, `s3` or `memory`.
    pub fn driver(&self) -> &'static str {
        match self {
            DiskConfig::Local(_) => "local",
            DiskConfig::S3(_) => "s3",
            DiskConfig::Memory => "memory",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalConfig {
    /// As written: relative to the working directory at the boot, or absolute.
    pub root: PathBuf,
    /// The boot lets the root be in the container's layer.
    pub ephemeral: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct S3Config {
    pub bucket: String,
    pub region: String,
    /// Default `https://s3.{region}.amazonaws.com`.
    pub endpoint: Option<String>,
    /// The same S3 seen from outside, for the URLs the browser uses.
    pub public_endpoint: Option<String>,
    /// Default: true with `endpoint`, false without; always true for a bucket with a `.`.
    pub path_style: bool,
    pub access_key_id_env: String,
    pub secret_access_key_env: String,
    pub direct_upload: bool,
    pub public_url: Option<String>,
    pub timeout_secs: u64,
    pub part_mb: u64,
}

/// Whether this build has the S3 driver.
const S3_ENABLED: bool = cfg!(feature = "s3");

/// The keys of `storage:` but `disks`.
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Base {
    default: Option<String>,
    pending_hours: u32,
    ticket_minutes: u32,
    url_minutes: u32,
    max_file_mb: u64,
    form_max_mb: u64,
    upload_memory_mb: u64,
    read_idle_secs: u64,
    open_tickets_per_user: u32,
}

impl Default for Base {
    fn default() -> Self {
        Self {
            default: None,
            pending_hours: 24,
            ticket_minutes: 15,
            url_minutes: 60,
            max_file_mb: 10,
            form_max_mb: 50,
            upload_memory_mb: 256,
            read_idle_secs: 30,
            open_tickets_per_user: 50,
        }
    }
}

/// The keys of each driver but `driver`, as their structs below read them.
const DRIVER_KEYS: &[(&str, &[&str])] = &[
    ("local", &["root", "ephemeral"]),
    ("memory", &[]),
    (
        "s3",
        &[
            "bucket",
            "region",
            "endpoint",
            "public_endpoint",
            "path_style",
            "access_key_id_env",
            "secret_access_key_env",
            "direct_upload",
            "public_url",
            "timeout_secs",
            "part_mb",
        ],
    ),
];

/// `driver: local`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalKeys {
    #[allow(dead_code)]
    driver: String,
    root: String,
    #[serde(default)]
    ephemeral: bool,
}

/// `driver: memory`: no key but `driver`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryKeys {
    #[allow(dead_code)]
    driver: String,
}

/// `driver: s3`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct S3Keys {
    #[allow(dead_code)]
    driver: String,
    bucket: String,
    region: String,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    public_endpoint: Option<String>,
    #[serde(default)]
    path_style: Option<bool>,
    #[serde(default = "aws_access_key_id")]
    access_key_id_env: String,
    #[serde(default = "aws_secret_access_key")]
    secret_access_key_env: String,
    #[serde(default)]
    direct_upload: bool,
    #[serde(default)]
    public_url: Option<String>,
    #[serde(default = "thirty")]
    timeout_secs: u64,
    #[serde(default = "sixteen")]
    part_mb: u64,
}

fn aws_access_key_id() -> String {
    "AWS_ACCESS_KEY_ID".to_string()
}

fn aws_secret_access_key() -> String {
    "AWS_SECRET_ACCESS_KEY".to_string()
}

fn thirty() -> u64 {
    30
}

fn sixteen() -> u64 {
    16
}

/// Deserialize `value` into `T`, with the path of the key that does not read.
fn read_at<T: serde::de::DeserializeOwned>(value: config::Value, at: &str) -> anyhow::Result<T> {
    serde_path_to_error::deserialize(value).map_err(|error| {
        let path = error.path().to_string();
        if path == "." {
            anyhow::anyhow!("config `{at}` is invalid: {}", error.inner())
        } else {
            anyhow::anyhow!("config `{at}` is invalid: `{path}`: {}", error.inner())
        }
    })
}

fn table(value: config::Value, at: &str) -> anyhow::Result<config::Map<String, config::Value>> {
    if matches!(value.kind, config::ValueKind::Nil) {
        return Ok(config::Map::new());
    }
    value
        .into_table()
        .map_err(|error| anyhow::anyhow!("config `{at}` is invalid: {error}"))
}

/// A disk name: `[a-z0-9_]`, 1 to 40 bytes (the same rule as `key::valid_disk_name`).
fn valid_disk_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Read the `storage:` section, as the config crate gives it, with the checks that do not
/// depend on the environment.
pub(crate) fn read(value: config::Value) -> anyhow::Result<StorageConfig> {
    let mut entries = table(value, "storage")?;
    let disks = entries.remove("disks");
    let base: Base = read_at(
        config::Value::new(None, config::ValueKind::Table(entries)),
        "storage",
    )?;

    let mut parsed = BTreeMap::new();
    if let Some(disks) = disks {
        for (name, value) in table(disks, "storage.disks")? {
            if !valid_disk_name(&name) {
                anyhow::bail!(
                    "config `storage.disks` is invalid: disk name `{name}` must be [a-z0-9_], \
                     1 to 40 bytes"
                );
            }
            let at = format!("storage.disks.{name}");
            let disk = read_disk(value, &at, &name)?;
            parsed.insert(name, disk);
        }
    }
    if parsed.is_empty() {
        anyhow::bail!("`storage.disks` needs at least one disk");
    }

    let default = match base.default {
        Some(default) => {
            if !parsed.contains_key(&default) {
                anyhow::bail!("`storage.default` names `{default}`, which is not in storage.disks");
            }
            default
        }
        None if parsed.len() == 1 => parsed.keys().next().cloned().unwrap_or_default(),
        None => anyhow::bail!("`storage.default` is required with more than one disk"),
    };

    if base.pending_hours < 1 {
        anyhow::bail!("storage.pending_hours must be at least 1");
    }
    if !(1..=10080).contains(&base.ticket_minutes) {
        anyhow::bail!("storage.ticket_minutes must be from 1 to 10080");
    }
    if !(2..=10080).contains(&base.url_minutes) {
        anyhow::bail!("storage.url_minutes must be from 2 to 10080");
    }
    if u64::from(base.ticket_minutes) * 60 >= u64::from(base.pending_hours) * 3600 {
        anyhow::bail!(
            "storage.ticket_minutes must be shorter than storage.pending_hours: the row of a \
             ticket must outlive its URL"
        );
    }
    if base.max_file_mb < 1 {
        anyhow::bail!("storage.max_file_mb must be at least 1");
    }
    if base.form_max_mb < 1 {
        anyhow::bail!("storage.form_max_mb must be at least 1");
    }
    if !(1..=3600).contains(&base.read_idle_secs) {
        anyhow::bail!("storage.read_idle_secs must be from 1 to 3600");
    }
    if base.open_tickets_per_user < 1 {
        anyhow::bail!("storage.open_tickets_per_user must be at least 1");
    }
    if base.upload_memory_mb < 5 {
        anyhow::bail!("storage.upload_memory_mb must be at least 5");
    }
    for (name, disk) in &parsed {
        if let DiskConfig::S3(s3) = disk
            && s3.part_mb > base.upload_memory_mb
        {
            anyhow::bail!(
                "storage.disks.{name}.part_mb ({}) must not exceed storage.upload_memory_mb ({})",
                s3.part_mb,
                base.upload_memory_mb
            );
        }
    }

    Ok(StorageConfig {
        default,
        disks: parsed,
        pending_hours: base.pending_hours,
        ticket_minutes: base.ticket_minutes,
        url_minutes: base.url_minutes,
        max_file_mb: base.max_file_mb,
        form_max_mb: base.form_max_mb,
        upload_memory_mb: base.upload_memory_mb,
        read_idle_secs: base.read_idle_secs,
        open_tickets_per_user: base.open_tickets_per_user,
    })
}

fn read_disk(value: config::Value, at: &str, name: &str) -> anyhow::Result<DiskConfig> {
    let entries = table(value, at)?;
    let Some(driver) = entries.get("driver") else {
        anyhow::bail!("config `{at}` is invalid: missing field `driver`");
    };
    let driver = driver
        .clone()
        .into_string()
        .map_err(|error| anyhow::anyhow!("config `{at}` is invalid: `driver`: {error}"))?;
    // The files of the config merge: a `production.yaml` that turns the `local` disk of
    // `default.yaml` into `s3` still carries its `root`. A key of another driver is dropped; one
    // that no driver has is still refused, so a typo stops the boot.
    let own = DRIVER_KEYS
        .iter()
        .find(|(name, _)| *name == driver)
        .map_or(&[][..], |(_, keys)| *keys);
    let mut entries = entries;
    entries.retain(|key, _| {
        key == "driver"
            || own.contains(&key.as_str())
            || !DRIVER_KEYS
                .iter()
                .any(|(_, keys)| keys.contains(&key.as_str()))
    });
    let value = config::Value::new(None, config::ValueKind::Table(entries));
    match driver.as_str() {
        "local" => {
            let keys: LocalKeys = read_at(value, at)?;
            if keys.root.trim().is_empty() {
                anyhow::bail!("config `{at}` is invalid: `root` must not be empty");
            }
            Ok(DiskConfig::Local(LocalConfig {
                root: PathBuf::from(keys.root),
                ephemeral: keys.ephemeral,
            }))
        }
        "memory" => {
            let _: MemoryKeys = read_at(value, at)?;
            Ok(DiskConfig::Memory)
        }
        "s3" => {
            let keys: S3Keys = read_at(value, at)?;
            let s3 = read_s3(keys, at)?;
            if !S3_ENABLED {
                anyhow::bail!(
                    "storage.disks.{name} uses driver s3, which needs the `s3` feature of \
                     rwfw-core"
                );
            }
            Ok(DiskConfig::S3(s3))
        }
        other => anyhow::bail!(
            "config `{at}` is invalid: `driver`: unknown driver `{other}`; it is local, s3 or \
             memory"
        ),
    }
}

fn read_s3(keys: S3Keys, at: &str) -> anyhow::Result<S3Config> {
    let bad = |message: String| anyhow::anyhow!("config `{at}` is invalid: {message}");
    check_bucket(&keys.bucket).map_err(|reason| bad(format!("`bucket`: {reason}")))?;
    if keys.region.trim().is_empty() {
        return Err(bad("`region` must not be empty".into()));
    }
    for (key, value) in [
        ("endpoint", &keys.endpoint),
        ("public_endpoint", &keys.public_endpoint),
    ] {
        if let Some(value) = value {
            check_endpoint(value).map_err(|reason| bad(format!("`{key}`: {reason}")))?;
        }
    }
    if let Some(url) = &keys.public_url {
        let parsed = reqwest::Url::parse(url)
            .map_err(|error| bad(format!("`public_url`: not a URL: {error}")))?;
        if parsed.scheme() != "https" {
            return Err(bad("`public_url` must be https".into()));
        }
    }
    if keys.public_endpoint.is_some()
        && let Some(endpoint) = &keys.endpoint
        && reqwest::Url::parse(endpoint).is_ok_and(|url| {
            url.host_str()
                .is_some_and(|host| host.ends_with(".r2.cloudflarestorage.com"))
        })
    {
        return Err(bad(
            "`public_endpoint` does not work with Cloudflare R2: its presigned URLs do not \
             work on a custom domain"
                .into(),
        ));
    }
    if !(5..=64).contains(&keys.part_mb) {
        return Err(bad("`part_mb` must be from 5 to 64".into()));
    }
    if keys.timeout_secs < 1 {
        return Err(bad("`timeout_secs` must be at least 1".into()));
    }
    for (key, value) in [
        ("access_key_id_env", &keys.access_key_id_env),
        ("secret_access_key_env", &keys.secret_access_key_env),
    ] {
        if value.trim().is_empty() {
            return Err(bad(format!("`{key}` must not be empty")));
        }
    }
    let dotted = keys.bucket.contains('.');
    let path_style = match keys.path_style {
        Some(false) if dotted => {
            return Err(bad(
                "`path_style: false` does not work with a `.` in the bucket name: the wildcard \
                 certificate covers one label"
                    .into(),
            ));
        }
        Some(value) => value,
        None => dotted || keys.endpoint.is_some(),
    };
    Ok(S3Config {
        bucket: keys.bucket,
        region: keys.region,
        endpoint: keys.endpoint,
        public_endpoint: keys.public_endpoint,
        path_style,
        access_key_id_env: keys.access_key_id_env,
        secret_access_key_env: keys.secret_access_key_env,
        direct_upload: keys.direct_upload,
        public_url: keys.public_url,
        timeout_secs: keys.timeout_secs,
        part_mb: keys.part_mb,
    })
}

/// The rules of an S3 bucket name that matter here.
fn check_bucket(bucket: &str) -> Result<(), &'static str> {
    if !(3..=63).contains(&bucket.len()) {
        return Err("a bucket name has 3 to 63 bytes");
    }
    if !bucket.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'-'
    }) {
        return Err("a bucket name is made of a-z, 0-9, `.` and `-`");
    }
    let edge = |byte: Option<&u8>| byte.is_some_and(|byte| byte.is_ascii_alphanumeric());
    if !edge(bucket.as_bytes().first()) || !edge(bucket.as_bytes().last()) {
        return Err("a bucket name starts and ends with a letter or a digit");
    }
    if bucket.contains("..") {
        return Err("a bucket name has no `..`");
    }
    if bucket.parse::<std::net::Ipv4Addr>().is_ok() {
        return Err("a bucket name must not look like an IP address");
    }
    Ok(())
}

/// `https`, or `http` only on the loopback; no path but `/`, no query.
fn check_endpoint(endpoint: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(endpoint).map_err(|error| format!("not a URL: {error}"))?;
    let host = url.host_str().unwrap_or_default();
    match url.scheme() {
        "https" => {}
        "http" if crate::mail::config::is_loopback(host) => {}
        _ => return Err("must be https (http only on the loopback)".into()),
    }
    if host.is_empty() {
        return Err("has no host".into());
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err("must have no path, query or fragment".into());
    }
    Ok(())
}

/// The checks that depend on the environment, outside the harness: the credentials' variables
/// and `memory` outside `development` and `test`.
pub(crate) fn check_environment(
    config: &StorageConfig,
    app: &crate::config::AppConfig,
) -> anyhow::Result<()> {
    // `env()` and not `is_test()`: the latter is always true in the crate's own tests.
    let env = app.env();
    let memory_allowed = env == "development" || env == "test";
    for (name, disk) in &config.disks {
        match disk {
            DiskConfig::S3(s3) => {
                for variable in [&s3.access_key_id_env, &s3.secret_access_key_env] {
                    if std::env::var(variable).map_or(true, |value| value.trim().is_empty()) {
                        anyhow::bail!(
                            "storage disk `{name}`: the variable `{variable}` is not set"
                        );
                    }
                }
            }
            DiskConfig::Memory if !memory_allowed => {
                anyhow::bail!(
                    "storage disk `{name}` is a memory disk, which is only for development and \
                     test (the environment is `{env}`)"
                );
            }
            DiskConfig::Memory | DiskConfig::Local(_) => {}
        }
    }
    Ok(())
}

/// Under the harness, every disk is a `memory` with its name.
pub(crate) fn for_harness(config: &mut StorageConfig) {
    for disk in config.disks.values_mut() {
        *disk = DiskConfig::Memory;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(yaml: &str) -> config::Value {
        config::Config::builder()
            .add_source(config::File::from_str(yaml, config::FileFormat::Yaml))
            .build()
            .unwrap()
            .get::<config::Value>("storage")
            .unwrap()
    }

    fn from_yaml(yaml: &str) -> anyhow::Result<StorageConfig> {
        read(value(yaml))
    }

    fn error(yaml: &str) -> String {
        from_yaml(yaml).unwrap_err().to_string()
    }

    /// The S3 disk `media`, with `extra` lines (indented 6) after bucket and region.
    fn s3(extra: &str) -> String {
        format!(
            "storage:\n  disks:\n    media:\n      driver: s3\n      bucket: my-bucket\n      \
             region: us-east-1\n{extra}"
        )
    }

    /// Reads the S3 keys of one disk and runs the checks, whatever the features.
    fn s3_disk(yaml: &str) -> anyhow::Result<S3Config> {
        let mut disks = table(value(yaml), "storage").unwrap();
        let disks = table(disks.remove("disks").unwrap(), "storage.disks").unwrap();
        let (_, disk) = disks.into_iter().next().unwrap();
        let keys: S3Keys = read_at(disk, "storage.disks.media")?;
        read_s3(keys, "storage.disks.media")
    }

    fn s3_error(extra: &str) -> String {
        s3_disk(&s3(extra)).unwrap_err().to_string()
    }

    fn app(env: &str) -> crate::config::AppConfig {
        crate::config::AppConfig::for_test("sqlite::memory:")
            .unwrap()
            .with_override("env", env)
            .unwrap()
    }

    const FULL: &str = "storage:
  default: files
  pending_hours: 48
  ticket_minutes: 20
  url_minutes: 30
  max_file_mb: 20
  form_max_mb: 100
  upload_memory_mb: 512
  read_idle_secs: 60
  open_tickets_per_user: 10
  disks:
    files:
      driver: local
      root: storage/files
      ephemeral: true
    scratch:
      driver: memory
";

    #[test]
    fn reads_a_full_example() {
        let config = from_yaml(FULL).unwrap();
        assert_eq!(config.default, "files");
        assert_eq!(config.pending_hours, 48);
        assert_eq!(config.ticket_minutes, 20);
        assert_eq!(config.url_minutes, 30);
        assert_eq!(config.max_file_mb, 20);
        assert_eq!(config.form_max_mb, 100);
        assert_eq!(config.upload_memory_mb, 512);
        assert_eq!(config.read_idle_secs, 60);
        assert_eq!(config.open_tickets_per_user, 10);
        assert_eq!(
            config.disks["files"],
            DiskConfig::Local(LocalConfig {
                root: PathBuf::from("storage/files"),
                ephemeral: true
            })
        );
        assert_eq!(config.disks["scratch"], DiskConfig::Memory);
        assert_eq!(config.disks["files"].driver(), "local");
    }

    #[test]
    fn the_defaults_apply() {
        let config =
            from_yaml("storage:\n  disks:\n    files: { driver: local, root: data }\n").unwrap();
        assert_eq!(config.default, "files");
        assert_eq!(config.pending_hours, 24);
        assert_eq!(config.ticket_minutes, 15);
        assert_eq!(config.url_minutes, 60);
        assert_eq!(config.max_file_mb, 10);
        assert_eq!(config.form_max_mb, 50);
        assert_eq!(config.upload_memory_mb, 256);
        assert_eq!(config.read_idle_secs, 30);
        assert_eq!(config.open_tickets_per_user, 50);
        let DiskConfig::Local(local) = &config.disks["files"] else {
            panic!()
        };
        assert!(!local.ephemeral);
    }

    #[test]
    fn numbers_from_the_environment_read_as_text() {
        let config =
            from_yaml("storage:\n  pending_hours: \"12\"\n  disks:\n    a: { driver: memory }\n")
                .unwrap();
        assert_eq!(config.pending_hours, 12);
    }

    #[test]
    fn default_is_the_only_disk() {
        let config = from_yaml("storage:\n  disks:\n    only: { driver: memory }\n").unwrap();
        assert_eq!(config.default, "only");
    }

    #[test]
    fn default_is_required_with_several_disks() {
        let message =
            error("storage:\n  disks:\n    a: { driver: memory }\n    b: { driver: memory }\n");
        assert!(
            message.contains("`storage.default` is required"),
            "{message}"
        );
    }

    #[test]
    fn default_must_name_a_disk() {
        let message = error("storage:\n  default: nope\n  disks:\n    a: { driver: memory }\n");
        assert!(message.contains("`nope`"), "{message}");
        assert!(message.contains("not in storage.disks"), "{message}");
    }

    #[test]
    fn a_section_without_disks_is_refused() {
        for yaml in ["storage:\n  pending_hours: 5\n", "storage:\n  disks: {}\n"] {
            let message = error(yaml);
            assert!(message.contains("at least one disk"), "{message}");
        }
    }

    #[test]
    fn unknown_keys_are_refused_at_both_levels() {
        let message = error("storage:\n  colour: red\n  disks:\n    a: { driver: memory }\n");
        assert!(message.contains("colour"), "{message}");
        assert!(message.contains("config `storage`"), "{message}");
        let message = error("storage:\n  disks:\n    a: { driver: local, root: x, colour: red }\n");
        assert!(message.contains("colour"), "{message}");
        assert!(message.contains("storage.disks.a"), "{message}");
        let message = error("storage:\n  disks:\n    a: { driver: memory, colour: red }\n");
        assert!(message.contains("colour"), "{message}");
    }

    /// `default.yaml` and then `production.yaml`, merged as the boot merges them.
    fn merged(base: &str, over: &str) -> anyhow::Result<StorageConfig> {
        let value = config::Config::builder()
            .add_source(config::File::from_str(base, config::FileFormat::Yaml))
            .add_source(config::File::from_str(over, config::FileFormat::Yaml))
            .build()
            .unwrap()
            .get::<config::Value>("storage")
            .unwrap();
        read(value)
    }

    #[test]
    fn another_file_changes_the_driver_and_the_keys_of_the_old_one_go() {
        let base = "storage:\n  disks:\n    files: { driver: local, root: storage/files }\n";
        // The `root` of the local disk stays in the merge, and the s3 disk does not take it.
        let to_s3 =
            "storage:\n  disks:\n    files: { driver: s3, bucket: my-bucket, region: us-east-1 }\n";
        match merged(base, to_s3) {
            Ok(config) => {
                assert!(S3_ENABLED);
                assert!(matches!(config.disks["files"], DiskConfig::S3(_)));
            }
            Err(error) => {
                assert!(!S3_ENABLED);
                assert!(
                    error.to_string().contains("needs the `s3` feature"),
                    "{error}"
                );
            }
        }
        let to_memory = "storage:\n  disks:\n    files: { driver: memory }\n";
        assert!(matches!(
            merged(base, to_memory).unwrap().disks["files"],
            DiskConfig::Memory
        ));
        // And the other way: the keys of s3 do not reach a local disk.
        let back = "storage:\n  disks:\n    files: { driver: local, root: storage/files }\n";
        let config = merged(to_s3, back).unwrap();
        assert!(matches!(config.disks["files"], DiskConfig::Local(_)));
        // A key that no driver has is still refused, after the merge too.
        let typo =
            "storage:\n  disks:\n    files: { driver: s3, bucket: b-1, region: r, rot: x }\n";
        let message = merged(base, typo).unwrap_err().to_string();
        assert!(message.contains("rot"), "{message}");
    }

    #[test]
    fn a_bad_driver_names_the_three() {
        let message = error("storage:\n  disks:\n    a: { driver: ftp }\n");
        assert!(message.contains("ftp"), "{message}");
        assert!(message.contains("local, s3 or memory"), "{message}");
        let message = error("storage:\n  disks:\n    a: { root: x }\n");
        assert!(message.contains("driver"), "{message}");
    }

    #[test]
    fn disk_names_follow_the_rule() {
        // (The config crate lower-cases keys, so an upper case name cannot reach `read`.)
        for name in ["my-disk", "a.b", "é", &"a".repeat(41)] {
            let yaml = format!("storage:\n  disks:\n    \"{name}\": {{ driver: memory }}\n");
            let message = error(&yaml);
            assert!(message.contains("must be [a-z0-9_]"), "{name}: {message}");
        }
        for name in ["a", "media_2", "0", &"a".repeat(40)] {
            let yaml = format!("storage:\n  disks:\n    \"{name}\": {{ driver: memory }}\n");
            assert!(from_yaml(&yaml).is_ok(), "{name}");
        }
    }

    #[test]
    fn the_local_root_is_required_and_not_empty() {
        let message = error("storage:\n  disks:\n    a: { driver: local }\n");
        assert!(message.contains("missing field `root`"), "{message}");
        assert!(message.contains("storage.disks.a"), "{message}");
        let message = error("storage:\n  disks:\n    a: { driver: local, root: \"  \" }\n");
        assert!(message.contains("`root` must not be empty"), "{message}");
    }

    /// `storage:` with one memory disk and the `extra` top level lines.
    fn with(extra: &str) -> String {
        format!("storage:\n  disks:\n    a: {{ driver: memory }}\n{extra}")
    }

    #[test]
    fn the_numeric_limits_have_their_bounds() {
        // (key, the value that fails, the value that passes)
        let cases: [(&str, &str, &str); 7] = [
            ("pending_hours", "0", "1"),
            ("ticket_minutes", "0", "1"),
            ("url_minutes", "1", "2"),
            ("max_file_mb", "0", "1"),
            ("form_max_mb", "0", "1"),
            ("read_idle_secs", "0", "1"),
            ("open_tickets_per_user", "0", "1"),
        ];
        for (key, bad, good) in cases {
            let message = error(&with(&format!("  {key}: {bad}\n")));
            assert!(
                message.contains(&format!("storage.{key}")),
                "{key}: {message}"
            );
            assert!(
                from_yaml(&with(&format!("  {key}: {good}\n"))).is_ok(),
                "{key}"
            );
        }
        for (key, bad, good) in [
            ("ticket_minutes", "10081", "10080"),
            ("url_minutes", "10081", "10080"),
            ("read_idle_secs", "3601", "3600"),
        ] {
            // `ticket_minutes` at 10080 needs a long enough `pending_hours`.
            let extra = |value: &str| format!("  pending_hours: 200\n  {key}: {value}\n");
            let message = error(&with(&extra(bad)));
            assert!(
                message.contains(&format!("storage.{key}")),
                "{key}: {message}"
            );
            assert!(from_yaml(&with(&extra(good))).is_ok(), "{key}");
        }
        let message = error(&with("  upload_memory_mb: 4\n"));
        assert!(message.contains("storage.upload_memory_mb"), "{message}");
        assert!(from_yaml(&with("  upload_memory_mb: 5\n")).is_ok());
    }

    #[test]
    fn the_ticket_must_be_shorter_than_the_pending_window() {
        let message = error(&with("  pending_hours: 1\n  ticket_minutes: 60\n"));
        assert!(message.contains("outlive its URL"), "{message}");
        assert!(from_yaml(&with("  pending_hours: 1\n  ticket_minutes: 59\n")).is_ok());
    }

    #[test]
    fn bucket_names_are_checked() {
        for bucket in [
            "ab",
            &"a".repeat(64),
            "My-Bucket",
            "-abc",
            "abc-",
            ".abc",
            "a..b",
            "192.168.5.4",
            "a_b",
        ] {
            let yaml = s3("").replace("my-bucket", bucket);
            let message = s3_disk(&yaml).unwrap_err().to_string();
            assert!(message.contains("`bucket`"), "{bucket}: {message}");
        }
        for bucket in ["abc", &"a".repeat(63), "my-bucket.2", "1.2.3.x"] {
            let yaml = s3("").replace("my-bucket", bucket);
            assert!(s3_disk(&yaml).is_ok(), "{bucket}");
        }
    }

    #[test]
    fn the_s3_defaults_apply() {
        let disk = s3_disk(&s3("")).unwrap();
        assert_eq!(disk.bucket, "my-bucket");
        assert_eq!(disk.endpoint, None);
        assert!(!disk.path_style);
        assert_eq!(disk.access_key_id_env, "AWS_ACCESS_KEY_ID");
        assert_eq!(disk.secret_access_key_env, "AWS_SECRET_ACCESS_KEY");
        assert!(!disk.direct_upload);
        assert_eq!(disk.timeout_secs, 30);
        assert_eq!(disk.part_mb, 16);
    }

    #[test]
    fn s3_requires_bucket_and_region() {
        let message = error("storage:\n  disks:\n    media: { driver: s3, region: us-east-1 }\n");
        assert!(message.contains("missing field `bucket`"), "{message}");
        let message = error("storage:\n  disks:\n    media: { driver: s3, bucket: abc }\n");
        assert!(message.contains("missing field `region`"), "{message}");
        let yaml = s3("").replace("us-east-1", "\"  \"");
        let message = s3_disk(&yaml).unwrap_err().to_string();
        assert!(message.contains("`region` must not be empty"), "{message}");
    }

    #[test]
    fn s3_reads_every_key() {
        let disk = s3_disk(&s3(
            "      endpoint: https://minio.example.com\n      public_endpoint: \
             https://files.example.com\n      access_key_id_env: MY_KEY\n      \
             secret_access_key_env: MY_SECRET\n      direct_upload: true\n      public_url: \
             https://cdn.example.com/\n      timeout_secs: 5\n      part_mb: 8\n",
        ))
        .unwrap();
        assert_eq!(disk.endpoint.as_deref(), Some("https://minio.example.com"));
        assert_eq!(
            disk.public_endpoint.as_deref(),
            Some("https://files.example.com")
        );
        assert_eq!(disk.access_key_id_env, "MY_KEY");
        assert_eq!(disk.secret_access_key_env, "MY_SECRET");
        assert!(disk.direct_upload);
        assert_eq!(disk.public_url.as_deref(), Some("https://cdn.example.com/"));
        assert_eq!(disk.timeout_secs, 5);
        assert_eq!(disk.part_mb, 8);
        assert!(disk.path_style);
    }

    #[test]
    fn s3_unknown_keys_are_refused() {
        let message = s3_error("      colour: red\n");
        assert!(message.contains("colour"), "{message}");
    }

    #[test]
    fn path_style_is_resolved() {
        // without endpoint: false
        assert!(!s3_disk(&s3("")).unwrap().path_style);
        // with endpoint: true
        assert!(
            s3_disk(&s3("      endpoint: https://s3.example.com\n"))
                .unwrap()
                .path_style
        );
        // explicit value wins
        assert!(
            !s3_disk(&s3(
                "      endpoint: https://s3.example.com\n      path_style: false\n"
            ))
            .unwrap()
            .path_style
        );
        assert!(s3_disk(&s3("      path_style: true\n")).unwrap().path_style);
        // a dot in the bucket forces true
        let dotted = s3("").replace("my-bucket", "my.bucket");
        assert!(s3_disk(&dotted).unwrap().path_style);
        // and an explicit false is an error
        let message = s3_disk(&format!("{dotted}      path_style: false\n"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("path_style: false"), "{message}");
        assert!(message.contains("one label"), "{message}");
    }

    #[test]
    fn endpoints_are_https_or_loopback_http() {
        for endpoint in [
            "https://s3.example.com",
            "https://s3.example.com/",
            "http://localhost:9000",
            "http://127.0.0.1:9000",
            "http://127.9.9.9",
            "http://[::1]:9000",
        ] {
            for key in ["endpoint", "public_endpoint"] {
                assert!(
                    s3_disk(&s3(&format!("      {key}: {endpoint}\n"))).is_ok(),
                    "{key} {endpoint}"
                );
            }
        }
        for endpoint in [
            "http://s3.example.com",
            "http://10.0.0.1:9000",
            "ftp://s3.example.com",
            "https://s3.example.com/bucket",
            "https://s3.example.com/?a=1",
            "not a url",
        ] {
            for key in ["endpoint", "public_endpoint"] {
                let message = s3_error(&format!("      {key}: \"{endpoint}\"\n"));
                assert!(
                    message.contains(&format!("`{key}`")),
                    "{key} {endpoint}: {message}"
                );
            }
        }
    }

    #[test]
    fn public_url_must_be_https() {
        assert!(s3_disk(&s3("      public_url: https://cdn.example.com\n")).is_ok());
        for url in ["http://cdn.example.com", "http://localhost:9000", "nope"] {
            let message = s3_error(&format!("      public_url: \"{url}\"\n"));
            assert!(message.contains("`public_url`"), "{url}: {message}");
        }
    }

    #[test]
    fn part_size_and_timeout_have_their_bounds() {
        for part in ["4", "65"] {
            let message = s3_error(&format!("      part_mb: {part}\n"));
            assert!(
                message.contains("`part_mb` must be from 5 to 64"),
                "{message}"
            );
        }
        for part in ["5", "64"] {
            assert!(s3_disk(&s3(&format!("      part_mb: {part}\n"))).is_ok());
        }
        let message = s3_error("      timeout_secs: 0\n");
        assert!(message.contains("`timeout_secs`"), "{message}");
        assert!(s3_disk(&s3("      timeout_secs: 1\n")).is_ok());
    }

    #[test]
    fn the_part_must_fit_the_upload_memory() {
        // Through `read`, with the s3 feature on, or the feature error otherwise: the part check
        // runs after the disks are read, so it needs a disk that survives them.
        let yaml = format!("{}  upload_memory_mb: 10\n", s3("      part_mb: 16\n"));
        let message = error(&yaml);
        assert!(
            message.contains("part_mb") || message.contains("`s3` feature"),
            "{message}"
        );
    }

    #[test]
    fn the_env_variable_names_are_not_empty() {
        for key in ["access_key_id_env", "secret_access_key_env"] {
            let message = s3_error(&format!("      {key}: \"\"\n"));
            assert!(message.contains(&format!("`{key}`")), "{message}");
        }
    }

    #[test]
    fn r2_refuses_a_public_endpoint() {
        let message = s3_error(
            "      endpoint: https://abc123.r2.cloudflarestorage.com\n      public_endpoint: \
             https://files.example.com\n",
        );
        assert!(message.contains("R2"), "{message}");
        // R2 without the public endpoint, and the public endpoint on another provider, are fine.
        assert!(
            s3_disk(&s3(
                "      endpoint: https://abc123.r2.cloudflarestorage.com\n"
            ))
            .is_ok()
        );
        assert!(
            s3_disk(&s3(
                "      endpoint: https://minio.example.com\n      public_endpoint: \
                 https://files.example.com\n"
            ))
            .is_ok()
        );
    }

    #[cfg(not(feature = "s3"))]
    #[test]
    fn an_s3_disk_needs_the_feature() {
        let message = error(&s3(""));
        assert_eq!(
            message,
            "storage.disks.media uses driver s3, which needs the `s3` feature of rwfw-core"
        );
    }

    #[test]
    fn the_harness_turns_every_disk_into_memory() {
        let mut config = from_yaml(FULL).unwrap();
        for_harness(&mut config);
        assert!(
            config
                .disks
                .values()
                .all(|disk| *disk == DiskConfig::Memory)
        );
    }

    fn unique(prefix: &str) -> String {
        format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
    }

    fn s3_config(access: &str, secret: &str) -> StorageConfig {
        let disk = S3Config {
            bucket: "my-bucket".into(),
            region: "us-east-1".into(),
            endpoint: None,
            public_endpoint: None,
            path_style: false,
            access_key_id_env: access.into(),
            secret_access_key_env: secret.into(),
            direct_upload: false,
            public_url: None,
            timeout_secs: 30,
            part_mb: 16,
        };
        StorageConfig {
            default: "media".into(),
            disks: BTreeMap::from([("media".to_string(), DiskConfig::S3(disk))]),
            pending_hours: 24,
            ticket_minutes: 15,
            url_minutes: 60,
            max_file_mb: 10,
            form_max_mb: 50,
            upload_memory_mb: 256,
            read_idle_secs: 30,
            open_tickets_per_user: 50,
        }
    }

    #[test]
    fn the_environment_check_wants_both_variables() {
        let access = unique("RWFW_TEST_STORAGE_KEY");
        let secret = unique("RWFW_TEST_STORAGE_SECRET");
        let config = s3_config(&access, &secret);
        let app = app("production");

        let message = check_environment(&config, &app).unwrap_err().to_string();
        assert!(
            message.contains("media") && message.contains(&access),
            "{message}"
        );

        // SAFETY: the names are unique to this test; no other thread reads them.
        unsafe { std::env::set_var(&access, "key") };
        let message = check_environment(&config, &app).unwrap_err().to_string();
        assert!(message.contains(&secret), "{message}");

        unsafe { std::env::set_var(&secret, "  ") };
        assert!(check_environment(&config, &app).is_err());

        unsafe { std::env::set_var(&secret, "secret") };
        assert!(check_environment(&config, &app).is_ok());
        unsafe {
            std::env::remove_var(&access);
            std::env::remove_var(&secret);
        }
    }

    #[test]
    fn memory_is_only_for_development_and_test() {
        let config = from_yaml("storage:\n  disks:\n    a: { driver: memory }\n").unwrap();
        let message = check_environment(&config, &app("production"))
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("only for development and test"),
            "{message}"
        );
        assert!(check_environment(&config, &app("development")).is_ok());
        assert!(check_environment(&config, &app("test")).is_ok());
        let local = from_yaml("storage:\n  disks:\n    a: { driver: local, root: x }\n").unwrap();
        assert!(check_environment(&local, &app("production")).is_ok());
    }
}
