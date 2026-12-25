//! The direct upload (section 9 of the spec): the ticket an app's route gives the browser, the
//! URL the browser sends the file to, and `confirm`, which makes the upload a [`Pending`].

use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::pending::{Kind, NewRow};
use super::put::{Inner, Pending, StoredFile};
use super::read::ByteRange;
use super::serve::ROUTE_PREFIX;
use super::{Storage, StorageError, TARGET, filename, key, sniff, types};
use crate::scope::Scope;

const MIB: u64 = 1024 * 1024;
/// The largest object one `PUT` writes on S3 (5 GiB), less a margin.
pub(crate) const SINGLE_PUT_MAX: u64 = 5 * 1024 * MIB - 10 * MIB;
/// The bytes `confirm` reads to check the type.
const HEAD_BYTES: u64 = 4096;

/// What `<x-upload>` sends to the app's ticket route.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TicketRequest {
    pub filename: String,
    /// The browser's type of the file; empty for an extension it does not know.
    #[serde(default)]
    pub content_type: String,
    pub byte_size: u64,
}

/// Where and how the browser sends the file, and the token the form carries afterwards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadTicket {
    pub url: String,
    /// `PUT`.
    pub method: String,
    /// The headers the `PUT` must carry, as signed.
    pub headers: BTreeMap<String, String>,
    /// `<row id>.<signature>`: it only points at the upload, which `confirm` checks.
    pub token: String,
    /// When the URL stops working (`ticket_minutes`); the upload itself lives longer.
    pub expires_at: DateTime<Utc>,
}

/// What a ticket allows: the folder, the most bytes and the types.
///
/// ```ignore
/// state.storage.direct_upload(&scope, DirectUpload::new("covers", &req)
///     .max_bytes(5 * 1024 * 1024)
///     .content_types(["image/png", "image/jpeg"])).await?
/// ```
#[derive(Clone, Debug)]
pub struct DirectUpload {
    folder: String,
    request: TicketRequest,
    max_bytes: Option<u64>,
    content_types: Vec<String>,
}

impl DirectUpload {
    pub fn new(folder: &str, request: &TicketRequest) -> Self {
        Self {
            folder: folder.to_string(),
            request: request.clone(),
            max_bytes: None,
            content_types: Vec::new(),
        }
    }

    /// The most bytes; default `storage.max_file_mb`.
    pub fn max_bytes(mut self, max: u64) -> Self {
        self.max_bytes = Some(max);
        self
    }

    /// The types allowed. `image/*` covers the image types that can be served inline; SVG only
    /// goes when listed by name (and is always served as a download). Without a list, any type
    /// but SVG.
    pub fn content_types<I, S>(mut self, allowed: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.content_types = allowed_types(allowed);
        self
    }

    fn content_type(&self) -> Result<String, StorageError> {
        declared_type(&self.request.content_type, &self.request.filename)
    }

    fn allows(&self, mime: &str) -> bool {
        allows(&self.content_types, mime)
    }
}

/// A list of allowed types, normalized; `image/*` stays as it is.
pub(crate) fn allowed_types<I, S>(allowed: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    allowed
        .into_iter()
        .map(|mime| {
            let mime = mime.as_ref();
            if mime == "image/*" {
                mime.to_string()
            } else {
                types::normalize(mime).unwrap_or_else(|| mime.to_string())
            }
        })
        .collect()
}

/// The type a file is stored as: the client's, or, when it sent none (or `octet-stream`), the
/// one of the name's extension.
pub(crate) fn declared_type(given: &str, filename: &str) -> Result<String, StorageError> {
    let given = given.trim();
    let declared = if given.is_empty() {
        None
    } else {
        Some(
            types::normalize(given)
                .ok_or_else(|| StorageError::TypeNotAllowed(given.to_string()))?,
        )
    };
    let by_name = || {
        let (_, extension) = filename.rsplit_once('.')?;
        types::type_for_extension(&extension.to_ascii_lowercase())
    };
    Ok(match declared {
        Some(mime) if mime != types::OCTET_STREAM => mime,
        _ => by_name().unwrap_or_else(|| types::OCTET_STREAM.to_string()),
    })
}

/// Whether `mime` is in `allowed`: `image/*` covers the image types served inline; an empty
/// list allows any type but SVG.
pub(crate) fn allows(allowed: &[String], mime: &str) -> bool {
    if allowed.is_empty() {
        return mime != "image/svg+xml";
    }
    allowed.iter().any(|allowed| {
        allowed == mime
            || (allowed == "image/*" && mime.starts_with("image/") && types::is_inline(mime))
    })
}

/// The signature of a local `PUT`: HMAC-SHA256 with the storage's key over
/// `PUT\n<disk>\n<key>\n<expires>\n<length>\n<type>`.
pub(crate) fn put_mac(
    secret: &[u8; 32],
    disk: &str,
    key: &str,
    expires: i64,
    length: u64,
    content_type: &str,
) -> Hmac<sha2::Sha256> {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(format!("PUT\n{disk}\n{key}\n{expires}\n{length}\n{content_type}").as_bytes());
    mac
}

fn token_mac(secret: &[u8; 32], id: Uuid) -> Hmac<sha2::Sha256> {
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(format!("ticket:{id}").as_bytes());
    mac
}

/// The row id a token points at, when its signature holds.
fn token_id(secret: &[u8; 32], token: &str) -> Option<Uuid> {
    let (id, signature) = token.split_once('.')?;
    let id = Uuid::parse_str(id).ok()?;
    let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
    token_mac(secret, id).verify_slice(&signature).ok()?;
    Some(id)
}

impl Storage {
    /// A ticket for the browser to send one file straight to the disk: on S3 a presigned `PUT`,
    /// on the local disk the framework's route. The upload is the app's only after
    /// [`Storage::confirm`] and [`Pending::claim_in`]. See [`DirectUpload`].
    pub async fn direct_upload(
        &self,
        scope: &Scope,
        upload: DirectUpload,
    ) -> Result<UploadTicket, StorageError> {
        let shared = self.shared()?.clone();
        let disk = self.default_disk(&shared);
        let driver = shared.driver(&disk)?;
        key::check_folder(&upload.folder)?;
        let content_type = upload.content_type()?;
        let size = upload.request.byte_size;
        if size == 0 {
            return Err(StorageError::Empty);
        }
        let max = upload
            .max_bytes
            .unwrap_or(shared.config.max_file_mb.saturating_mul(MIB))
            .min(SINGLE_PUT_MAX);
        if size > max {
            return Err(StorageError::TooLarge { max });
        }
        if !upload.allows(&content_type) {
            return Err(StorageError::TypeNotAllowed(content_type));
        }
        // Read from the config before the harness's swap: the tests refuse it too.
        if shared.no_direct_upload.contains(&disk) {
            return Err(StorageError::DirectUploadOff(disk));
        }
        let tenant = scope.tenant_id().unwrap_or_default();
        let user = scope.ticket_owner();
        if let Some(user) = user
            && shared.table.open_tickets(tenant, user).await?
                >= u64::from(shared.config.open_tickets_per_user)
        {
            return Err(StorageError::TooManyTickets);
        }
        let prefix = self
            .tenant
            .as_ref()
            .map_or("", |tenant| tenant.prefix.as_str());
        let extension = types::extension_for_type(&content_type);
        let key = key::generated_key(
            &format!("{prefix}{}", upload.folder),
            Uuid::now_v7(),
            extension.as_deref(),
        );
        key::check_key(&key)?;
        let name = filename::clean(&upload.request.filename);
        let lives = chrono::TimeDelta::hours(i64::from(shared.config.pending_hours));
        let row = NewRow {
            disk: &disk,
            key: &key,
            kind: Kind::Ticket,
            tenant,
            user,
            byte_size: Some(size),
            content_type: Some(&content_type),
            filename: name.as_deref(),
            lives,
        };
        let Some(id) = shared.table.insert(row).await? else {
            return Err(StorageError::Exists(key));
        };
        let token = format!(
            "{id}.{}",
            URL_SAFE_NO_PAD.encode(token_mac(&shared.key, id).finalize().into_bytes())
        );
        let now = shared.table.clock().now();
        let minutes = shared.config.ticket_minutes.max(1);
        let expires_at = now + chrono::TimeDelta::minutes(i64::from(minutes));
        // What the object is written with: the served type, and `attachment` out of the
        // inline types (section 8).
        let served = types::served_type(&content_type).to_string();
        let headers = BTreeMap::from([("content-type".to_string(), served.clone())]);

        #[cfg(feature = "s3")]
        if let Some(s3) = driver.as_s3() {
            use std::time::Duration;
            let mut headers = headers;
            if !types::is_inline(&content_type) {
                headers.insert("content-disposition".to_string(), "attachment".to_string());
            }
            headers.insert("if-none-match".to_string(), "*".to_string());
            let at = std::time::UNIX_EPOCH
                + Duration::from_secs(u64::try_from(now.timestamp()).unwrap_or(0));
            let url = s3.presigned_put(
                &key,
                &headers,
                size,
                at,
                Duration::from_secs(u64::from(minutes) * 60),
            )?;
            return Ok(UploadTicket {
                url,
                method: "PUT".to_string(),
                headers,
                token,
                expires_at,
            });
        }
        #[cfg(not(feature = "s3"))]
        let _ = driver;
        let expires = expires_at.timestamp();
        let signature = URL_SAFE_NO_PAD.encode(
            put_mac(&shared.key, &disk, &key, expires, size, &served)
                .finalize()
                .into_bytes(),
        );
        let url = format!(
            "{ROUTE_PREFIX}{disk}/{key}?x={expires}&l={size}&c={}&s={signature}",
            super::serve::query_value(&served)
        );
        Ok(UploadTicket {
            url,
            method: "PUT".to_string(),
            headers,
            token,
            expires_at,
        })
    }

    /// The upload a ticket's token points at, checked, as a [`Pending`] to claim in the form's
    /// transaction. Call it before `db.begin()`: it reads the row through the storage's pool and
    /// reads the start of the object.
    ///
    /// - A token whose signature fails, or of another user, guest or tenant than `scope`'s:
    ///   [`StorageError::InvalidTicket`].
    /// - A row gone, expired or being swept: [`StorageError::NotPending`].
    /// - No object: [`StorageError::UploadMissing`]; another size: [`StorageError::UploadMismatch`];
    ///   bytes that are not the inline type: [`StorageError::TypeMismatch`]. The object is
    ///   deleted and the row stays: the browser may send again while the URL works.
    ///
    /// The `Pending` dropped without a claim leaves the upload as it is, for the form sent again
    /// with the same token.
    pub async fn confirm(&self, scope: &Scope, token: &str) -> Result<Pending, StorageError> {
        let shared = self.shared()?.clone();
        let id = token_id(&shared.key, token.trim()).ok_or(StorageError::InvalidTicket)?;
        let ticket = shared
            .table
            .ticket(id)
            .await?
            .ok_or(StorageError::NotPending)?;
        if ticket.tenant != scope.tenant_id().unwrap_or_default()
            || ticket.user.as_deref() != scope.ticket_owner()
        {
            return Err(StorageError::InvalidTicket);
        }
        if let Some(tenant) = &self.tenant
            && !ticket.key.starts_with(&tenant.prefix)
        {
            return Err(StorageError::OtherTenant(ticket.key));
        }
        let driver = shared.driver(&ticket.disk)?;
        let checked = async {
            let object = match driver
                .get(&ticket.key, Some(ByteRange::FromTo(0, HEAD_BYTES - 1)))
                .await
            {
                Ok(object) => object,
                Err(StorageError::NotFound(_)) => return Err(StorageError::UploadMissing),
                Err(error) => return Err(error),
            };
            if object.metadata().size != ticket.byte_size {
                return Err(StorageError::UploadMismatch);
            }
            let head = object.bytes(HEAD_BYTES).await?;
            if types::is_inline(&ticket.content_type)
                && !sniff::bytes_match(&ticket.content_type, &head)
            {
                return Err(StorageError::TypeMismatch(ticket.content_type.clone()));
            }
            Ok(())
        }
        .await;
        if let Err(error) = checked {
            // Bytes that are not what the ticket said go; the row stays, for another try.
            if matches!(
                error,
                StorageError::UploadMismatch | StorageError::TypeMismatch(_)
            ) && let Err(cleanup) = driver.delete(&ticket.key).await
            {
                tracing::warn!(target: TARGET, disk = %ticket.disk,
                    "a refused upload was not deleted ({cleanup}); the maintenance deletes it");
            }
            return Err(error);
        }
        Ok(Pending {
            inner: Some(Inner {
                shared,
                id,
                file: StoredFile {
                    disk: ticket.disk,
                    key: ticket.key,
                    size: ticket.byte_size,
                    content_type: ticket.content_type,
                    sha256: None,
                    filename: ticket.filename,
                },
                discard_on_drop: false,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(filename: &str, content_type: &str, size: u64) -> TicketRequest {
        TicketRequest {
            filename: filename.to_string(),
            content_type: content_type.to_string(),
            byte_size: size,
        }
    }

    #[test]
    fn the_type_comes_from_the_name_when_the_browser_sends_none() {
        let typed = |name: &str, mime: &str| {
            DirectUpload::new("x", &request(name, mime, 1))
                .content_type()
                .unwrap()
        };
        assert_eq!(typed("a.png", "image/png"), "image/png");
        assert_eq!(typed("a.PNG", ""), "image/png");
        assert_eq!(typed("a.csv", "application/octet-stream"), "text/csv");
        assert_eq!(typed("noext", ""), "application/octet-stream");
        assert_eq!(typed("a.png", "Image/PNG; charset=x"), "image/png");
        assert!(
            DirectUpload::new("x", &request("a", "not a type", 1))
                .content_type()
                .is_err()
        );
    }

    #[test]
    fn the_list_of_types() {
        let upload = |list: &[&str]| {
            DirectUpload::new("x", &request("a", "", 1)).content_types(list.iter().copied())
        };
        let images = upload(&["image/*"]);
        assert!(images.allows("image/png") && images.allows("image/avif"));
        assert!(!images.allows("image/svg+xml") && !images.allows("text/csv"));
        let svg = upload(&["image/svg+xml"]);
        assert!(svg.allows("image/svg+xml") && !svg.allows("image/png"));
        let any = upload(&[]);
        assert!(any.allows("text/csv") && !any.allows("image/svg+xml"));
        assert!(upload(&["Image/PNG"]).allows("image/png"));
    }

    #[test]
    fn the_token_points_at_its_row_only() {
        let secret = [3u8; 32];
        let id = Uuid::now_v7();
        let token = format!(
            "{id}.{}",
            URL_SAFE_NO_PAD.encode(token_mac(&secret, id).finalize().into_bytes())
        );
        assert_eq!(token_id(&secret, &token), Some(id));
        assert_eq!(token_id(&[4u8; 32], &token), None);
        let other = Uuid::now_v7();
        let moved = token.replacen(&id.to_string(), &other.to_string(), 1);
        assert_eq!(token_id(&secret, &moved), None);
        assert_eq!(token_id(&secret, "garbage"), None);
        assert_eq!(token_id(&secret, &format!("{id}.")), None);
    }
}
