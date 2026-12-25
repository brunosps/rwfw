//! `/demo/files`, the dogfood of R27's storage (`docs/specs/r27-storage.md`, sections 9, 10 and
//! 18): a form with `<x-upload>`, which sends the file straight to the disk before the form goes.
//! `POST /demo/files/uploads` gives the browser its ticket; `POST /demo/files` confirms the ticket
//! the form carries, claims the upload in the request's connection and writes the row of
//! `demo_files`, both together. The list links each file with a signed URL of `storage.url`.

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::scope::{Scope, ScopedDb};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::storage::{DirectUpload, FileRule, Form, Pending, Rules, Serve, TicketRequest};
use rwfw_core::view::View;
use rwfw_macros::route;
use sea_orm::TransactionTrait;
use validator::Validate;

/// The most a demo file may have: the ticket refuses a bigger one, so the browser says it before
/// sending a byte.
const MAX_BYTES: u64 = 1024 * 1024;

/// `GET /demo/files`: the files, the newest first, and the form. Without a `storage:` section the
/// page says so and has no form.
pub async fn show(State(state): State<AppState>, v: View) -> Result<Response, AppError> {
    if !state.storage.is_configured() {
        return Ok(v
            .render(
                "demo/files",
                serde_json::json!({ "configured": false, "files": [] }),
            )
            .into_response());
    }
    let rows = sql!(
        "SELECT id, locator, filename, byte_size FROM demo_files ORDER BY created_at DESC, id DESC"
    )
    .all(&state.db)
    .await?;
    let mut files = Vec::with_capacity(rows.len());
    for row in rows {
        let id: i64 = row.try_get("", "id")?;
        let locator: String = row.try_get("", "locator")?;
        let filename: String = row.try_get("", "filename")?;
        let size: i64 = row.try_get("", "byte_size")?;
        let url = state.storage.url(&locator, Serve::attachment(&filename))?;
        files.push(serde_json::json!({ "id": id, "filename": filename, "size": size, "url": url }));
    }
    Ok(v.render(
        "demo/files",
        serde_json::json!({ "configured": true, "files": files }),
    )
    .into_response())
}

/// `POST /demo/files/uploads`: the ticket for one file, in JSON, as `<x-upload>` asks for it.
pub async fn ticket(
    State(state): State<AppState>,
    scope: Scope,
    Json(request): Json<TicketRequest>,
) -> Result<Response, AppError> {
    let ticket = state
        .storage
        .direct_upload(
            &scope,
            DirectUpload::new("demo", &request).max_bytes(MAX_BYTES),
        )
        .await?;
    Ok(Json(ticket).into_response())
}

/// The form: the token `<x-upload name="file">` put in its hidden field.
#[rwfw_macros::input(authorize = anyone)]
#[derive(Debug, serde::Deserialize, Validate)]
pub struct SaveFile {
    #[serde(default)]
    #[validate(length(min = 1, message = "demo.files.choose_a_file"))]
    pub file: String,
}

/// `POST /demo/files`: confirm the ticket (before anything holds the connection: on SQLite the
/// transaction would), claim the upload and write the row, and go back to the list. A ticket that
/// does not confirm is an error of the field `file`, and the form goes back to its page with it.
pub async fn save(
    State(state): State<AppState>,
    scope: Scope,
    db: ScopedDb,
    form: SaveFile,
) -> Result<Redirect, AppError> {
    let pending = state
        .storage
        .confirm(&scope, &form.file)
        .await
        .map_err(|e| e.field("file"))?;
    insert(&db, pending).await?;
    Ok(Redirect::to(&route!("/demo/files")))
}

/// Claim the file and write its row in one transaction: on SQLite, where `db` commits each
/// statement, a failed `INSERT` would leave a claimed file without a row.
async fn insert(db: &ScopedDb, pending: Pending) -> Result<(), AppError> {
    let tx = db.begin().await?;
    let stored = pending.claim_in(&tx).await?;
    let locator = stored.locator();
    let filename = stored.filename().unwrap_or("file").to_string();
    let size = i64::try_from(stored.size())
        .map_err(|_| AppError::Internal(anyhow::anyhow!("a file too big for a bigint")))?;
    let content_type = stored.content_type().to_string();
    let now = Sql::now();
    sql!(
        "INSERT INTO demo_files (locator, filename, byte_size, content_type, created_at) \
         VALUES ({locator}, {filename}, {size}, {content_type}, {now})"
    )
    .execute(&tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// `POST /demo/files/form`: the same page's second form, a plain multipart one the server reads
/// itself (`storage::Form`, as the last extractor). The file goes to the storage as it arrives,
/// before the transaction; a field error (too big) is an `AppError::Validation` and the framework
/// sends the form back to its page with `errors` and `old`.
pub async fn save_form(
    State(state): State<AppState>,
    db: ScopedDb,
    form: Form,
) -> Result<Redirect, AppError> {
    // `upload`, not `file`: the direct upload's form above shows `errors.file`.
    let mut form = form
        .read(
            &state.storage,
            Rules::new().file("upload", FileRule::new("demo").max_bytes(MAX_BYTES)),
        )
        .await?;
    // A required rule: `read` already answered "choose a file" without one.
    let pending = form
        .take("upload")
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("the upload rule is required")))?;
    insert(&db, pending).await?;
    Ok(Redirect::to(&route!("/demo/files")))
}

/// `POST /demo/files/{id}/delete`: the row and the object go together. `delete_in` marks the
/// object for the maintenance, which deletes it after this commit.
pub async fn delete(
    State(state): State<AppState>,
    db: ScopedDb,
    Path(id): Path<i64>,
) -> Result<Redirect, AppError> {
    let tx = db.begin().await?;
    let Some(row) = sql!("SELECT locator FROM demo_files WHERE id = {id}")
        .optional(&tx)
        .await?
    else {
        return Err(AppError::NotFound(format!("file {id}")));
    };
    let locator: String = row.try_get("", "locator")?;
    state.storage.delete_in(&tx, &locator).await?;
    sql!("DELETE FROM demo_files WHERE id = {id}")
        .execute(&tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to(&route!("/demo/files")))
}
