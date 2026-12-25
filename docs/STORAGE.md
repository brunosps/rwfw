# Storage

Keep the files an app produces or receives: an export, an avatar, an attachment. A file lives on a named disk
(a folder of the server, an S3 bucket, or memory in tests), under a key that never changes content, and the
app keeps one string, the locator. The storage is `state.storage`.

- A new file is **pending** until the app claims it in the transaction that saves its reference. A rollback, an
  abandoned upload or a crash leaves it pending, and the worker deletes it after `storage.pending_hours`.
- Deleting goes through the transaction too: the worker deletes the file after the commit, and tries until it
  can.
- A file is served by a signed URL that expires, or by the app after its own access check.
- A browser sends a big file straight to the disk (`<x-upload>`), or the form posts it to the server, which
  streams it to the disk.

```rust
use rwfw_core::storage::{Put, Serve};

// The file is written, and is pending.
let pending = state
    .storage
    .put(Put::new("exports", csv.into_bytes()).content_type("text/csv"))
    .await?;

// The row that keeps it and the claim commit together.
let tx = db.begin().await?;
let file = pending.claim_in(&tx).await?;
Export::insert(&tx, export_id, file.locator(), file.size()).await?;
tx.commit().await?;

// A link that works for an hour at most.
let url = state.storage.url(&export.file, Serve::attachment("sales.csv"))?;
```

Without the `storage:` section nothing changes in the app, and every call of `state.storage` is
`StorageError::NotConfigured`.

## Configuration

```yaml
# config/default.yaml
storage:
  default: files              # the disk of `state.storage`; optional with one disk
  disks:
    files:
      driver: local
      root: storage/files     # relative to the working directory at the boot, or absolute
    media:
      driver: s3
      bucket: app-media
      region: us-east-1       # `auto` on Cloudflare R2
      endpoint: https://<account>.r2.cloudflarestorage.com   # optional
      direct_upload: true     # the browser's PUT; see "Direct upload"
  pending_hours: 24
  url_minutes: 60
```

```yaml
# config/production.yaml: only what changes
storage:
  disks:
    files:
      root: /var/lib/app/files
```

The keys of `storage:`:

| Key | Default | Range | What |
|---|---|---|---|
| `default` | the only disk | a disk of `disks` | the disk of `state.storage`; required with more than one |
| `pending_hours` | 24 | 1 and up | how long a file not claimed, and a ticket, live |
| `ticket_minutes` | 15 | 1 to 10080, under `pending_hours` | how long the URL of a ticket works |
| `url_minutes` | 60 | 2 to 10080 | the longest a signed URL works |
| `max_file_mb` | 10 | 1 and up | the default limit of one file |
| `form_max_mb` | 50 | 1 and up | the limit of a multipart form's body |
| `upload_memory_mb` | 256 | 5 and up | memory for the S3 parts in flight, for the whole process |
| `read_idle_secs` | 30 | 1 to 3600 | a read of the client may stop this long |
| `open_tickets_per_user` | 50 | 1 and up | tickets a user may have without confirming |

A disk name is `[a-z0-9_]`, 1 to 40 bytes. Each disk is read in two passes, as the mail transports are: the
`driver`, then its own keys, and an unknown key stops the boot (``config `storage.disks.media` is invalid:
`part_mb` must be from 5 to 64``). Every key also comes from the environment, as `RWFW__STORAGE__PENDING_HOURS`.

The files of the config merge, so a `production.yaml` that turns the `local` disk of `default.yaml` into `s3`
still carries its `root`. A key of another driver is dropped; a key that no driver has still stops the boot:

```yaml
# config/production.yaml: the same disk, on S3
storage:
  disks:
    files:
      driver: s3
      bucket: app-files
      region: us-east-1
```

### `local`

| Key | Default | What |
|---|---|---|
| `root` | required | the folder; created with `0700`, the files are `0600` |
| `ephemeral` | `false` | `true` lets the root be in the container's writable layer |

- **A file is written whole or not at all.** It goes to `<root>/.rwfw-tmp/`, is synced and linked to its place
  with a `link` that never overwrites. A reader never sees half a file.
- **No link in the path.** Every component under the root is checked, and a symbolic link is refused.
- **A disk that ignores case** (the macOS default) refuses the second of two keys that differ only in case
  with `Exists`; nothing is lost.
- **The container.** In production, a root in the container's `overlay` layer stops the boot: the files would go
  with the next deploy. Mount a volume at the root, the same one for the web and the worker, or set `ephemeral:
  true`.
- **The identity.** Web, worker and replicas must see the same folder, or a file the worker exports is a 404 on
  the web. The first boot writes a UUID in `<root>/.rwfw-disk` and in the table `rwfw_storage_disks`; the next
  ones compare them. In production, a difference stops the boot, and the message says how to adopt a new
  folder on purpose (delete the disk's row). Outside production it warns and adopts.

### `s3`

Needs the cargo feature: `rwfw-core = { .., features = ["s3"] }`. Without it a `driver: s3` stops the boot.

| Key | Default | What |
|---|---|---|
| `bucket` | required | 3 to 63 bytes, as S3 names them |
| `region` | required | not empty |
| `endpoint` | `https://s3.{region}.amazonaws.com` | R2, MinIO, another S3: `https`, or `http` on the loopback; no path |
| `public_endpoint` | | the same server by its outside name, for the URLs the browser uses |
| `path_style` | `true` with `endpoint` or a `.` in the bucket, else `false` | `false` with a `.` in the bucket is refused |
| `access_key_id_env` | `AWS_ACCESS_KEY_ID` | the variable that holds it |
| `secret_access_key_env` | `AWS_SECRET_ACCESS_KEY` | |
| `direct_upload` | `false` | lets the browser `PUT` to the bucket; see "Direct upload" |
| `public_url` | | `https` base of the unsigned URLs (a CDN); see `public_url` below |
| `timeout_secs` | 30 | per request; 1 and up |
| `part_mb` | 16 | 5 to 64, and not above `upload_memory_mb` |

- The credentials are read once, at the boot, from the two variables, in the web and in the worker. A missing
  one stops the boot. A temporary credential, a profile or a role is not read.
- The driver is its own client over `aws-sigv4`: no S3 crate. It retries a `GET`, `HEAD`, `DELETE`, a list, a
  `PutObject` and an `UploadPart` up to 3 times on a 5xx, a 429 or a connection error, and never sends a CRC
  checksum header, which R2 did not take.
- `public_endpoint` is for a proxy in front of the S3 server (MinIO behind a name of its own): the same `Host`
  must reach it. It is not a CDN, and the boot refuses it with an R2 `endpoint`.
- `public_url` is the CDN: see "`public_url`". The boot warns when its host, or the `public_endpoint`'s, shares
  the registrable domain of `app.url`, since a file of a user served there can set cookies of the app.
- The driver was written against a stub of the protocol and the AWS signature vectors. Run `rwfw storage check`
  against your bucket before relying on it.

### `memory`

`driver: memory` has no key but `driver`. It only boots in `development` and `test`, and it is what every disk
becomes under the test harness.

### The boot

- **The signing key** of the local URLs and the tickets is `secret_key` (`RWFW_SECRET_KEY`), or the desktop's.
  In a declared `development` or `test` one is derived from the app's folder. Otherwise the boot stops with
  `storage: RWFW_SECRET_KEY is required when env is production`. It is never random per process: a ticket the
  web gave is checked by another instance, and a URL a job signs opens on the web. Changing the key ends the
  URLs still valid.
- **The worker.** The storage needs the maintenance, which runs in the worker, and the worker starts with the
  section even when the app has no job. `RwfwApp::build()` and `into_router()` refuse an app whose process
  starts no worker (`main.rs` without `rwfw_core::process::run`, UPGRADING 0.1.0-alpha.20) unless `role: web`
  says another process runs it. A desktop app calls `attach_app`.
- **The table.** Without `rwfw_storage_pending` (`migrate` did not run), the boot logs an `error`, and `put`,
  `direct_upload` and `Form` fail with `StorageError::Database` telling to run `migrate`.
- **Under the test harness** the boot runs the checks that do not depend on the machine (the names, `default`,
  the bucket, `region`, `part_mb`, the endpoints, `public_url`, the `s3` feature), then makes every disk a
  `memory` with its name. The credentials and the `root` are not checked, so a CI without them boots.
- The boot does not talk to the provider. `rwfw storage check` does.

## Keys and locators

A key is segments joined by `/`:

- a segment starts with `[A-Za-z0-9]`, goes on with `[A-Za-z0-9._-]`, does not end with `.`, has up to 255
  bytes, and is not a Windows device name (`CON`, `NUL`, `COM1`, in any case, with or without an extension);
- the whole key has up to 512 bytes. Anything else is `StorageError::InvalidKey`, before any I/O;
- no segment starts with `.`, so the framework's `.rwfw-tmp` and `.rwfw-disk` are never keys.

**The locator** is `<disk>:<key>`: `files:exports/0193b8e4...c1.csv`. `StoredFile::locator()` gives it, and the
app keeps it. Every call that takes a key takes a locator too, and a key with no disk goes to the default disk,
so changing `default` later does not break the references already saved.

**A generated key** is `<folder>/<UUIDv7 in hex>.<extension>`. The extension comes from the type, and a type with
no known extension gives a key with none. The name the client sent is never in the key: it is metadata
(`filename()`) for `Content-Disposition`.

**A key never changes content.** `put` never overwrites. To replace a file, write a new key, claim it, and
`delete_in` the old one in the same transaction. A rollback then never deletes the file the app still uses, and a
browser can keep a URL in its cache without serving old bytes.

**The type follows the extension.** The type a file is served with comes from the key's extension, the same on
every disk. A key with no known extension is `application/octet-stream`.

**Tenants.** `state.storage.for_tenant(&scope)` gives a `Storage` held to the scope's tenant, and panics for a
scope without one:

- generated keys go under `tenants/<segment>/`, and the key of `Put::at` is relative to it;
- every key it reads, serves, confirms or deletes must start with that prefix, or it is
  `StorageError::OtherTenant`. `acme` does not read `acme2`;
- `list` and `delete_prefix_in` take their prefix inside it;
- the segment is the tenant id when it matches `[a-z0-9][a-z0-9_-]{0,63}` and is not a Windows device name,
  else `h.` and the first 32 hex characters of its SHA-256.

The isolation is by prefix. Postgres RLS does not reach a bucket.

## Writing

```rust
use rwfw_core::storage::{Body, Put};

state.storage.put(Put::new("exports", bytes).content_type("text/csv")).await?;      // a new key
state.storage.put(Put::at("reports/2026/12.pdf", bytes)).await?;                      // this key, if free
state.storage.disk("media").put(Put::new("avatars", Body::file("/tmp/a.png"))).await?;  // another disk
```

| Call | What |
|---|---|
| `Put::new(folder, body)` | a new key under `folder` |
| `Put::at(key, body)` | that key, if free: `Exists` when an object is there, or a write or a delete of it is on the way |
| `.content_type(mime)` | the type, normalized (`image/x-icon` is `image/vnd.microsoft.icon`); with `at` it must be the key's extension's, or `TypeMismatch` |
| `.filename(name)` | the client's name, cleaned and kept as metadata |
| `.max_bytes(n)` | the limit; `storage.max_file_mb` by default |

`Body` takes `Bytes`, `Vec<u8>` and `&'static [u8]` by `Into`, and `Body::stream(stream)`, `Body::reader(reader)`
and `Body::file(path)` for the rest. A `String` is `.into_bytes()`.

`put` writes in this order: it checks the key, the type and the declared size; writes a row in
`rwfw_storage_pending` through the services' pool, outside the caller's transaction; then writes the object,
counting the bytes and hashing them. Past the limit it stops, deletes what it wrote and the row, and returns
`TooLarge`. If the process dies in between, the row points at nothing, and the maintenance deletes it without an
error. On S3 the body goes in parts of `part_mb` (a single `PutObject` when it ends before the first part
fills), one at a time, and the memory of each comes from the `upload_memory_mb` budget: with no room, `put` waits
and stops reading the client.

**The type is checked by the bytes** for the types that may be served inline (the table in "Serving"): a PNG is
`89 50 4E 47 0D 0A 1A 0A`, a PDF has `%PDF-` in its first 1024 bytes, and so on. A file declared as one of them
that is not, is `TypeMismatch`; an empty one, `Empty`. Other types are taken as declared and served as a
download.

### `Pending` and `claim_in`

`put` returns a `Pending`, which has `key()`, `locator()`, `size()`, `content_type()`, `sha256()` and
`filename()`. Two ways out:

- **`pending.claim_in(&conn)`** makes the object the app's, in the connection that saves its reference. It
  returns the `StoredFile`, with the same getters (`sha256()` is `None` for a direct upload) and `disk()`.
- **`pending.discard().await`** deletes the object and its row now: for the validation that failed after the
  write.

```rust
let pending = state.storage.put(Put::new("avatars", bytes).content_type("image/png")).await?;
let tx = db.begin().await?;
let file = pending.claim_in(&tx).await?;
User::set_avatar(&tx, user.id, file.locator()).await?;
state.storage.delete_in(&tx, &old_avatar).await?;      // the old one goes with the commit
tx.commit().await?;
```

- `claim_in` takes a transaction (`db.begin()`, a `ScopedTransaction`, an `EventDb`), a `ScopedDb`, or the pool
  (the `StorageConnection` trait). Inside a transaction the claim goes back with a rollback.
- `StorageError::NotPending`: the object was already claimed, expired or is being swept. Do not keep the
  reference.
- **Dropped or rolled back.** A `Pending` dropped without a claim deletes the object in the background, as a best
  effort. A transaction that rolls back leaves the object pending, and the worker deletes it after
  `pending_hours`. Neither loses a file the app uses, since the key is new.
- **Outside a transaction** (the pool, or a `ScopedDb` on SQLite, which commits each statement) the claim
  commits at once. If the app's own `INSERT` then fails, the file has no row: bytes lost in the bucket, never a
  file of the app deleted. Always open `db.begin()`.
- **SQLite: put before `db.begin()`.** The pool has one connection, and `put` needs it for its row. With a
  transaction of the caller open, it waits up to 1 s and returns `StorageError::Busy`. The same goes for
  `confirm` and `Form::read`. On Postgres the row goes through the services' pool and nothing waits.

## Reading

```rust
let meta = state.storage.head(&file).await?;                  // Option<Metadata>
let yes = state.storage.exists(&file).await?;
let object = state.storage.get(&file).await?;                 // NotFound when absent
let bytes = object.bytes(5 * 1024 * 1024).await?;             // refuses above the limit
let stream = state.storage.get(&file).await?.into_stream();
let head = state.storage.get_range(&file, ByteRange::FromTo(0, 1023)).await?;
let page = state.storage.list("exports/", None).await?;       // Listing { entries, next }
```

| Call | What |
|---|---|
| `head(key)` | `Option<Metadata>`: `size`, `content_type`, `etag`, `last_modified` |
| `exists(key)` | `bool` |
| `get(key)` | `Object`: `metadata()`, `range()`, `into_stream()`, `bytes(max)`; `NotFound` when absent |
| `get_range(key, range)` | `ByteRange::FromTo(a, b)`, `From(a)` or `Last(n)`; a range that covers nothing reads the whole object |
| `list(prefix, after)` | up to 1000 `Entry` (`key`, `size`, `last_modified`) in byte order; `next` is the `after` of the next page |

- On the local disk, `content_type` is the extension's and `etag` comes from the size, the mtime and the inode.
- `list` skips names that start with `.` and stops after 5 s on a local disk, with `next` set.
- On the local and memory disks a key cannot be a folder of another (`a` and `a/b`): `KeyConflict`. S3 takes both;
  `memory` refuses them as the local disk does, so a test finds the problem.
- A file attached to a mail, in the Mailable's `context`:
  `ctx.attach(name, mime, state.storage.get(&key).await?.bytes(limit).await?.to_vec())`; the mail's own
  `mail.max_attachments_mb` still applies.

## Deleting

```rust
let tx = db.begin().await?;
Attachment::delete(&tx, id).await?;
state.storage.delete_in(&tx, &attachment.file).await?;
tx.commit().await?;
```

| Call | What |
|---|---|
| `delete_in(&conn, key)` | writes a `delete` row in the transaction; the worker deletes the object after the commit, in seconds, and tries until it can. A rollback deletes nothing |
| `delete_prefix_in(&conn, prefix)` | the same for everything under a prefix ending in `/`, in batches of 1000 keys |
| `for_tenant(&scope).delete_all_in(&conn)` | everything of a tenant (panics without `for_tenant`) |
| `delete(key)` | now, outside any transaction: for tools and tests |

- **Only in a transaction.** The pool, and the `ScopedDb` on SQLite, answer `StorageError::NeedsTransaction`:
  the row would commit before the app's `DELETE`, and a `DELETE` that then failed would leave a row of the app
  pointing at a deleted file. A `ScopedDb` on Postgres is the request's transaction and counts.
- Deleting twice is fine: an object that is not there counts as done. Calling `delete_prefix_in` again for a
  prefix on the way starts it over.
- An `ON DELETE CASCADE` of the app does not reach the storage: call `delete_in` once per reference.
- Deleting does not reach old versions of a bucket with versioning, backups, or the cache of a CDN on
  `public_url`.

## Serving

### The signed URL

```rust
state.storage.url(&file, Serve::attachment("report.pdf"))?;   // a download with that name
state.storage.url(&avatar, Serve::inline().minutes(15))?;
state.storage.url(&file, Serve::default().absolute())?;       // with app.url in front, for a mail
```

| `Serve` | What |
|---|---|
| `Serve::default()` | a download; the browser names it from the end of the key |
| `Serve::attachment(name)` | a download with that name; the name travels in the URL, so in the history and the logs |
| `Serve::inline()` | in the page when the type may be inline (below); a download otherwise |
| `Serve::trusted()` | a file the app made itself: its own type, not forced to a download (below) |
| `.minutes(n)` | the longest the URL works, in place of `url_minutes`; 1 to 10080 |
| `.absolute()` | on a local disk, with `app.url` in front; `NoAppUrl` without it |
| `.cache_public(max_age)` | only for `respond`: `Cache-Control: public, max-age=..` |

`url` does no I/O: it is arithmetic, and fits in a template.

- **The window.** With `W` minutes, the URL is signed at the start of the current half window (the time rounded
  down to a multiple of `W/2`) and works for `W` from there. So it works for between `W/2` and `W`, never more,
  and it is the same URL on every render for `W/2`: the browser's cache works across pages. A key never changes
  content, so caching it is safe.
- **On S3** it is the provider's presigned `GET`, on the `public_endpoint` host when there is one, with
  `response-content-type` and, when `Serve` asks, `response-content-disposition`. The bucket is another origin,
  so a malicious file served from it cannot read the app's cookies. `W` goes up to 10080 minutes (7 days).
- **On a local disk** (and `memory`) it is `/__rwfw/storage/<disk>/<key>?x=<expires>&d=<mode>&n=<name>&s=<signature>`:
  an HMAC-SHA256 of the disk, the key, the expiry, the mode and the name, with the storage's key. The route
  exists only with the `storage:` section.
  - A wrong signature is a 404, checked before the time. A right one that expired is a 410: `the link expired;
    reload the page`. Only who got the link reaches that answer.
  - It serves in stream, with `Range` (one range: 206 and `Content-Range`; several, `If-Range` or one that
    starts after the end: the whole file, 200), `ETag` and `If-None-Match` (304), and `HEAD`.
  - `Cache-Control: private, max-age=<what is left>`, and no `Set-Cookie`.
  - It uses the app's clock: `app.travel(..)` expires it in a test.

### The headers

The type served comes from the key's extension. Three groups:

| Group | Types | `attachment` / default | `inline` | `trusted` |
|---|---|---|---|---|
| Inline | `image/png`, `jpeg`, `gif`, `webp`, `avif`, `bmp`, `tiff`, `vnd.microsoft.icon`, `vnd.adobe.photoshop`, `application/pdf` | download | `inline` | `inline` |
| Binary | `text/html`, `image/svg+xml`, `text/xml`, `application/xml`, `application/xhtml+xml`, `application/mathml+xml`, `text/cache-manifest`, `application/postscript`, `application/x-shockwave-flash`, `application/javascript`, `text/javascript` | `application/octet-stream`, download | the same | the same |
| The rest | any other | its type, download | download | its type, no `Content-Disposition` (for what the app made: the `.xpi` of an extension) |

- **SVG is always a download.** It can run script. The same for HTML and the other binary types, whatever the
  `Serve` says, `trusted` included.
- Every file served by the framework carries `X-Content-Type-Options: nosniff` and
  `Content-Security-Policy: default-src 'none'; sandbox`, in place of the app's policy, a PDF too. Whether a
  browser's PDF viewer opens a file under `sandbox` is not tested in the framework; `Serve::attachment` always
  works.
- `Content-Disposition` is `filename="<ASCII>"; filename*=UTF-8''<percent-encoded>` (RFC 6266). The name is cleaned:
  no path, no control or format characters (the direction marks included), no quote or backslash, up to 255 bytes.
- **On S3** the object is written with the served type, and with `Content-Disposition: attachment` for every type
  outside the inline list. So `public_url`, a CDN or a provider that ignores the `response-*` parameters serve
  the safe way too.

### `respond`

```rust
pub async fn download(State(state): State<AppState>, scope: Scope, Path(id): Path<Uuid>, headers: HeaderMap)
    -> Result<Response, AppError>
{
    let doc = Document::find_for(&state.db, &scope, id).await?;       // the access check, on every request
    Ok(state.storage.respond(&doc.file, Serve::attachment(&doc.name), &headers).await?)
}
```

`respond` reads the `Range` and `If-None-Match` of the request, and answers in stream with the headers above. On
S3 it fetches the object and passes it on, with a timeout of connection and of silence, none in total.
`Cache-Control` is `private, no-cache`, or `public, max-age=..` with `.cache_public(max_age)`. Use it when the
access must be checked on each request; a signed URL is a bearer of access until it expires.

### `public_url`

`state.storage.public_url(&key)` is `<public_url>/<key>`, with no signature, for a disk with `public_url` in its
config (`NotPublic` otherwise). It is for an avatar or an image behind a CDN, with the bucket made public by
whoever runs it.

- Every object of that disk is public to anyone who knows its key: only what is public goes there.
- Keep the `public_url` on a registrable domain apart from the app's. A sibling subdomain could set cookies on
  the app's domain through a file of a user.

## Direct upload

A big file should not pass through the app. The browser asks the app for a **ticket**, `PUT`s the file straight
to the disk (the bucket on S3, the framework's route on a local disk), and the form carries only the ticket's
token. The handler confirms the token and claims the file.

**The ticket route** is the app's: it decides who may send, where and what.

```rust
use rwfw_core::storage::{DirectUpload, TicketRequest, UploadTicket};

pub async fn ticket(State(state): State<AppState>, scope: Scope, Json(request): Json<TicketRequest>)
    -> Result<Json<UploadTicket>, AppError>
{
    let ticket = state
        .storage
        .for_tenant(&scope)
        .direct_upload(
            &scope,
            DirectUpload::new("covers", &request)
                .max_bytes(5 * 1024 * 1024)
                .content_types(["image/png", "image/jpeg", "image/webp"]),
        )
        .await?;
    Ok(Json(ticket))
}
```

`TicketRequest` is what the component sends: `filename`, `content_type` and `byte_size`. `direct_upload`:

1. takes the type (an empty one, or `application/octet-stream`, is deduced from the name's extension);
2. checks the size against `max_bytes` (default `max_file_mb`, and never above 4.99 GiB, the size of one `PUT`)
   and the type against `content_types`: `image/*` covers the images of the inline list, SVG goes only when
   named, and without a list any type but SVG goes. `TooLarge`, `TypeNotAllowed`, and `Empty` for zero bytes;
3. with a user in the scope, refuses with `TooManyTickets` (429) at `open_tickets_per_user` tickets not yet
   confirmed, counted per tenant and user. Without a user there is no limit: put a `limits` rule on the route;
4. generates the key, writes a `ticket` row (size, type, name, tenant, user) that lives `pending_hours`, and
   returns an `UploadTicket { url, method, headers, token, expires_at }`. The URL works for `ticket_minutes`,
   and the row outlives it, so a `PUT` that starts at the end still finds it.

On a disk without `direct_upload: true` (an S3 one) it is `StorageError::DirectUploadOff`.

- **On S3** the URL is a presigned `PUT` with `content-type`, `content-disposition` (when the type is not
  inline), `if-none-match: *` and `content-length` signed. `headers` lists the first three; the browser sets
  `content-length` itself. `if-none-match` makes a second send to the same URL a 412, so a confirmed object is
  not replaced.
- **On a local disk** it is `PUT /__rwfw/storage/<disk>/<key>?x=..&l=<size>&c=<type>&s=..`, signed over the
  size and the type. The route checks the signature (404), the time (410), the `Content-Length` (411 without
  it, 400 if it differs from the ticket's) and the `Content-Type`, then the ticket's row (410), and writes in
  stream with the size as limit and the idle limit. A second send is a 409, a stalled read a 408; it answers 201.
  The route is outside the CSRF check: the signature is the credential.

**The form** carries the token in a hidden field, which `<x-upload>` fills:

```html
<form method="post" action="{{ route('/posts') }}">
  <input type="hidden" name="_csrf" value="{{ csrf_token }}">
  <x-upload name="cover" :url="route('/posts/uploads')" accept="image/png,image/jpeg" />
  {% if errors.cover %}<p>{{ errors.cover }}</p>{% endif %}
  <button type="submit">Save</button>
</form>
```

| Prop | What |
|---|---|
| `name` | the hidden field that gets the token |
| `url` | the app's ticket route |
| `accept` | the file input's `accept` |
| `multiple` | a ticket per file, a hidden field per token, all with the same `name` |
| `required` | on the hidden field; the server is the one that asks for the file |

The component has a `<progress>` and an `<output>` for the message, and a `<noscript>` that says the upload needs
JavaScript. `upload.js` is a hand-written module, with no npm; its listeners are on the document, so a Turbo
visit does not unbind them. For each file it asks the ticket (with `X-CSRF-Token`), sends the file with
`XMLHttpRequest` for the progress, and puts the token in the field. It holds the form's submit while a file goes
and sends it by itself when the last one ends; a file that fails shows its error and holds the submit until it
is removed or sent again. An app that wants other words or markup puts its own
`components/upload/index.html.j2`, as with the bell. Two uploads on a page need two names.

**The save handler** confirms, then claims in the transaction:

```rust
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct NewPost {
    #[validate(length(min = 1))]
    pub title: String,
    #[serde(default)]
    pub cover: String,                     // a `Vec<String>` with `multiple`
}

pub async fn create(State(state): State<AppState>, scope: Scope, db: ScopedDb, form: NewPost)
    -> Result<Redirect, AppError>
{
    let storage = state.storage.for_tenant(&scope);
    let pending = storage.confirm(&scope, &form.cover).await.map_err(|e| e.field("cover"))?;
    let tx = db.begin().await?;
    let file = pending.claim_in(&tx).await?;
    Post::insert(&tx, &form.title, file.locator()).await?;
    tx.commit().await?;
    Ok(Redirect::to(&route!("/posts")))
}
```

`confirm(&scope, &token)`, before `db.begin()`:

1. checks the token's HMAC (`InvalidTicket`);
2. reads the row: gone, expired or being swept is `NotPending`; another tenant or user than the scope's,
   `InvalidTicket`; on a `for_tenant` storage a key outside the prefix, `OtherTenant`;
3. reads the first 4 KiB of the object: absent is `UploadMissing`, another size than declared `UploadMismatch`,
   an inline type whose bytes do not match `TypeMismatch`;
4. returns a `Pending` with no `sha256()`.

- A failure of step 3 for the size or the type deletes the object and keeps the row: the user can send again
  while the URL works. A provider error deletes nothing.
- A `Pending` of `confirm` that is dropped leaves the upload as it is, so the form can be sent again with the
  same token. A validation that fails after `claim_in` rolls back, the row comes back, and the user re-sends the
  form without re-sending the file, while the row lives.
- The second `claim_in` of a token is `NotPending`.
- `StorageError::field("cover")` turns a field error (422, and `TooManyTickets` as a 429 with the field) into
  an `AppError::Validation` of that field, and the form goes back with the message. The route that emits the
  ticket answers `{"errors": {"file": [..]}, "code": "validation"}`, which `<x-upload>` shows;
  `From<StorageError> for AppError` does that with the field `file`.

**The bucket's CORS** is the operator's. The browser's `PUT` needs the app's origin, the method and the signed
headers allowed. For AWS and R2:

```json
[
  {
    "AllowedOrigins": ["https://app.example.com"],
    "AllowedMethods": ["PUT"],
    "AllowedHeaders": ["content-type", "content-disposition", "if-none-match"],
    "MaxAgeSeconds": 3600
  }
]
```

On AWS, add a lifecycle rule `AbortIncompleteMultipartUpload` (a few days) to the bucket: it catches what the
maintenance cannot. `rwfw storage check` sends the preflight of a `PUT` from the origin of `app.url` and fails
with what the bucket answered.

**The CSP.** A disk with `direct_upload: true` puts the origin of its presigned URL in the `connect-src` of
`security.content_security_policy`, before the import map's layer sees it: added to an existing `connect-src`;
else, with a `default-src`, a `connect-src` is born with its sources and the origin; else nothing changes. A
local disk is the app's own origin and changes nothing. Showing a bucket's file in an `<iframe>` or `<video>`
needs `frame-src` or `media-src`, which stay with the app.

## The form posted to the server

For a client that sends the file in the body: an app, an agent, a form with no JavaScript. `storage::Form` reads
the `multipart/form-data` in stream, and each file goes to the disk as a `put`, never whole in memory.

```rust
use rwfw_core::storage::{FileRule, Form, Rules};

pub async fn create(State(state): State<AppState>, db: ScopedDb, form: Form) -> Result<Redirect, AppError> {
    let storage = state.storage.for_tenant(db.scope());
    let rules = Rules::new().file(
        "attachment",
        FileRule::new("tickets").max_mb(10).types(["application/pdf", "image/*"]).optional(),
    );
    let mut form = form.read(&storage, rules).await?;
    let input: TicketInput = form.parse()?;          // serde and validator, as `#[input]`
    let tx = db.begin().await?;
    let ticket = Ticket::insert(&tx, &input).await?;
    if let Some(pending) = form.take("attachment") {
        let file = pending.claim_in(&tx).await?;
        Attachment::insert(&tx, ticket.id, file.locator()).await?;
    }
    tx.commit().await?;
    Ok(Redirect::to(&route!("/tickets")))
}
```

`Form` is the last extractor of the handler. Another body type is a 415; a multipart one without a single valid
`boundary` is a 400. The `DefaultBodyLimit` does not apply: `read` keeps its own limits.

| Type | Call | What |
|---|---|---|
| `Rules` | `Rules::new().file(name, rule)` | the file fields; a second `file` for a name replaces the first |
| `FileRule` | `FileRule::new(folder)` | files under `folder`, as `Put::new` |
| | `.max_mb(n)`, `.max_bytes(n)` | the limit of each file; `max_file_mb` by default |
| | `.types([..])` | as `DirectUpload::content_types` |
| | `.optional()` | the form may come without the file; a required one missing is `choose a file` |
| | `.max_count(n)` | up to `n` files in the field (1 by default) |
| `FormData` | `parse::<T>()` | the text fields into `T: DeserializeOwned + Validate`; errors are `AppError::Validation`. The `check` of `#[input]` does not run |
| | `text(name)`, `fields()` | the first value of a text field; all of them, in order |
| | `take(name)` | `Option<Pending>`, the first file of the field |
| | `take_all(name)` | `Vec<Pending>` of a rule with `max_count` above 1 |
| | `discard().await` | deletes the files not taken now; without it they go in the background when it drops |

**Limits.**

- A text field has up to 64 KiB, the text fields together 1 MiB, the form 100 parts. The headers of a part, and
  anything before the first one, up to 1 MiB.
- The body goes up to `storage.form_max_mb`, counted in the stream (a `chunked` body has no `Content-Length`). A
  `Content-Length` above it is a 413 before a byte is read.
- Each file goes up to its rule's limit, or `max_file_mb`.
- A read that stops for more than `read_idle_secs` is cut with a 400. A malformed body is a 400.
- A part with a `filename` is a file; one without a rule, or past `max_count`, is an error of its field. A
  text part named as a file field is text, and the required rule then asks for the file. An empty file input
  (no name, no byte) is skipped in an optional field; a chosen file that is empty is `Empty`.

**An error of a field** (the size, the type by the bytes, a file with no rule, too many files, a required one
missing) deletes what the form already wrote, **reads and discards the rest of the body** up to the limit, and
only then answers. Answering earlier makes hyper close the connection while data still arrives, and the browser
shows a connection reset instead of the form with its error. Two cases answer 413 without reading the rest: a
`Content-Length` above the limit, and a body that passes it (also the 101st part, after reading the rest). In
those two the browser may show a connection error.

**`old` and `_back`.** The text fields read go back as `old` when the answer is a validation error, and the
form's `_back` field is read as for a urlencoded form, so a page that posts a multipart form gets itself back
with the errors.

**CSRF without Turbo.** Turbo sends the token in the `X-CSRF-Token` header. A form posted without it
(`data-turbo="false"`, or before Turbo loads) has to put the `_csrf` field as the **first part** of the body, and
it must end within the first 16 KiB. The browser sends the parts in document order, and the forms the framework
generates have the field at the top. Any other order, a preamble, a repeated `boundary` or a stalled read is a
403: `CSRF token missing: put the _csrf field first in a multipart form`. The rest of the body is not read for a
request with no token.

- `_method` is not read from a multipart body: a form with a file goes to a `POST` route.
- On SQLite, `read` comes before `db.begin()`, as `put`.
- For a browser form, `<x-upload>` is the recommended way: the form stays urlencoded, with its `_method`,
  precognition and CSRF as any other, and the file never passes through the app.

## Maintenance

The worker runs it in its loop, next to the mail's and the notifications'. One round:

1. marks up to 100 rows with work (a `delete` or `delete_prefix` row, and any row past `expires_at`) that have
   no mark, or one older than 10 minutes. On Postgres with `FOR UPDATE SKIP LOCKED`;
2. processes up to 8 at a time, outside any transaction, each call to the disk with a 5 s deadline and no retry:
   - `put`: aborts the S3 multipart upload and deletes the object (with no `upload_id` on S3, it lists the
     multipart uploads under the key and aborts them, since the process may have died before the id was saved);
   - `ticket` and `delete`: deletes the object;
   - `delete_prefix`: lists up to 1000 keys after the cursor, deletes them and moves the cursor; the row goes when
     the list comes back empty;
3. deletes the rows done. An object that is not there counts as done. A row that failed keeps its `last_error`
   and comes back in 10 minutes; none gives up.

- A round repeats batches for up to 10 s, then unmarks what it marked and did not process.
- **The mark is the line between claiming and sweeping.** A row claimed in a transaction still open is locked and
  skipped, and a row already marked can no longer be claimed.
- On a local disk the round also deletes the files of `.rwfw-tmp` older than `pending_hours`.
- One `info` per round per disk (deleted, missing, failed). A row of a disk that left the config warns every
  round and shows in `/health`.
- `app.jobs().maintain()` and `app.storage().sweep()` in tests run the same function.

**`/health`** has a `storage` section with the section only:

```json
"storage": {
  "table": true,
  "disks": { "files": { "driver": "local" } },
  "expired": 0, "oldest_secs": 0,
  "failing": 0, "oldest_failing_secs": 0,
  "last_errors": {},
  "gone_disks": []
}
```

`expired` counts the rows past `expires_at` that nobody swept, and `oldest_secs` the age of the oldest;
`failing` the rows that failed, with the age of the oldest; `last_errors` the last error of each disk, kept in
the process; `gone_disks` the disks with rows that are not in the config. The counts are `null` while the table
is missing or the query takes over 2 s. The mail, the notifications and the storage counts run together.

**`rwfw storage check [<disk>]`** (it runs `__rwfw storage:check` in the app's binary) talks to the provider: it
writes, reads and deletes a probe `rwfw-check/<uuid>.txt` on each disk. On S3 it also does a `HEAD` of the
bucket and, with `direct_upload`, the CORS preflight of a `PUT` from the origin of `app.url`. On a local disk it
checks the identity. A credential that cannot delete, or a wrong CORS, shows here and not in a user's first
upload:

```
files (local): write ok, read ok, delete ok, identity ok
media (s3): bucket ok, write ok, read ok, delete ok, cors ok
```

## Errors

`StorageError` is `#[non_exhaustive]`. `status()` is the status it answers with, and `From<StorageError> for
AppError` uses it: 404 is `AppError::NotFound`, 409 `AppError::Conflict`, 502 `AppError::BadGateway` (the body
says only `Bad gateway`), 422 and 429 an error of the field `file` (`.field(name)` for another), and the rest
`AppError::Internal`.

| Error | When | Status |
|---|---|---|
| `NotConfigured` | no `storage:` section | 500 |
| `UnknownDisk(name)` | `disk("x")`, or a locator, names a disk the config does not have | 500 |
| `InvalidKey { key, reason }` | the key is outside the format | 500 |
| `KeyConflict(key)` | local and memory: the key is a folder of another, or the other way | 500 |
| `Exists(key)` | `Put::at` on a taken key; a ticket's key | 409 |
| `NeedsTransaction` | `delete_in` or `delete_prefix_in` outside a transaction | 500 |
| `Busy` | SQLite: a write of the storage while a transaction of the caller holds the connection | 500 |
| `OtherTenant(key)` | a key outside the prefix of `for_tenant` | 404 |
| `NotFound(key)` | the object does not exist | 404 |
| `NoAppUrl` | `Serve::absolute()` without `app.url` | 500 |
| `NotPublic(disk)` | `public_url` on a disk without the option | 500 |
| `TooLarge { max }` | above the limit | 422 |
| `TypeNotAllowed(type)` | the type is not in the list | 422 |
| `TypeMismatch(type)` | the bytes, or the key's extension, do not match the type | 422 |
| `Empty` | an empty file of an inline type, a ticket for 0 bytes | 422 |
| `NotPending` | already claimed, expired or being swept | 422 |
| `InvalidTicket` | a token with a wrong HMAC, or another user's or tenant's | 422 |
| `UploadMissing` | `confirm` did not find the object | 422 |
| `UploadMismatch` | the uploaded size differs from the declared one | 422 |
| `DirectUploadOff(disk)` | `direct_upload` on an S3 disk without `direct_upload: true` | 500 |
| `TooManyTickets` | `open_tickets_per_user` reached | 429 |
| `Provider { status, code, message }` | S3 answered an error; no signed URL in the text | 502 |
| `Io(error)`, `Database(message)` | the disk or the database failed | 500 |

A form body above `form_max_mb` is `AppError::PayloadTooLarge` (413), not a `StorageError`. 422 kinds show on
the form's field; `is_field_error()` tells them.

## Tests

Under the test harness every disk is a `memory` with its name, so a test needs the `storage:` section in the
config and no folder or credential. `app.storage()` gives a `TestStorage`:

```rust
#[rwfw_macros::test]
async fn the_cover_is_stored(app: TestApp) {
    let ticket: UploadTicket = app
        .post("/posts/uploads")
        .json(&json!({ "filename": "cover.png", "content_type": "image/png", "byte_size": PNG.len() }))
        .await
        .assert_ok()
        .json();
    app.storage().upload(&ticket, PNG).await;                       // the browser's PUT
    app.post("/posts").form(&[("title", "Hi"), ("cover", ticket.token.as_str())]).await.assert_redirect("/posts");

    let post = Post::last(app.db()).await;
    app.storage().assert_stored(&post.cover);
    app.storage().assert_no_pending().await;
}
```

| Call | What |
|---|---|
| `files(disk)` | the objects of a disk: `TestFile { key, size, content_type }` |
| `bytes(key)` | `Option<Bytes>`; a key or a locator |
| `assert_stored(key)`, `assert_missing(key)` | |
| `pending().await` | the rows of `rwfw_storage_pending`: `PendingFile { disk, key, kind, tenant, attempts, last_error }`, `kind` being `put`, `ticket`, `delete` or `delete_prefix` |
| `assert_no_pending().await` | no object waits to be claimed and no delete waits to be done |
| `upload(&ticket, bytes).await` | the browser's `PUT` of a ticket, through the framework's route, with its headers and `Content-Length`; panics unless it answers 201 |
| `sweep().await` | one round of the maintenance with the app's clock; `Swept { deleted, missing, failed }` |
| `fail_next(StorageOp::Write)` | the next operation (`Write`, `Head`, `Read`, `List`, `Delete`) fails once, as a provider's 503; `fail_next_on(disk, op)` |
| `storage()` | the app's `Storage`, to `put` in the test |

- **Time.** `app.travel(..)` past `pending_hours` and `sweep()` delete what nobody claimed, and a `delete_in`
  needs a `sweep()` to take effect. The same travel expires a signed URL:

  ```rust
  let url = app.state().storage.url(&file, Serve::default())?;
  app.get(&url).await.assert_ok();
  app.travel(chrono::Duration::minutes(61));
  app.get(&url).await.assert_status(410);
  ```

- **URLs.** The URL of a `memory` disk is the framework's route, so `app.get(url)` follows it.
- **A multipart body.** `app.post("/tickets").multipart(Multipart::new()..)` sends the body with its
  `Content-Length`:

  ```rust
  use rwfw_core::testing::Multipart;

  app.post("/tickets")
      .multipart(Multipart::new()
          .text("title", "Broken printer")
          .file("attachment", "a.pdf", "application/pdf", PDF)
          .no_file("photos"))                      // an empty file input, as a browser sends it
      .csrf_in_body()
      .await
      .assert_redirect("/tickets");
  ```

  `text(name, value)`, `file(name, filename, content_type, bytes)` and `no_file(name)` add parts in order. The
  CSRF token goes in the header, as Turbo sends it. `.csrf_in_body()` takes the jar's token, puts it as the first
  part of the multipart body (a `_csrf` field of a `.form(..)` one), and sends no header: a form without
  JavaScript.
- **The framework's tests** build the `Storage` by hand when they need another driver, since the harness makes
  every disk a `memory`: the local disk on a temporary folder, S3 against a stub of the protocol. The checks of
  `storage::s3::contract` run against the stub in the gate, and against a real bucket with
  `RWFW_S3_TEST_ENDPOINT`, `RWFW_S3_TEST_BUCKET`, `RWFW_S3_TEST_ACCESS_KEY_ID` and
  `RWFW_S3_TEST_SECRET_ACCESS_KEY` set (`cargo test -p rwfw-core --features testing,sqlite,s3 --lib
  storage::s3::contract`).

## Rules of thumb

- A new object is claimed with `claim_in` in the transaction that saves its reference; deleting is `delete_in`
  in the transaction. Never a `DELETE` of the app with a `storage.delete` next to it.
- A key never changes content. To replace a file, write a new key, claim it and `delete_in` the old one.
- The app keeps the locator (`file.locator()`), not the key and not a URL.
- A URL is generated when the page renders, with `storage.url(..)`, never saved. For access that must be checked
  on each request, `respond`.
- `Serve::attachment(name)` by default. `inline` only for an image or a PDF the user sees in the page; `trusted`
  only for a file the app produced.
- A browser form with a file is `<x-upload>`. `storage::Form` is for a client that posts the file in the body.
- Check who may send in the ticket route: it is where the folder, the size and the types are decided. Add a
  `limits` rule when there is no user.
- On SQLite, `put`, `confirm` and `Form::read` come before `db.begin()`.
- In a tenant app, `state.storage.for_tenant(&scope)` for everything: the prefix is the isolation.
- `public_url` only for what is public, on a domain apart from the app's.
- Run `rwfw storage check` after changing a credential, a bucket or its CORS, and in the deploy.
- The `local` disk needs one volume, the same for the web and the worker.
- Files go through `state.storage`: no `std::fs` or `tokio::fs` write from a handler, no presigned URL signed by
  hand, no S3 client of the app's own.
- For an agent writing code here: a new object is claimed with `claim_in` in the transaction; deleting is
  `delete_in` in the transaction; a key never changes content; the app keeps the locator.
