//! Guests (R34): whoever has no account and opens one thing by a link in an email.
//!
//! - A [`Grant`] says who (an email), what (one resource and a role of its type) and until when.
//!   mod-auth gives it and mails the link (`mod_auth::guests`); the engine only reads it.
//! - Opening the link leaves a cookie in the browser. It counts only on the routes marked with
//!   [`.guests()`](Guests::guests): on any other route the cookie is not read, and the guest is
//!   nobody.
//! - On a marked route each check has one [`Actor`]: the signed-in account when a role of it allows
//!   the action, else the grant. Their roles never add up.
//! - An answer to a guest that checked no resource becomes a 500, in production too: a marked route
//!   cannot forget the check.
//!
//! The guide is `docs/AUTH.md`.

#[doc(hidden)]
pub mod store;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::extract::{OriginalUri, Request, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Redirect, Response};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::verify::{Logged, VerifyMode, broken, forgot, route_of};
use super::{Named, Policy, Principal, Who};
use crate::api_tokens::TokenActor;
use crate::app::AppState;
use crate::auth::{CurrentUser, PendingUser, email_key};
use crate::config::AppConfig;
use crate::error::AppError;
use crate::view::shared::SharedProps;

/// Where a guest without a live access goes: mod-auth's page.
const GUEST_PATH: &str = "/auth/guest";

/// Someone known only by the link they opened. It is never a
/// [`CurrentUser`](crate::auth::CurrentUser) nor an admin.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Guest {
    /// The email the link went to.
    pub email: String,
    pub name: Option<String>,
    /// The grant that answers, in a `refine` and in an [`Actor`]. `None` in
    /// [`Authz::principal`](super::Authz::principal), where no check picked one.
    pub grant: Option<Uuid>,
    /// The account behind that grant, for an account limited to one resource.
    pub account: Option<Uuid>,
}

/// Who answered a check: what an app writes in its own record.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Actor {
    /// The signed-in account.
    User(Uuid),
    /// A guest, with the grant that allowed the action.
    Guest(Guest),
    /// An API token (R35).
    Token(TokenActor),
}

impl Actor {
    /// The account: the signed-in one, or the one behind the guest's grant. `None` for an API
    /// token, whose owner did not act: keep [`token_id`](Self::token_id) in the record.
    pub fn user_id(&self) -> Option<Uuid> {
        match self {
            Actor::User(id) => Some(*id),
            Actor::Guest(guest) => guest.account,
            Actor::Token(_) => None,
        }
    }

    /// The API token that did it.
    pub fn token_id(&self) -> Option<Uuid> {
        match self {
            Actor::Token(token) => Some(token.id),
            Actor::User(_) | Actor::Guest(_) => None,
        }
    }

    /// The grant that allowed the action, for a guest.
    pub fn grant_id(&self) -> Option<Uuid> {
        match self {
            Actor::User(_) | Actor::Token(_) => None,
            Actor::Guest(guest) => guest.grant,
        }
    }
}

/// What a guest may open: one resource, one role, until a date.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Grant {
    pub id: Uuid,
    /// The resource's tenant ([`Resource::tenant`](super::Resource::tenant)).
    pub tenant: Option<String>,
    /// The `KIND` of the resource's type.
    pub resource_kind: String,
    /// The resource's id as `rwfw_memberships` writes it: a `Uuid` without hyphens and in lower
    /// case, an integer in decimal, a `String` as it is.
    pub resource_id: String,
    /// The role, by name.
    pub role: String,
    pub email: String,
    pub name: Option<String>,
    pub locale: Option<String>,
    /// The account behind it, for an account limited to one resource.
    pub user_id: Option<Uuid>,
    pub invited_by: Option<Uuid>,
    pub title: String,
    /// The page the link leads to.
    pub opens: String,
    /// What the app gave for the mail.
    pub context: serde_json::Value,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl Grant {
    /// Neither revoked nor past its date.
    pub fn is_live(&self) -> bool {
        self.revoked_at.is_none() && self.expires_at > crate::clock::now()
    }

    /// The canonical form of the email ([`email_key`]).
    pub fn email_key(&self) -> String {
        email_key(&self.email)
    }

    /// The guest this grant makes, as the one that answers.
    fn guest(&self) -> Guest {
        Guest {
            email: self.email.clone(),
            name: self.name.clone(),
            grant: Some(self.id),
            account: self.user_id,
        }
    }

    /// Whether it is on the resource `id` (its canonical text) of the type `kind`, in `tenant`
    /// (`''` for none).
    fn is_on(&self, kind: &str, id: &str, tenant: &str) -> bool {
        self.resource_kind == kind && self.resource_id == id && self.is_in(tenant)
    }

    fn is_in(&self, tenant: &str) -> bool {
        self.tenant.as_deref().unwrap_or_default() == tenant
    }

    /// The role, among the ones of the type: a name the code does not know gives none.
    fn role_of<P: Policy>(&self) -> Option<P::Role> {
        let role = P::Role::from_name(&self.role);
        if role.is_none() {
            super::query::warn_unknown_role(&self.resource_kind, &self.role);
        }
        role
    }

    pub(super) fn actor(&self) -> Actor {
        Actor::Guest(self.guest())
    }

    /// Who asks when this grant answers, with `roles`.
    pub(super) fn who<R: Named>(&self, roles: Vec<R>) -> Who<R> {
        Who::new(Principal::Guest(self.guest()), roles)
    }
}

/// What the cookie of the request opened: a request extension of a marked route, never empty.
#[derive(Clone, Debug)]
pub(crate) struct GuestAccess {
    /// The hash of the cookie, to read it again ([`Authz::fresh`](super::Authz::fresh)).
    pub(crate) cookie: String,
    /// The live grants, the last one opened first. All have the same email.
    pub(crate) grants: Vec<Grant>,
}

impl GuestAccess {
    pub(crate) fn new(cookie: String, grants: Vec<Grant>) -> Option<Self> {
        (!grants.is_empty()).then_some(GuestAccess { cookie, grants })
    }

    /// The guest before any check, with no grant picked.
    pub(crate) fn guest(&self) -> Guest {
        let first = &self.grants[0];
        Guest {
            email: first.email.clone(),
            name: self.grants.iter().find_map(|grant| grant.name.clone()),
            grant: None,
            account: None,
        }
    }

    /// Whose upload tickets these are: the same through every link the email opens. A keyed digest,
    /// which a list of emails does not reverse.
    pub(crate) fn ticket_owner(&self, config: &AppConfig) -> String {
        let key = self.grants[0].email_key();
        format!(
            "guest:{}",
            crate::auth::keyed_hash(config, "auth.guest.ticket", &key)
        )
    }

    /// The grant that answers for the resource of `P` whose root is `root` (its canonical text),
    /// with its role.
    pub(super) fn on<P: Policy>(&self, root: &str, tenant: &str) -> Option<(&Grant, P::Role)> {
        let kind = <P::Root as super::Resource>::KIND;
        let grant = self
            .grants
            .iter()
            .find(|grant| grant.is_on(kind, root, tenant))?;
        Some((grant, grant.role_of::<P>()?))
    }

    /// The grants of `tenant` on the root of `P` whose role allows `action`.
    pub(super) fn allowing<P: Policy>(
        &self,
        tenant: &str,
        action: P::Action,
    ) -> impl Iterator<Item = &Grant> {
        let kind = <P::Root as super::Resource>::KIND;
        self.grants.iter().filter(move |grant| {
            grant.resource_kind == kind
                && grant.is_in(tenant)
                && grant
                    .role_of::<P>()
                    .is_some_and(|role| P::allows(role, action))
        })
    }

    /// Whether a grant is on a type whose memberships are the root's of `P`.
    pub(super) fn reaches<P: Policy>(&self) -> bool {
        let kind = <P::Root as super::Resource>::KIND;
        self.grants.iter().any(|grant| grant.resource_kind == kind)
    }

    /// Whether a grant is in `tenant`: the door of `scope::..member::<R>()`.
    pub(crate) fn enters(&self, tenant: &str) -> bool {
        !tenant.is_empty() && self.grants.iter().any(|grant| grant.is_in(tenant))
    }
}

/// The name of the guest's cookie: with the `__Host-` prefix but in development, where there is no
/// HTTPS.
#[doc(hidden)]
pub fn cookie_name(config: &AppConfig) -> &'static str {
    if config.is_development() {
        "rwfw_guest"
    } else {
        "__Host-rwfw_guest"
    }
}

/// Whether the request is a guest's: with access by a grant, or a session that is only that.
pub(crate) fn is_guest(extensions: &axum::http::Extensions) -> bool {
    extensions.get::<Arc<GuestAccess>>().is_some() || extensions.get::<GuestOnly>().is_some()
}

/// The value of the guest's cookie in a request, on any route: mod-auth's pages read it too.
#[doc(hidden)]
pub fn cookie_of(headers: &HeaderMap, config: &AppConfig) -> Option<String> {
    let name = cookie_name(config);
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'))
        .find_map(|cookie| {
            let (key, value) = cookie.trim().split_once('=')?;
            (key == name && !value.is_empty()).then(|| value.to_string())
        })
}

/// The `Set-Cookie` of a guest, for `seconds`: until the end of the grant that ends last.
#[doc(hidden)]
pub fn cookie(config: &AppConfig, token: &str, seconds: i64) -> String {
    let secure = if config.is_development() {
        ""
    } else {
        "; Secure"
    };
    format!(
        "{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
        cookie_name(config),
        seconds.max(0),
    )
}

/// The app, for the layer: the module's router has no state. `RwfwApp::build` puts it in an app
/// with `auth.guests` on.
#[derive(Clone)]
pub(crate) struct Door(pub(crate) AppState);

/// The request went through a marked group already.
#[derive(Clone, Copy)]
struct Marked;

/// What the checks of a request with a guest did, for the layer.
#[derive(Debug, Default)]
pub(crate) struct Checks {
    /// A check of a resource ran: what `anyone`, `can("x")` and `skip` do not set.
    pub(crate) ran: AtomicBool,
    /// One refused a resource that a live grant sees: the refusal is of that grant, and not of an
    /// access that ended.
    pub(crate) refused: AtomicBool,
}

/// [`Checks`], in the request's extensions.
#[derive(Clone, Debug, Default)]
pub(crate) struct Checked(pub(crate) Arc<Checks>);

/// `.guests()` on a group of routes: a guest's cookie counts on the routes added before it, in an
/// app with `auth.guests` on.
///
/// ```ignore
/// Router::new()
///     .route("/trips/{id}/documents", get(documents).post(send))
///     .guests()
/// ```
///
/// - Every answer to a guest must have checked a resource (`find`, `require`, `can`, `filter`,
///   `can_many`, `#[input(authorize = can_on(..))]`): one that did not becomes a 500, in production
///   too. `skip`, `anyone` and `can("x")` do not count.
/// - The answers to a guest go out with `Cache-Control: private, no-store`.
/// - Whoever comes with neither an account nor a cookie goes to `/auth/guest` instead of the login,
///   and so does whoever comes with an access past its days, who may ask for a new link there. A
///   refusal on what another access, still live, sees goes out as it is.
pub trait Guests {
    fn guests(self) -> Self;
}

impl Guests for Router<AppState> {
    fn guests(self) -> Self {
        self.layer(from_fn_with_state(
            Arc::new(Logged::default()),
            guests_middleware,
        ))
    }
}

async fn guests_middleware(
    State(logged): State<Arc<Logged>>,
    mut request: Request,
    next: Next,
) -> Response {
    let state = request
        .extensions()
        .get::<Door>()
        .map(|door| door.0.clone());
    let Some(state) = state else {
        // `auth.guests` is off, or a router outside `RwfwApp`: nobody is a guest.
        return next.run(request).await;
    };
    if request.extensions().get::<Marked>().is_some() {
        return next.run(request).await;
    }
    request.extensions_mut().insert(Marked);

    let cookie =
        cookie_of(request.headers(), &state.config).map(|token| crate::auth::token_hash(&token));
    let opened = match &cookie {
        None => store::Opened::default(),
        Some(hash) => match store::opened(&state.db, hash).await {
            Ok(opened) => opened,
            Err(error) => return AppError::from(error).into_response(),
        },
    };
    let expired = !opened.expired.is_empty();
    let access = cookie
        .and_then(|cookie| GuestAccess::new(cookie, opened.live))
        .map(Arc::new);

    let door = Asked::of(&request, &state);
    let someone = request.extensions().get::<CurrentUser>().is_some()
        || request.extensions().get::<PendingUser>().is_some();
    let checked = Checked::default();
    if let Some(access) = &access {
        let guest = access.guest();
        if let Some(SharedProps(props)) = request.extensions_mut().get_mut::<SharedProps>()
            && let Some(props) = props.as_object_mut()
        {
            props.insert(
                "guest".to_string(),
                serde_json::json!({ "email": guest.email, "name": guest.name }),
            );
        }
        request.extensions_mut().insert(access.clone());
        request.extensions_mut().insert(checked.clone());
        if request.extensions().get::<CurrentUser>().is_some() {
            let (mut parts, body) = request.into_parts();
            if let Some(failed) = leave_strangers_out(&mut parts, &state).await {
                return failed;
            }
            request = Request::from_parts(parts, body);
        }
    }
    let mode = request
        .extensions()
        .get::<VerifyMode>()
        .copied()
        .unwrap_or_default();
    let method = request.method().clone();
    let route = route_of(&request);

    let mut response = next.run(request).await;

    let nobody = !someone && access.is_none();
    let ended = expired && !checked.0.refused.load(Ordering::Relaxed);
    if door.browser && ((nobody && asks_to_sign_in(&response)) || (ended && refuses(&response))) {
        return to_the_door(&door.back, response);
    }
    if access.is_none() {
        return response;
    }
    if !checked.0.ran.load(Ordering::Relaxed) && forgot(&method, &route, &response) {
        if !mode.test && logged.first(&format!("{method} {route}")) {
            tracing::error!(
                target: "rwfw::authz",
                %method,
                route = %route,
                "the route answered a guest without checking a resource (.guests()), so the answer \
                 became a 500: check with `authz.find`, `authz.require`, `authz.filter` or \
                 `#[input(authorize = can_on(..))]`, or leave the route out of the marked group"
            );
        }
        let text =
            format!("{method} {route} answered a guest without checking a resource (.guests())");
        response = broken(mode, &text);
    }
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

/// The request is only a guest's ([`Scope::guest_only`](crate::scope::Scope::guest_only)): the
/// account of the session, with this id, is no member of the tenant and is not there. A request
/// extension, so that nothing reads it from the session's cookie again.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct GuestOnly(pub Uuid);

impl GuestOnly {
    pub(crate) fn leave_out(extensions: &mut axum::http::Extensions) {
        if let Some(user) = extensions.remove::<CurrentUser>() {
            extensions.insert(GuestOnly(user.id));
        }
    }
}

/// Resolve the scope before the handler reads who is signed in. A resolver that refuses does it
/// again when the route asks for the scope; one that failed is the answer, since nobody knows
/// whether the account is a member.
async fn leave_strangers_out(parts: &mut Parts, state: &AppState) -> Option<Response> {
    let error = crate::scope::resolve_ahead(parts, state).await.err()?;
    let response = error.into_response();
    response.status().is_server_error().then_some(response)
}

/// What the layer reads of the request before the handler takes it.
struct Asked {
    /// A page or a form of a browser: not JSON, not a live validation.
    browser: bool,
    /// Where the login comes back to.
    back: String,
}

impl Asked {
    fn of(request: &Request, state: &AppState) -> Self {
        let headers = request.headers();
        // Inside a nested router the URI has lost its prefix.
        let path = match request.extensions().get::<OriginalUri>() {
            Some(original) => original.0.path(),
            None => request.uri().path(),
        };
        let browser = !crate::precognition::is_precognitive(headers)
            && !crate::flash::wants_json(path, headers);
        let back = crate::view::shared::asked_page(request).unwrap_or_else(|| {
            crate::flash::back_url(headers, &[], state.config.app_url().as_deref())
        });
        Asked { browser, back }
    }
}

/// The answer sends to the login: nobody is signed in where someone is needed.
fn asks_to_sign_in(response: &Response) -> bool {
    let extensions = response.extensions();
    extensions
        .get::<crate::auth::SignInRequired>()
        .is_some_and(|required| !required.pending)
        || extensions.get::<crate::auth::LoginRedirect>().is_some()
}

/// The answer refuses, or hides, what was asked for.
fn refuses(response: &Response) -> bool {
    asks_to_sign_in(response)
        || matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        )
}

/// `/auth/guest` in the place of `response`: "open the link of your email", the way to a new link,
/// and to the login. What the handler wrote rolls back as with the answer it replaces.
fn to_the_door(back: &str, replaced: Response) -> Response {
    let query = serde_urlencoded::to_string([("return_to", back)]).unwrap_or_default();
    let mut response =
        crate::auth::refused(Redirect::to(&format!("{GUEST_PATH}?{query}")).into_response());
    if replaced
        .extensions()
        .get::<crate::scope::Rollback>()
        .is_some()
    {
        response.extensions_mut().insert(crate::scope::Rollback);
    }
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::authz::points::fixture::{Doc, DocAction, DocRole};

    pub(in crate::authz) fn grant(id: u128, resource: &str, role: &str) -> Grant {
        let now = crate::clock::now();
        Grant {
            id: Uuid::from_u128(id),
            tenant: None,
            resource_kind: "doc".into(),
            resource_id: resource.into(),
            role: role.into(),
            email: "Ana@Example.com".into(),
            name: None,
            locale: None,
            user_id: None,
            invited_by: None,
            title: "A document".into(),
            opens: "/docs/1".into(),
            context: serde_json::Value::Null,
            expires_at: now + chrono::Duration::days(7),
            revoked_at: None,
            created_at: now,
        }
    }

    fn access(grants: Vec<Grant>) -> GuestAccess {
        GuestAccess::new("hash".into(), grants).expect("a grant")
    }

    #[test]
    fn a_cookie_without_a_live_grant_is_nobody() {
        assert!(GuestAccess::new("hash".into(), Vec::new()).is_none());
    }

    #[test]
    fn a_grant_answers_only_for_its_resource_in_its_tenant() {
        let mut other = grant(2, "2", "owner");
        other.tenant = Some("acme".into());
        let access = access(vec![grant(1, "1", "reader"), other]);
        let on = |root: &str, tenant: &str| {
            access
                .on::<Doc>(root, tenant)
                .map(|(grant, role)| (grant.id.as_u128(), role))
        };
        assert_eq!(on("1", ""), Some((1, DocRole::Reader)));
        assert_eq!(on("2", "acme"), Some((2, DocRole::Owner)));
        assert_eq!(on("2", ""), None);
        assert_eq!(on("1", "acme"), None);
        assert_eq!(on("3", ""), None);
        assert!(access.enters("acme"));
        assert!(!access.enters("other"));
        assert!(!access.enters(""), "no tenant is not a tenant to enter");
    }

    #[test]
    fn a_role_the_code_does_not_know_gives_nothing() {
        let access = access(vec![grant(1, "1", "captain")]);
        assert!(access.on::<Doc>("1", "").is_none());
        assert_eq!(access.allowing::<Doc>("", DocAction::View).count(), 0);
    }

    #[test]
    fn a_ticket_stays_the_guests_through_another_link() {
        let first = access(vec![grant(1, "1", "reader")]);
        let mut again = grant(2, "2", "reader");
        again.email = "ana@example.COM".into();
        let config = AppConfig::for_test("sqlite::memory:").unwrap();
        let owner = first.ticket_owner(&config);
        assert_eq!(owner, access(vec![again]).ticket_owner(&config));
        assert!(!owner.contains("example"), "no email in it");
    }

    #[test]
    fn the_account_behind_is_only_in_the_grant_that_answers() {
        let mut limited = grant(1, "1", "reader");
        limited.user_id = Some(Uuid::from_u128(9));
        let who = limited.who(vec![DocRole::Reader]);
        assert_eq!(who.user_id(), Some(Uuid::from_u128(9)));
        assert_eq!(who.principal().user_id(), None);
        assert!(!who.is_admin());
        assert_eq!(access(vec![limited]).guest().account, None);
    }

    #[test]
    fn the_cookie_is_read_by_its_whole_name() {
        let config = AppConfig::for_test("sqlite::memory:")
            .and_then(|config| config.with_override("env", "production"))
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            HeaderValue::from_static("rwfw_guest=plain; a=b; __Host-rwfw_guest=good"),
        );
        assert_eq!(cookie_of(&headers, &config).as_deref(), Some("good"));
        let set = cookie(&config, "good", 60);
        assert!(set.starts_with("__Host-rwfw_guest=good; Path=/; HttpOnly; SameSite=Lax"));
        assert!(set.ends_with("Max-Age=60; Secure"), "{set}");
    }
}
