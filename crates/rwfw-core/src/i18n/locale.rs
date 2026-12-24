//! The locale of a request: [`Locale`], the app's [`LocaleResolver`], and the task-local copy
//! that code without the request reads ([`current`]).
//!
//! **Stage 0 of R38:** the types and the signatures. Stage A writes the layer that resolves the
//! locale in two phases, the task-local scope around the request, the `Content-Language`, the
//! prop and the reaction to a missing key in [`Locale::t_with`].

use std::convert::Infallible;
use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::HeaderMap;
use axum::http::request::Parts;

use super::catalog::Catalog;
use crate::app::AppState;
use crate::auth::CurrentUser;

tokio::task_local! {
    static CURRENT: Locale;
}

/// The locale of the running request (or of the job, or the mail being rendered), when there is
/// one: what `t()` reads when its template's context has no `locale`, and what an
/// `AppError::Validation` built in a use case is translated with.
pub fn current() -> Option<Locale> {
    CURRENT.try_with(Clone::clone).ok()
}

/// Run `future` with `locale` as [`current`].
pub(crate) async fn scope<F: Future>(locale: Locale, future: F) -> F::Output {
    CURRENT.scope(locale, future).await
}

/// A locale and the catalog to translate in it: an extension of the request and an extractor.
/// Without the layer that resolves it (a router of its own, a test with `Router::new()`), the
/// extractor gives `app.locale`.
///
/// ```ignore
/// async fn resend(locale: Locale, ..) -> Result<Redirect, AppError> {
///     Ok(Redirect::to("/").with_success(locale.t_with(i18n::key!("auth.flash.sent"), &[("email", &email)])))
/// }
/// ```
#[derive(Clone)]
pub struct Locale {
    tag: Arc<str>,
    catalog: Catalog,
}

impl std::fmt::Debug for Locale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Locale").field(&self.tag).finish()
    }
}

impl Locale {
    /// `tag` is already canonical ([`super::locale_tag`]).
    pub(crate) fn new(tag: &str, catalog: Catalog) -> Self {
        Self {
            tag: Arc::from(tag),
            catalog,
        }
    }

    /// A locale with an empty catalog.
    pub(crate) fn fixed(tag: &str) -> Self {
        Self::new(tag, Catalog::empty())
    }

    /// The BCP 47 tag, canonical: `pt-BR`.
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// The catalog this locale translates with.
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// The text of `key`.
    pub fn t(&self, key: &str) -> String {
        self.t_with(key, &[])
    }

    /// The text of `key`, with `args` filling its `{name}`s: plain text, never escaped here.
    pub fn t_with(&self, key: &str, args: &[(&str, &dyn Display)]) -> String {
        let _ = (key, args);
        todo!("R38 stage A: the text and the reaction to a missing key")
    }

    /// The text of `key` in the plural form of `count`, which also fills `{count}`.
    pub fn t_n(&self, key: &str, count: i64, args: &[(&str, &dyn Display)]) -> String {
        let _ = (key, count, args);
        todo!("R38 stage A: the plural")
    }
}

impl FromRequestParts<AppState> for Locale {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Infallible> {
        Ok(parts
            .extensions
            .get::<Locale>()
            .cloned()
            .unwrap_or_else(|| state.default_locale()))
    }
}

type FromRequestFn = Arc<dyn Fn(&Parts) -> Option<String> + Send + Sync>;
type ForUserFn =
    Arc<dyn Fn(ForUser) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> + Send + Sync>;

/// How the app chooses the locale of a request, in two phases: from the request alone (a
/// cookie, a header), outside the CSRF check, and then from the signed-in user, after the shared
/// props loaded it. What either returns goes through [`super::locale_tag`]; a tag that is not
/// one, or a locale no catalog has, is `app.locale`.
///
/// ```ignore
/// RwfwApp::new(config).locale(
///     LocaleResolver::new()
///         .from_request(|parts| cookie(parts, "locale"))
///         .for_user(|user| async move { saved_locale(&user.state, user.user.id).await }),
/// )
/// ```
#[derive(Clone, Default)]
pub struct LocaleResolver {
    pub(crate) from_request: Option<FromRequestFn>,
    pub(crate) for_user: Option<ForUserFn>,
}

impl std::fmt::Debug for LocaleResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocaleResolver")
            .field("from_request", &self.from_request.is_some())
            .field("for_user", &self.for_user.is_some())
            .finish()
    }
}

impl LocaleResolver {
    pub fn new() -> Self {
        Self::default()
    }

    /// The first phase: from the request alone, synchronous. It runs on every request but
    /// `/assets`, `/vendor`, `/__rwfw` and `/health`.
    pub fn from_request(
        mut self,
        resolve: impl Fn(&Parts) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.from_request = Some(Arc::new(resolve));
        self
    }

    /// The second phase: for a signed-in user, after the shared props. `Some` replaces what the
    /// first phase chose, which [`ForUser::chosen`] carries.
    pub fn for_user<F, Fut>(mut self, resolve: F) -> Self
    where
        F: Fn(ForUser) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<String>> + Send + 'static,
    {
        self.for_user = Some(Arc::new(move |user| Box::pin(resolve(user))));
        self
    }
}

/// What the second phase of a [`LocaleResolver`] gets.
#[non_exhaustive]
pub struct ForUser {
    pub user: CurrentUser,
    /// The first phase's choice, already canonical; `None` when it chose nothing.
    pub chosen: Option<String>,
    pub headers: HeaderMap,
    pub state: AppState,
}

/// The app's locales: the catalog, `app.locale` and the resolver, built at the boot.
pub(crate) struct I18n {
    pub(crate) catalog: Catalog,
    pub(crate) default: Locale,
    pub(crate) resolver: LocaleResolver,
    /// `i18n.strict`: a fallback to `en` fails a test.
    pub(crate) strict: bool,
}

impl I18n {
    pub(crate) fn new(catalog: Catalog, tag: &str, resolver: LocaleResolver, strict: bool) -> Self {
        Self {
            default: Locale::new(tag, catalog.clone()),
            catalog,
            resolver,
            strict,
        }
    }
}
