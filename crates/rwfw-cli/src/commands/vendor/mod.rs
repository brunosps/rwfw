//! `rwfw vendor`: third-party JavaScript and CSS from jsDelivr, pinned in `web/vendor.lock` with
//! the SHA-384 of each copy (docs/FRONTEND.md, "Third-party JavaScript").

mod add;
mod dedupe;
mod jsdelivr;
mod lock;
mod range;
mod refs;
mod verify;

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// The app's `web/` folder: `--web`, else `crates/app/web` (a generated app), else
/// `crates/rwfw-app/web` (the RWFW repository).
fn web_dir(web: Option<&Path>) -> Result<PathBuf> {
    if let Some(web) = web {
        if !web.is_dir() {
            bail!("{} is not a folder", web.display());
        }
        return Ok(web.to_path_buf());
    }
    for candidate in ["crates/app/web", "crates/rwfw-app/web"] {
        let path = PathBuf::from(candidate);
        if path.is_dir() {
            return Ok(path);
        }
    }
    bail!("no crates/app/web here; run this from the app's folder, or pass --web <folder>")
}

pub async fn add(package: &str, file: Option<&str>, web: Option<&Path>) -> Result<()> {
    add::add(package, file, &web_dir(web)?).await
}

pub fn remove(package: &str, web: Option<&Path>) -> Result<()> {
    add::remove(package, &web_dir(web)?)
}

pub async fn verify(remote: bool, web: Option<&Path>) -> Result<()> {
    verify::verify(&web_dir(web)?, remote).await
}
