//! The `local` disk: a folder of the server (section 15 of the spec).

use std::fs;
use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::StorageError;
use super::driver::{Driver, Write};
use super::read::{ByteRange, ByteStream, Entry, Listing, Metadata, Object};
use super::types;

/// Where the writes are staged, below the root.
const TMP_DIR: &str = ".rwfw-tmp";

/// How long a `list` walks before it returns what it has.
const WALK_BUDGET: Duration = Duration::from_secs(5);

/// A folder: `root` is absolute and exists (the boot resolved it).
#[derive(Debug)]
pub(crate) struct Local {
    root: PathBuf,
}

impl Local {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::Io(io::Error::new(io::ErrorKind::InvalidInput, message.into()))
}

fn denied(path: &Path) -> StorageError {
    StorageError::Io(io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "storage: `{}` is a symbolic link; no link is followed below the disk's root",
            path.display()
        ),
    ))
}

/// The path of a key under `root`. The key is already valid; this only makes sure the path
/// cannot leave the root.
fn target_of(root: &Path, key: &str) -> Result<PathBuf, StorageError> {
    if key.is_empty()
        || key
            .split('/')
            .any(|segment| segment.is_empty() || segment.starts_with('.') || segment.contains('\\'))
    {
        return Err(invalid(format!(
            "storage: `{key}` is not a key of the local disk"
        )));
    }
    Ok(root.join(key))
}

/// Whether an error says a path component is not a directory.
fn not_a_directory(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotADirectory || error.raw_os_error() == Some(20)
}

/// Whether an error is a link between devices (`EXDEV`).
fn crosses_devices(error: &io::Error) -> bool {
    error.raw_os_error() == Some(18)
}

/// Every existing component from the root down to the target must be a real file or folder.
fn ensure_no_symlink(root: &Path, key: &str) -> Result<(), StorageError> {
    let mut path = root.to_path_buf();
    for segment in key.split('/') {
        path.push(segment);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(denied(&path)),
            Ok(meta) if !meta.is_dir() => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound || not_a_directory(&error) => {
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn make_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn open_new(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn sync_dir(path: &Path) {
    if let Ok(dir) = fs::File::open(path) {
        let _ = dir.sync_all();
    }
}

/// Create the parents of `key` below `root`, one by one, and say which were created. A file in
/// the way is a [`StorageError::KeyConflict`].
fn make_parents(root: &Path, key: &str) -> Result<Vec<PathBuf>, StorageError> {
    let mut created = Vec::new();
    let mut path = root.to_path_buf();
    let segments: Vec<&str> = key.split('/').collect();
    for segment in &segments[..segments.len() - 1] {
        path.push(segment);
        loop {
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_symlink() => return Err(denied(&path)),
                Ok(meta) if meta.is_dir() => break,
                Ok(_) => return Err(StorageError::KeyConflict(key.to_string())),
                Err(error) if error.kind() == io::ErrorKind::NotFound => match make_dir(&path) {
                    Ok(()) => {
                        created.push(path.clone());
                        break;
                    }
                    // Someone else created it between the check and now: look again.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) if not_a_directory(&error) => {
                        return Err(StorageError::KeyConflict(key.to_string()));
                    }
                    Err(error) => return Err(error.into()),
                },
                Err(error) if not_a_directory(&error) => {
                    return Err(StorageError::KeyConflict(key.to_string()));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(created)
}

/// Hard-link the staged file at the target, never overwriting, and make it durable.
fn publish(root: &Path, key: &str, temp: &Path, target: &Path) -> Result<(), StorageError> {
    let mut created = make_parents(root, key)?;
    let mut retried = false;
    loop {
        match fs::hard_link(temp, target) {
            Ok(()) => break,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                match fs::symlink_metadata(target) {
                    Ok(meta) if meta.is_dir() => {
                        // An empty folder left behind by a delete is not a conflict.
                        if !retried && fs::remove_dir(target).is_ok() {
                            retried = true;
                            continue;
                        }
                        return Err(StorageError::KeyConflict(key.to_string()));
                    }
                    _ => return Err(StorageError::Exists(key.to_string())),
                }
            }
            Err(error) if not_a_directory(&error) => {
                return Err(StorageError::KeyConflict(key.to_string()));
            }
            // A concurrent delete removed an empty parent: make it again, once.
            Err(error) if error.kind() == io::ErrorKind::NotFound && !retried => {
                retried = true;
                created.extend(make_parents(root, key)?);
            }
            Err(error) if crosses_devices(&error) => {
                return Err(StorageError::Io(io::Error::other(format!(
                    "storage: cannot link `{key}` into the disk: a mount below the root is not supported ({error})"
                ))));
            }
            Err(error) => return Err(error.into()),
        }
    }
    if let Some(parent) = target.parent() {
        sync_dir(parent);
    }
    for dir in created.iter().rev() {
        sync_dir(dir);
        if let Some(parent) = dir.parent() {
            sync_dir(parent);
        }
    }
    Ok(())
}

fn modified_of(meta: &fs::Metadata) -> io::Result<SystemTime> {
    meta.modified()
}

fn metadata_of(key: &str, meta: &fs::Metadata) -> io::Result<Metadata> {
    let modified = modified_of(meta)?;
    let nanos = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(meta);
    #[cfg(not(unix))]
    let inode = 0u64;
    let size = meta.len();
    Ok(Metadata {
        size,
        content_type: types::served_type(&types::type_of_key(key)).to_string(),
        etag: format!("{size:x}-{nanos:x}-{inode:x}"),
        last_modified: DateTime::<Utc>::from(modified),
    })
}

/// The target's file metadata, `None` when there is no file (a folder is none).
fn stat(root: &Path, key: &str) -> Result<Option<fs::Metadata>, StorageError> {
    let target = target_of(root, key)?;
    ensure_no_symlink(root, key)?;
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_file() => Ok(Some(meta)),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound || not_a_directory(&error) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

async fn blocking<T, F>(work: F) -> Result<T, StorageError>
where
    F: FnOnce() -> Result<T, StorageError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| StorageError::Io(io::Error::other(error)))?
}

/// The state of a `list` walk.
struct Walk<'a> {
    prefix: &'a str,
    after: Option<&'a str>,
    limit: usize,
    deadline: Instant,
    entries: Vec<Entry>,
    /// There is at least one more entry past `limit`.
    more: bool,
    timed_out: bool,
}

impl Walk<'_> {
    fn done(&self) -> bool {
        self.more || self.timed_out
    }

    /// Walk `dir`, whose keys start with `rel` (empty for the root, else ending in `/`).
    fn visit(&mut self, dir: &Path, rel: &str) {
        let Ok(read) = fs::read_dir(dir) else { return };
        // Children in the byte order of the keys below them: a folder sorts as `name/`.
        let mut children: Vec<(String, String, bool)> = Vec::new();
        for child in read.flatten() {
            let Ok(name) = child.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Ok(kind) = child.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                children.push((format!("{name}/"), name, true));
            } else if kind.is_file() {
                children.push((name.clone(), name, false));
            }
        }
        children.sort();

        for (sort_key, name, is_dir) in children {
            if Instant::now() > self.deadline {
                self.timed_out = true;
            }
            if self.done() {
                return;
            }
            let key = format!("{rel}{sort_key}");
            if is_dir {
                let may_hold_prefix = key.starts_with(self.prefix) || self.prefix.starts_with(&key);
                let all_before_after = self
                    .after
                    .is_some_and(|after| after > key.as_str() && !after.starts_with(&key));
                if may_hold_prefix && !all_before_after {
                    self.visit(&dir.join(&name), &key);
                }
            } else {
                if !key.starts_with(self.prefix)
                    || self.after.is_some_and(|after| key.as_str() <= after)
                {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(dir.join(&name)) else {
                    continue;
                };
                let Ok(modified) = meta.modified() else {
                    continue;
                };
                if self.entries.len() == self.limit {
                    self.more = true;
                    return;
                }
                self.entries.push(Entry {
                    key,
                    size: meta.len(),
                    last_modified: DateTime::<Utc>::from(modified),
                });
            }
        }
    }
}

#[async_trait::async_trait]
impl Driver for Local {
    async fn create(
        &self,
        key: &str,
        mut body: ByteStream,
        _write: &Write,
    ) -> Result<(), StorageError> {
        let root = self.root.clone();
        let key = key.to_string();
        let target = target_of(&root, &key)?;

        // The staging file, created before the first byte is read.
        let temp = {
            let (root, key) = (root.clone(), key.clone());
            blocking(move || {
                ensure_no_symlink(&root, &key)?;
                let dir = root.join(TMP_DIR);
                match fs::symlink_metadata(&dir) {
                    Ok(meta) if meta.file_type().is_symlink() => return Err(denied(&dir)),
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => match make_dir(&dir) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error.into()),
                    },
                    Err(error) => return Err(error.into()),
                }
                let temp = dir.join(uuid::Uuid::new_v4().to_string());
                let file = open_new(&temp)?;
                Ok((temp, file))
            })
            .await?
        };
        let (temp, file) = temp;
        let mut file = tokio::fs::File::from_std(file);

        let written: Result<(), StorageError> = async {
            while let Some(chunk) = body.next().await {
                file.write_all(&chunk?).await?;
            }
            file.flush().await?;
            file.sync_all().await?;
            Ok(())
        }
        .await;
        drop(file);

        let result = match written {
            Ok(()) => {
                let (temp, target) = (temp.clone(), target.clone());
                blocking(move || publish(&root, &key, &temp, &target)).await
            }
            Err(error) => Err(error),
        };
        let _ = tokio::fs::remove_file(&temp).await;
        result
    }

    async fn head(&self, key: &str) -> Result<Option<Metadata>, StorageError> {
        let (root, key) = (self.root.clone(), key.to_string());
        blocking(move || match stat(&root, &key)? {
            Some(meta) => Ok(Some(metadata_of(&key, &meta)?)),
            None => Ok(None),
        })
        .await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Object, StorageError> {
        let (root, key) = (self.root.clone(), key.to_string());
        let (metadata, file) = blocking(move || {
            if stat(&root, &key)?.is_none() {
                return Err(StorageError::NotFound(key));
            }
            let file = match fs::File::open(target_of(&root, &key)?) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(StorageError::NotFound(key));
                }
                Err(error) => return Err(error.into()),
            };
            // The size and the time of the file opened, not of one that was swapped meanwhile.
            let metadata = metadata_of(&key, &file.metadata()?)?;
            Ok((metadata, file))
        })
        .await?;

        let mut file = tokio::fs::File::from_std(file);
        let range = range.and_then(|range| range.resolve(metadata.size));
        let length = match &range {
            Some(range) => {
                file.seek(SeekFrom::Start(range.start)).await?;
                range.end - range.start
            }
            None => metadata.size,
        };
        let body = tokio_util::io::ReaderStream::new(file.take(length))
            .map(|chunk| chunk.map_err(StorageError::Io))
            .boxed();
        Ok(Object::new(metadata, range, body))
    }

    async fn list(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Listing, StorageError> {
        if limit == 0 {
            return Ok(Listing::default());
        }
        let root = self.root.clone();
        let (prefix, after) = (prefix.to_string(), after.map(str::to_string));
        blocking(move || {
            let mut walk = Walk {
                prefix: &prefix,
                after: after.as_deref(),
                limit,
                deadline: Instant::now() + WALK_BUDGET,
                entries: Vec::new(),
                more: false,
                timed_out: false,
            };
            walk.visit(&root, "");
            let next = if walk.more || walk.timed_out {
                walk.entries.last().map(|entry| entry.key.clone())
            } else {
                None
            };
            Ok(Listing {
                entries: walk.entries,
                next,
            })
        })
        .await
    }

    async fn delete(&self, key: &str) -> Result<bool, StorageError> {
        let (root, key) = (self.root.clone(), key.to_string());
        blocking(move || {
            let target = target_of(&root, &key)?;
            if stat(&root, &key)?.is_none() {
                return Ok(false);
            }
            match fs::remove_file(&target) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(error.into()),
            }
            // The folders the object leaves empty, best effort, never the root.
            let mut dir = target.parent();
            while let Some(path) = dir {
                if path == root || !path.starts_with(&root) || fs::remove_dir(path).is_err() {
                    break;
                }
                dir = path.parent();
            }
            Ok(true)
        })
        .await
    }

    async fn sweep_temporary(&self, older_than: Duration) -> Result<(), StorageError> {
        let dir = self.root.join(TMP_DIR);
        blocking(move || {
            let read = match fs::read_dir(&dir) {
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error.into()),
            };
            for entry in read.flatten() {
                let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                let old = meta
                    .modified()
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > older_than);
                if old {
                    let _ = fs::remove_file(entry.path());
                }
            }
            Ok(())
        })
        .await
    }
}

/// The file system type of the mount `path` lives on, from the text of `/proc/self/mountinfo`:
/// the mount with the longest mount point that is a path-prefix of `path`.
pub(crate) fn mount_fs_type(mountinfo: &str, path: &Path) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for line in mountinfo.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(separator) = fields.iter().position(|field| *field == "-") else {
            continue;
        };
        if separator < 6 {
            continue;
        }
        let (Some(mount_point), Some(fs_type)) = (fields.get(4), fields.get(separator + 1)) else {
            continue;
        };
        let mount_point = unescape_mount(mount_point);
        if !path.starts_with(Path::new(&mount_point)) {
            continue;
        }
        let depth = Path::new(&mount_point).components().count();
        // On a tie the later line is the one on top.
        if best
            .as_ref()
            .is_none_or(|(best_depth, _)| depth >= *best_depth)
        {
            best = Some((depth, (*fs_type).to_string()));
        }
    }
    best.map(|(_, fs_type)| fs_type)
}

/// `\040` (space), `\011` (tab), `\012` (newline), `\134` (backslash) and any other `\ooo`.
fn unescape_mount(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let octal = (bytes[at] == b'\\' && at + 3 < bytes.len())
            .then(|| &raw[at + 1..at + 4])
            .filter(|digits| digits.bytes().all(|b| (b'0'..=b'7').contains(&b)))
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        match octal {
            Some(byte) => {
                out.push(byte);
                at += 4;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The boot's part: make the root absolute, create it (0700) when missing, resolve its links,
/// and prove it takes a file. Returns the canonical path.
pub(crate) async fn prepare_root(root: &Path) -> io::Result<PathBuf> {
    let root = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()?.join(root)
    };
    tokio::task::spawn_blocking(move || {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&root)?;
        let root = fs::canonicalize(&root)?;
        let probe = root.join(format!(".rwfw-probe-{}", uuid::Uuid::new_v4()));
        let mut file = open_new(&probe)?;
        let written = io::Write::write_all(&mut file, b"rwfw");
        drop(file);
        fs::remove_file(&probe)?;
        written?;
        Ok(root)
    })
    .await
    .map_err(io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("rwfw-local-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Dir(fs::canonicalize(path).unwrap())
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write() -> Write {
        Write {
            content_type: "application/octet-stream".to_string(),
            attachment: false,
            exclusive: false,
            note: None,
        }
    }

    fn stream(chunks: &[&'static [u8]]) -> ByteStream {
        let items: Vec<Result<Bytes, StorageError>> = chunks
            .iter()
            .map(|chunk| Ok(Bytes::from_static(chunk)))
            .collect();
        futures_util::stream::iter(items).boxed()
    }

    async fn put(disk: &Local, key: &str, data: &'static [u8]) -> Result<(), StorageError> {
        disk.create(key, stream(&[data]), &write()).await
    }

    async fn read(
        disk: &Local,
        key: &str,
        range: Option<ByteRange>,
    ) -> (Option<std::ops::Range<u64>>, Bytes) {
        let object = disk.get(key, range).await.unwrap();
        let range = object.range();
        (range, object.bytes(u64::MAX).await.unwrap())
    }

    async fn keys(
        disk: &Local,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> (Vec<String>, Option<String>) {
        let listing = disk.list(prefix, after, limit).await.unwrap();
        (
            listing.entries.into_iter().map(|e| e.key).collect(),
            listing.next,
        )
    }

    fn temp_files(dir: &Dir) -> usize {
        fs::read_dir(dir.0.join(TMP_DIR)).map_or(0, Iterator::count)
    }

    fn disk() -> (Dir, Local) {
        let dir = Dir::new();
        let local = Local::new(dir.0.clone());
        (dir, local)
    }

    #[tokio::test]
    async fn create_then_head_and_get_the_whole_object() {
        let (dir, disk) = disk();
        disk.create("docs/a.png", stream(&[b"hel", b"lo"]), &write())
            .await
            .unwrap();
        assert_eq!(fs::read(dir.0.join("docs/a.png")).unwrap(), b"hello");
        let head = disk.head("docs/a.png").await.unwrap().unwrap();
        assert_eq!(head.size, 5);
        assert_eq!(head.content_type, "image/png");
        assert_eq!(head.etag.matches('-').count(), 2);
        let (range, bytes) = read(&disk, "docs/a.png", None).await;
        assert_eq!(range, None);
        assert_eq!(&bytes[..], b"hello");
        assert_eq!(temp_files(&dir), 0);
        assert_eq!(disk.root(), dir.0);
    }

    #[tokio::test]
    async fn head_of_a_missing_key_or_a_folder_is_none_and_get_is_not_found() {
        let (_dir, disk) = disk();
        put(&disk, "a/b", b"x").await.unwrap();
        assert!(disk.head("nope").await.unwrap().is_none());
        assert!(disk.head("a").await.unwrap().is_none());
        assert!(disk.head("a/b/c").await.unwrap().is_none());
        assert!(matches!(
            disk.get("nope", None).await,
            Err(StorageError::NotFound(key)) if key == "nope"
        ));
        assert!(matches!(
            disk.get("a", None).await,
            Err(StorageError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn get_reads_each_form_of_range() {
        let (_dir, disk) = disk();
        put(&disk, "r", b"0123456789").await.unwrap();
        let (range, bytes) = read(&disk, "r", Some(ByteRange::FromTo(2, 4))).await;
        assert_eq!((range, &bytes[..]), (Some(2..5), &b"234"[..]));
        let (range, bytes) = read(&disk, "r", Some(ByteRange::From(7))).await;
        assert_eq!((range, &bytes[..]), (Some(7..10), &b"789"[..]));
        let (range, bytes) = read(&disk, "r", Some(ByteRange::Last(2))).await;
        assert_eq!((range, &bytes[..]), (Some(8..10), &b"89"[..]));
        let (range, bytes) = read(&disk, "r", Some(ByteRange::FromTo(8, 100))).await;
        assert_eq!((range, &bytes[..]), (Some(8..10), &b"89"[..]));
    }

    #[tokio::test]
    async fn a_range_covering_no_byte_reads_the_whole_object() {
        let (_dir, disk) = disk();
        put(&disk, "r", b"0123456789").await.unwrap();
        let (range, bytes) = read(&disk, "r", Some(ByteRange::From(10))).await;
        assert_eq!((range, &bytes[..]), (None, &b"0123456789"[..]));
        let (range, bytes) = read(&disk, "r", Some(ByteRange::Last(0))).await;
        assert_eq!((range, &bytes[..]), (None, &b"0123456789"[..]));
    }

    #[tokio::test]
    async fn an_empty_object_can_be_created_and_read() {
        let (_dir, disk) = disk();
        disk.create("empty", stream(&[]), &write()).await.unwrap();
        assert_eq!(disk.head("empty").await.unwrap().unwrap().size, 0);
        let (range, bytes) = read(&disk, "empty", None).await;
        assert_eq!((range, bytes.len()), (None, 0));
    }

    #[tokio::test]
    async fn create_twice_is_exists_and_keeps_the_first_content() {
        let (dir, disk) = disk();
        put(&disk, "k", b"first").await.unwrap();
        assert!(matches!(
            put(&disk, "k", b"second").await,
            Err(StorageError::Exists(key)) if key == "k"
        ));
        assert_eq!(fs::read(dir.0.join("k")).unwrap(), b"first");
        assert_eq!(temp_files(&dir), 0);
    }

    #[tokio::test]
    async fn a_key_cannot_be_inside_an_object() {
        let (dir, disk) = disk();
        put(&disk, "a", b"x").await.unwrap();
        assert!(matches!(
            put(&disk, "a/b", b"y").await,
            Err(StorageError::KeyConflict(key)) if key == "a/b"
        ));
        assert!(matches!(
            put(&disk, "a/b/c", b"y").await,
            Err(StorageError::KeyConflict(_))
        ));
        assert_eq!(fs::read(dir.0.join("a")).unwrap(), b"x");
        assert_eq!(temp_files(&dir), 0);
    }

    #[tokio::test]
    async fn a_key_cannot_be_a_folder_of_another_key() {
        let (dir, disk) = disk();
        put(&disk, "a/b", b"x").await.unwrap();
        assert!(matches!(
            put(&disk, "a", b"y").await,
            Err(StorageError::KeyConflict(key)) if key == "a"
        ));
        assert!(dir.0.join("a").is_dir());
        assert_eq!(temp_files(&dir), 0);
        put(&disk, "a.c", b"z").await.unwrap();
    }

    #[tokio::test]
    async fn an_empty_folder_left_behind_does_not_conflict() {
        let (dir, disk) = disk();
        fs::create_dir(dir.0.join("a")).unwrap();
        put(&disk, "a", b"x").await.unwrap();
        assert_eq!(fs::read(dir.0.join("a")).unwrap(), b"x");
    }

    #[tokio::test]
    async fn a_stream_error_aborts_and_leaves_nothing() {
        let (dir, disk) = disk();
        let items: Vec<Result<Bytes, StorageError>> = vec![
            Ok(Bytes::from_static(b"abc")),
            Err(StorageError::TooLarge { max: 3 }),
        ];
        let result = disk
            .create("d/k", futures_util::stream::iter(items).boxed(), &write())
            .await;
        assert!(matches!(result, Err(StorageError::TooLarge { max: 3 })));
        assert!(!dir.0.join("d/k").exists());
        assert!(disk.head("d/k").await.unwrap().is_none());
        assert_eq!(temp_files(&dir), 0);
    }

    #[tokio::test]
    async fn list_follows_the_byte_order_of_the_keys() {
        let (_dir, disk) = disk();
        for key in ["a0", "a/b", "a-b", "a.c", "a/a", "b"] {
            put(&disk, key, b"x").await.unwrap();
        }
        let (found, next) = keys(&disk, "", None, 100).await;
        assert_eq!(found, ["a-b", "a.c", "a/a", "a/b", "a0", "b"]);
        assert_eq!(next, None);
    }

    #[tokio::test]
    async fn list_filters_by_prefix_after_and_limit() {
        let (_dir, disk) = disk();
        for key in ["a/1", "a/2", "a/3", "ab", "b/1"] {
            put(&disk, key, b"x").await.unwrap();
        }
        let (found, next) = keys(&disk, "a/", None, 100).await;
        assert_eq!(found, ["a/1", "a/2", "a/3"]);
        assert_eq!(next, None);

        // A plain string prefix, not segment-aware.
        let (found, _) = keys(&disk, "a", None, 100).await;
        assert_eq!(found, ["a/1", "a/2", "a/3", "ab"]);
        let (found, _) = keys(&disk, "a/2", None, 100).await;
        assert_eq!(found, ["a/2"]);

        let (found, next) = keys(&disk, "a/", None, 2).await;
        assert_eq!(found, ["a/1", "a/2"]);
        assert_eq!(next.as_deref(), Some("a/2"));

        let (found, next) = keys(&disk, "a/", next.as_deref(), 2).await;
        assert_eq!(found, ["a/3"]);
        assert_eq!(next, None);

        // Exactly `limit` entries left: nothing more, so no `next`.
        let (found, next) = keys(&disk, "a/", Some("a/1"), 2).await;
        assert_eq!(found, ["a/2", "a/3"]);
        assert_eq!(next, None);

        // `after` inside a folder skips the folders before it.
        let (found, _) = keys(&disk, "", Some("a/3"), 100).await;
        assert_eq!(found, ["ab", "b/1"]);
        let (found, _) = keys(&disk, "b/", Some("a"), 100).await;
        assert_eq!(found, ["b/1"]);
    }

    #[tokio::test]
    async fn list_pages_through_everything_in_order() {
        let (_dir, disk) = disk();
        let all = ["a-b", "a.c", "a/a", "a/b", "a0", "b/c/d"];
        for key in all {
            put(&disk, key, b"x").await.unwrap();
        }
        let mut seen = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let (found, next) = keys(&disk, "", after.as_deref(), 2).await;
            seen.extend(found);
            match next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, all);
    }

    #[tokio::test]
    async fn list_skips_the_temporary_and_hidden_names_and_symlinks() {
        let (dir, disk) = disk();
        put(&disk, "k", b"x").await.unwrap();
        fs::create_dir_all(dir.0.join(TMP_DIR)).unwrap();
        fs::write(dir.0.join(TMP_DIR).join("staged"), b"x").unwrap();
        fs::write(dir.0.join(".rwfw-disk"), b"id").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.0.join("k"), dir.0.join("link")).unwrap();
        let (found, _) = keys(&disk, "", None, 100).await;
        assert_eq!(found, ["k"]);
    }

    #[tokio::test]
    async fn delete_says_whether_there_was_an_object_and_removes_empty_parents() {
        let (dir, disk) = disk();
        put(&disk, "a/b/c", b"x").await.unwrap();
        put(&disk, "a/d", b"x").await.unwrap();
        assert!(disk.delete("a/b/c").await.unwrap());
        assert!(!disk.delete("a/b/c").await.unwrap());
        assert!(!dir.0.join("a/b").exists());
        assert!(dir.0.join("a").is_dir());
        assert!(disk.delete("a/d").await.unwrap());
        assert!(!dir.0.join("a").exists());
        assert!(dir.0.is_dir());
        assert!(!disk.delete("a").await.unwrap());
    }

    #[tokio::test]
    async fn content_type_comes_from_the_key_extension() {
        let (_dir, disk) = disk();
        for key in ["x.png", "x.svg", "x"] {
            put(&disk, key, b"x").await.unwrap();
        }
        let kind = |key: &'static str| {
            let head = disk.head(key);
            async move { head.await.unwrap().unwrap().content_type }
        };
        assert_eq!(kind("x.png").await, "image/png");
        assert_eq!(kind("x.svg").await, "application/octet-stream");
        assert_eq!(kind("x").await, "application/octet-stream");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn files_are_0600_and_folders_are_0700() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, disk) = disk();
        put(&disk, "a/b/c", b"x").await.unwrap();
        let mode =
            |path: &str| fs::metadata(dir.0.join(path)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode("a/b/c"), 0o600);
        assert_eq!(mode("a/b"), 0o700);
        assert_eq!(mode("a"), 0o700);
        assert_eq!(mode(TMP_DIR), 0o700);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlink_inside_the_root_is_refused() {
        let (dir, disk) = disk();
        let outside = Dir::new();
        fs::write(outside.0.join("secret"), b"s").unwrap();
        std::os::unix::fs::symlink(&outside.0, dir.0.join("out")).unwrap();
        std::os::unix::fs::symlink(outside.0.join("secret"), dir.0.join("file")).unwrap();
        fs::create_dir(dir.0.join("real")).unwrap();
        std::os::unix::fs::symlink(&outside.0, dir.0.join("real/inner")).unwrap();

        let denied = |error: StorageError| {
            matches!(
                error,
                StorageError::Io(ref e)
                    if e.kind() == io::ErrorKind::PermissionDenied
                        || e.kind() == io::ErrorKind::InvalidInput
            )
        };
        for key in ["out/x", "out/secret", "file", "real/inner/x"] {
            assert!(
                denied(put(&disk, key, b"x").await.unwrap_err()),
                "create {key}"
            );
            assert!(denied(disk.head(key).await.unwrap_err()), "head {key}");
            assert!(denied(disk.get(key, None).await.unwrap_err()), "get {key}");
            assert!(denied(disk.delete(key).await.unwrap_err()), "delete {key}");
        }
        assert!(!outside.0.join("x").exists());
        assert_eq!(temp_files(&dir), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_root_itself_may_be_a_link() {
        let (dir, _disk) = disk();
        let link = std::env::temp_dir().join(format!("rwfw-local-link-{}", uuid::Uuid::new_v4()));
        std::os::unix::fs::symlink(&dir.0, &link).unwrap();
        let disk = Local::new(link.clone());
        let result = put(&disk, "a/k", b"x").await;
        let _ = fs::remove_file(&link);
        result.unwrap();
        assert!(dir.0.join("a/k").is_file());
    }

    #[tokio::test]
    async fn sweep_temporary_removes_old_files_and_keeps_new_ones() {
        let (dir, disk) = disk();
        disk.sweep_temporary(Duration::from_secs(60)).await.unwrap();
        let tmp = dir.0.join(TMP_DIR);
        fs::create_dir_all(&tmp).unwrap();
        let old = fs::File::create(tmp.join("old")).unwrap();
        old.set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        fs::write(tmp.join("new"), b"x").unwrap();
        disk.sweep_temporary(Duration::from_secs(60)).await.unwrap();
        assert!(!tmp.join("old").exists());
        assert!(tmp.join("new").exists());
    }

    #[tokio::test]
    async fn two_concurrent_creates_of_the_same_key_give_one_ok_and_one_exists() {
        let (dir, disk) = disk();
        let disk = std::sync::Arc::new(disk);
        let spawn = |data: &'static [u8]| {
            let disk = disk.clone();
            tokio::spawn(async move { put(&disk, "d/k", data).await })
        };
        let (first, second) = (spawn(b"one"), spawn(b"two"));
        let results = [first.await.unwrap(), second.await.unwrap()];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(StorageError::Exists(_))))
                .count(),
            1
        );
        assert_eq!(temp_files(&dir), 0);
    }

    const MOUNTINFO: &str = "\
22 1 8:1 / / rw,relatime shared:1 - overlay overlay rw,lowerdir=/a
23 22 8:2 /data /app rw,relatime shared:2 - ext4 /dev/sda2 rw
24 22 0:30 / /mnt/my\\040disk rw - xfs /dev/sdb rw
25 22 0:31 / /app/cache rw master:3 shared:4 - tmpfs tmpfs rw
";

    #[test]
    fn mount_fs_type_finds_the_longest_mount_point_that_is_a_prefix() {
        let kind = |path: &str| mount_fs_type(MOUNTINFO, Path::new(path));
        assert_eq!(kind("/srv/files").as_deref(), Some("overlay"));
        assert_eq!(kind("/app").as_deref(), Some("ext4"));
        assert_eq!(kind("/app/uploads").as_deref(), Some("ext4"));
        assert_eq!(kind("/app/cache/x").as_deref(), Some("tmpfs"));
        // `/app` is not a prefix of `/apple`, component-wise.
        assert_eq!(kind("/apple").as_deref(), Some("overlay"));
        assert_eq!(kind("/mnt/my disk/files").as_deref(), Some("xfs"));
        assert_eq!(kind("/mnt/my").as_deref(), Some("overlay"));
        assert_eq!(mount_fs_type("", Path::new("/x")), None);
    }

    #[test]
    fn unescape_mount_reads_octal_escapes() {
        assert_eq!(
            unescape_mount("/a\\040b\\011c\\012d\\134e"),
            "/a b\tc\nd\\e"
        );
        assert_eq!(unescape_mount("/plain"), "/plain");
        assert_eq!(unescape_mount("/odd\\04"), "/odd\\04");
    }

    #[tokio::test]
    async fn prepare_root_creates_a_relative_root_and_resolves_it() {
        let name = format!("rwfw-local-rel-{}", uuid::Uuid::new_v4());
        let root = prepare_root(Path::new(&name).join("a/b").as_path())
            .await
            .unwrap();
        let base = std::env::current_dir().unwrap().join(&name);
        assert!(root.is_absolute());
        assert!(root.is_dir());
        assert_eq!(root, fs::canonicalize(base.join("a/b")).unwrap());
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            0,
            "the probe is removed"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&root).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        let _ = fs::remove_dir_all(base);
    }
}
