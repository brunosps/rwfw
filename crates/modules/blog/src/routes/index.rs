use axum::response::Redirect;
use axum::routing;
use rwfw_core::app::AppState;
use rwfw_macros::route;

pub fn route() -> axum::routing::MethodRouter<AppState> {
    routing::get(get)
}

/// GET /blog - module root redirects to the (public) post list.
async fn get() -> Redirect {
    Redirect::to(&route!("/blog/posts"))
}
