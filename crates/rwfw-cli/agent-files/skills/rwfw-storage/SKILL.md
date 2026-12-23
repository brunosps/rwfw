---
name: rwfw-storage
description: "Keep, serve and delete files in an RWFW app: an export, an avatar, an attachment, an upload from a browser or an app. Covers `state.storage` (`put`, `Put::new`/`Put::at`, `Pending::claim_in`, `delete_in`, `get`, `head`, `list`, `url` with `Serve`, `respond`, `public_url`, `for_tenant`), the locator, the disks (`local`, `s3`), the direct upload (`DirectUpload`, `confirm`, `<x-upload>`), `storage::Form` for multipart, `rwfw storage check` and `app.storage()` in tests. Use before writing a file to disk with `std::fs`, adding an S3 client or a presigned URL by hand, a table of file paths, a multipart extractor, or a route that serves a file."
---
<!-- rwfw:generated -->

1. Run `rwfw docs storage` and read the whole guide; it is the version of RWFW this app uses.
2. Rules that matter here:
   - a new object is claimed with `claim_in` in the transaction that saves its reference: `let pending =
     state.storage.put(Put::new("exports", bytes).content_type("text/csv")).await?`, then `db.begin()`,
     `pending.claim_in(&tx).await?` and the app's `INSERT`, then `commit`. An object never claimed is deleted
     by the worker after `storage.pending_hours`; never delete it by hand;
   - deleting is `state.storage.delete_in(&tx, &locator)` in the same transaction as the app's `DELETE`: the
     worker removes the file after the commit. Outside a transaction it is `NeedsTransaction`. An
     `ON DELETE CASCADE` does not reach the storage: one `delete_in` per reference;
   - a key never changes content: `put` never overwrites. To replace a file, write a new key, claim it and
     `delete_in` the old one in the same transaction;
   - the app keeps the locator, `file.locator()` (`<disk>:<key>`), in a text column; never the key alone, a URL,
     or a path. Every call takes the locator back;
   - a link is `state.storage.url(&locator, Serve::attachment("name.pdf"))?`, made when the page renders and
     never saved: it works for at most `storage.url_minutes`. `Serve::inline()` only for an image or a PDF the
     user sees in the page, `Serve::trusted()` only for a file the app produced. For access checked on every
     request, `state.storage.respond(&locator, Serve, &headers)`. `public_url` only for what is public;
   - a browser form with a file uses `<x-upload name="cover" :url="route('/posts/uploads')" />`: the app's route
     emits the ticket with `state.storage.direct_upload(&scope, DirectUpload::new("covers", &req)
     .max_bytes(..).content_types([..]))`, and the save handler calls `confirm(&scope, &token)` before
     `db.begin()`, then `claim_in`. `.map_err(|e| e.field("cover"))` shows the error on the field. An S3 disk
     needs `direct_upload: true` and the bucket's CORS (the guide has the JSON);
   - a client that posts the file in the body (an app, an agent) uses `storage::Form` as the last extractor:
     `form.read(&storage, Rules::new().file("attachment", FileRule::new("tickets").max_mb(10)
     .types(["application/pdf"]).optional())).await?`, then `form.parse::<T>()`, `form.take("attachment")` and
     `claim_in`. A multipart form posted without Turbo needs the `_csrf` field as its first part;
   - on SQLite, `put`, `confirm` and `Form::read` come before `db.begin()` (`StorageError::Busy` otherwise);
   - in a tenant app, `state.storage.for_tenant(&scope)` for every call;
   - the `storage:` section goes in `config/default.yaml`, and `production.yaml` changes only the driver and the
     `root`. An S3 disk needs the `s3` feature of `rwfw-core` and its two credential variables. The `local` disk
     needs one volume, the same for the web and the worker, and `/storage/` in `.gitignore`. The app needs
     `migrate` (the core migration creates `rwfw_storage_pending`) and `RWFW_SECRET_KEY` in production;
   - no `std::fs` or `tokio::fs` write from a handler, no S3 SDK or presigned URL signed by hand, no table of
     file paths with a cleanup job of the app's own;
   - a test finds the file with `app.storage().assert_stored(&locator)`, `bytes(..)`, `assert_no_pending().await`;
     a browser's direct upload is `app.storage().upload(&ticket, bytes).await`; a multipart form is
     `app.post(path).multipart(Multipart::new().text(..).file(..))`, with `.csrf_in_body()` for a form without
     Turbo; `app.travel(..)` and `app.storage().sweep().await` test what expires and what is deleted.
3. Verify: `cargo test --workspace`; `rwfw storage check` against the real disk (it writes, reads and deletes a
   probe, and checks the bucket's CORS).
