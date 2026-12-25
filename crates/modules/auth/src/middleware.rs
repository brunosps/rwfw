use axum::{
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use rwfw_core::app::AppState;
use rwfw_core::auth::{CurrentUser, PendingUser};
use rwfw_core::authz::guests::GuestOnly;
use rwfw_macros::route;

/// Auth guard middleware: no session goes to `/auth/login`. In `required`, a user without a
/// confirmed email goes to `/auth/email/pending` (a 403 `email_not_confirmed` in JSON).
pub async fn require_auth(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    if request.extensions().get::<CurrentUser>().is_some() {
        return next.run(request).await;
    }
    let path = request.uri().path().to_string();
    if request.extensions().get::<PendingUser>().is_some() {
        return rwfw_core::auth::pending_refusal(&path, request.headers(), false);
    }
    // In a guest's request the session's account may be no member of the tenant.
    let left_out = request.extensions().get::<GuestOnly>().is_some();
    let session = rwfw_core::auth::extract_session_token(request.headers());
    let found = match session.filter(|_| !left_out) {
        Some(token) => match rwfw_core::auth::find_current_user(&state.db, &token).await {
            Ok(user) => user,
            Err(error) => {
                tracing::warn!(error = %error, "Failed to validate auth session");
                None
            }
        },
        None => None,
    };
    let Some(user) = found else {
        return Redirect::to(&route!("/auth/login")).into_response();
    };
    match rwfw_core::auth::admit(user, &state) {
        Ok(user) => {
            request.extensions_mut().insert(user);
            next.run(request).await
        }
        Err(_) => rwfw_core::auth::pending_refusal(&path, request.headers(), false),
    }
}
