//! `storage:check [<disk>]`, as `<app> __rwfw storage:check` (`rwfw storage check` hands it
//! over): it talks to each disk's provider, so a credential that cannot delete, or a wrong CORS,
//! shows here and not in a user's first upload (section 16 of the spec).

use anyhow::Context;
use axum::body::Bytes;
use futures_util::StreamExt;
use sea_orm::DatabaseConnection;

use super::config::DiskConfig;
use super::driver::{Driver, Write};
use crate::clock::Clock;
use crate::config::AppConfig;
use crate::services::Args;

/// The commands, for `command.rs`.
pub(crate) const COMMANDS: [&str; 1] = ["storage:check"];

/// Run `command` (one of [`COMMANDS`]) with its arguments.
pub(crate) async fn run(
    command: &str,
    args: &[String],
    config: &AppConfig,
    out: &mut impl std::io::Write,
) -> anyhow::Result<()> {
    let args = Args::parse(command, args, &[])?;
    args.at_most(command, 1, "[<disk>]")?;
    let db = crate::db::connect(config).await?;
    let result = check(
        &db,
        args.positional.first().map(String::as_str),
        config,
        out,
    )
    .await;
    let _ = db.close().await;
    result
}

/// Check `only`, or every disk: the boot's checks (the local disk's identity among them), then
/// a probe written, read and deleted.
pub(crate) async fn check(
    db: &DatabaseConnection,
    only: Option<&str>,
    config: &AppConfig,
    out: &mut impl std::io::Write,
) -> anyhow::Result<()> {
    let storage = super::boot::setup(config, db, Clock::current()).await?;
    let Ok(shared) = storage.shared() else {
        anyhow::bail!("storage is not configured: the config has no `storage:` section");
    };
    let names: Vec<String> = match only {
        Some(name) if shared.disks.contains_key(name) => vec![name.to_string()],
        Some(name) => anyhow::bail!("storage has no disk `{name}`"),
        None => shared.disks.keys().cloned().collect(),
    };
    let origin = config.app_url().as_deref().and_then(origin_of);
    let mut failed = 0;
    for name in &names {
        let disk = &shared.config.disks[name];
        let driver = shared.driver(name)?;
        match probe(driver.as_ref(), disk, origin.as_deref()).await {
            Ok(steps) => writeln!(out, "{name} ({}): {}", disk.driver(), steps.join(", "))?,
            Err(error) => {
                failed += 1;
                writeln!(out, "{name} ({}): FAILED: {error:#}", disk.driver())?;
            }
        }
    }
    if failed > 0 {
        anyhow::bail!("{failed} of {} disk(s) failed the check", names.len());
    }
    Ok(())
}

/// The steps of one disk, each `.. ok`.
pub(crate) async fn probe(
    driver: &dyn Driver,
    disk: &DiskConfig,
    origin: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    let mut steps = Vec::new();
    #[cfg(feature = "s3")]
    if let Some(s3) = driver.as_s3() {
        s3.head_bucket().await.context("the HEAD of the bucket")?;
        steps.push("bucket ok".to_string());
    }
    let key = format!("rwfw-check/{}.txt", uuid::Uuid::new_v4().simple());
    let text = format!("rwfw storage:check {}\n", chrono::Utc::now().to_rfc3339());
    let body =
        futures_util::stream::once(std::future::ready(Ok(Bytes::from(text.clone())))).boxed();
    let write = Write {
        content_type: "text/plain".to_string(),
        attachment: true,
        exclusive: true,
        note: None,
    };
    driver
        .create(&key, body, &write)
        .await
        .context("writing the probe")?;
    steps.push("write ok".to_string());
    let read = async { driver.get(&key, None).await?.bytes(4096).await }.await;
    match read {
        Ok(bytes) if bytes == text.as_bytes() => steps.push("read ok".to_string()),
        other => {
            let _ = driver.delete(&key).await;
            return Err(match other {
                Err(error) => anyhow::Error::from(error).context("reading the probe"),
                Ok(_) => anyhow::anyhow!("the probe read back other bytes"),
            });
        }
    }
    driver.delete(&key).await.context("deleting the probe")?;
    if driver
        .head(&key)
        .await
        .context("deleting the probe")?
        .is_some()
    {
        anyhow::bail!("the probe {key} is still there after the delete");
    }
    steps.push("delete ok".to_string());
    match disk {
        DiskConfig::Local(_) => steps.push("identity ok".to_string()),
        #[cfg(feature = "s3")]
        DiskConfig::S3(config) if config.direct_upload => match (driver.as_s3(), origin) {
            (Some(s3), Some(origin)) => {
                s3.preflight(origin)
                    .await
                    .with_context(|| format!("the CORS preflight of a PUT from {origin}"))?;
                steps.push("cors ok".to_string());
            }
            _ => anyhow::bail!("direct_upload needs app.url, the origin of the browser's PUT"),
        },
        _ => {}
    }
    #[cfg(not(feature = "s3"))]
    let _ = origin;
    Ok(steps)
}

/// `scheme://host[:port]` of `url`.
fn origin_of(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    Some(url.origin().ascii_serialization()).filter(|origin| origin != "null")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_origin_of_the_app_url() {
        assert_eq!(
            origin_of("https://shop.example.com/app/").as_deref(),
            Some("https://shop.example.com")
        );
        assert_eq!(
            origin_of("http://localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(origin_of("not a url"), None);
    }

    #[tokio::test]
    async fn the_check_of_a_local_disk() {
        let root = std::env::temp_dir().join(format!("rwfw-check-{}", uuid::Uuid::new_v4()));
        let config = AppConfig::for_test("sqlite::memory:")
            .unwrap()
            .outside_the_harness()
            .with_override("env", "development")
            .unwrap()
            .with_override("storage.disks.files.driver", "local")
            .unwrap()
            .with_override("storage.disks.files.root", root.to_str().unwrap())
            .unwrap();
        let db = crate::db::connect_url_with("sqlite::memory:", None)
            .await
            .unwrap();
        crate::migration::run_pending_migrations(&db, &[])
            .await
            .unwrap();
        let mut out = Vec::new();
        check(&db, None, &config, &mut out).await.unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            out,
            "files (local): write ok, read ok, delete ok, identity ok\n"
        );
        // Nothing left of the probe.
        assert!(
            std::fs::read_dir(root.join("rwfw-check"))
                .map(|entries| entries.count() == 0)
                .unwrap_or(true)
        );
        let error = check(&db, Some("media"), &config, &mut Vec::new())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "storage has no disk `media`");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn without_the_section_the_check_says_so() {
        let config = AppConfig::for_test("sqlite::memory:")
            .unwrap()
            .outside_the_harness();
        let db = crate::db::connect_url_with("sqlite::memory:", None)
            .await
            .unwrap();
        let error = check(&db, None, &config, &mut Vec::new())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not configured"), "{error}");
    }
}
