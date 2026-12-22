//! `/demo/files`, the dogfood of R27's storage (`docs/specs/r27-storage.md`, sections 9, 10 and
//! 18): a form with `<x-upload>`, which sends the file straight to the disk before the form goes.
//! `POST /demo/files/uploads` gives the browser its ticket; `POST /demo/files` confirms the ticket
//! the form carries, claims the upload in the request's connection and writes the row of
//! `demo_files`, both together. The list links each file with a signed URL of `storage.url`.

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use rwfw_core::app::AppState;
use rwfw_core::error::AppError;
use rwfw_core::scope::{Scope, ScopedDb};
use rwfw_core::sql::{Sql, sql};
use rwfw_core::storage::{DirectUpload, Serve, TicketRequest};
use rwfw_core::view::View;
use rwfw_macros::route;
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
        "SELECT locator, filename, byte_size FROM demo_files ORDER BY created_at DESC, id DESC"
    )
    .all(&state.db)
    .await?;
    let mut files = Vec::with_capacity(rows.len());
    for row in rows {
        let locator: String = row.try_get("", "locator")?;
        let filename: String = row.try_get("", "filename")?;
        let size: i64 = row.try_get("", "byte_size")?;
        let url = state.storage.url(&locator, Serve::attachment(&filename))?;
        files.push(serde_json::json!({ "filename": filename, "size": size, "url": url }));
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
    #[validate(length(min = 1, message = "Choose a file."))]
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
    let stored = pending.claim_in(&db).await?;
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
    .execute(&db)
    .await?;
    Ok(Redirect::to(&route!("/demo/files")))
}
