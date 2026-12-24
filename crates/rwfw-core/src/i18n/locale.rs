//! The locale of a request: [`Locale`], the app's [`LocaleResolver`], and the task-local copy
//! that code without the request reads ([`current`]). The layers that resolve it for a request
//! are in [`super::layer`].

use std::convert::Infallible;
use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::HeaderMap;
use axum::http::request::Parts;

use super::catalog::{Arg, Catalog, Count};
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
    #[cfg(test)]
    pub(crate) fn fixed(tag: &str) -> Self {
        Self::new(tag, Catalog::empty())
    }

    /// The BCP 47 tag, canonical: `pt-BR`.
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// Run `future` with this locale as [`current`]: what it translates, and the mail it
    /// enqueues, speak it. For a mail to someone other than who asked for it:
    ///
    /// ```ignore
    /// state.default_locale().scope(state.mail.send_in(&db, notice)).await?;
    /// ```
    pub async fn scope<F: Future>(self, future: F) -> F::Output {
        scope(self, future).await
    }

    /// [`scope`](Self::scope) for code that does not await, such as a render.
    pub(crate) fn sync_scope<R>(&self, run: impl FnOnce() -> R) -> R {
        CURRENT.sync_scope(self.clone(), run)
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
    ///
    /// A key that is in no catalog, a `{name}` without its argument, and a text that falls back
    /// to `en` are incidents: a panic in a test (a fallback only with `i18n.strict`, which is
    /// the default), `⟦key⟧` and a `warn!` in dev, and the key and an `error!` in production
    /// (`docs/I18N.md`).
    #[track_caller]
    pub fn t_with(&self, key: &str, args: &[(&str, &dyn Display)]) -> String {
        self.say(key, Count::None, args)
    }

    /// The text of `key` in the plural form of `count`, which also fills `{count}`. A negative
    /// `count` chooses the form of its absolute value.
    #[track_caller]
    pub fn t_n(&self, key: &str, count: i64, args: &[(&str, &dyn Display)]) -> String {
        self.say(key, Count::Int(count), args)
    }

    #[track_caller]
    fn say(&self, key: &str, count: Count, args: &[(&str, &dyn Display)]) -> String {
        let args: Vec<Arg<'_>> = args
            .iter()
            .map(|(name, value)| Arg::display(name, *value))
            .collect();
        self.catalog
            .text(&self.tag, key, count, &args)
            .unwrap_or_else(|problem| panic!("{problem}"))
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

pub(crate) type FromRequestFn = Arc<dyn Fn(&Parts) -> Option<String> + Send + Sync>;
pub(crate) type ForUserFn =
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
    /// `/assets`, `/vendor`, `/health` and `/__rwfw`, where it runs only for the routes that show
    /// text to the user (the bell, the reactive actions and the storage).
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

/// The app's locales: the catalog, `app.locale` and the resolver, built at the boot. Whether a
/// fallback to `en` fails a test (`i18n.strict`) is in the catalog's policy.
pub(crate) struct I18n {
    pub(crate) catalog: Catalog,
    pub(crate) default: Locale,
    pub(crate) resolver: LocaleResolver,
}

impl I18n {
    pub(crate) fn new(catalog: Catalog, tag: &str, resolver: LocaleResolver) -> Self {
        Self {
            default: Locale::new(tag, catalog.clone()),
            catalog,
            resolver,
        }
    }

    /// The locale for `tag`, canonical, when the catalogs have one for it (or for its language);
    /// `app.locale` otherwise.
    pub(crate) fn locale_for(&self, tag: Option<&str>) -> Locale {
        match tag {
            Some(tag) if self.catalog.has_catalog(tag) => Locale::new(tag, self.catalog.clone()),
            _ => self.default.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::catalog::{Mode, Policy, RawFile, Sources};
    use super::*;

    fn locale(mode: Mode, tag: &str) -> Locale {
        let file = |locale: &str, source: &str| RawFile {
            locale: locale.to_string(),
            name: format!("{locale}.yaml"),
            source: source.to_string(),
        };
        let sources = Sources {
            framework: vec![
                file(
                    "en",
                    "k:\n  hi: \"Hi, {name}\"\n  n:\n    one: \"{count} thing\"\n    other: \"{count} things\"\n",
                ),
                file(
                    "pt-BR",
                    "k:\n  n:\n    one: \"{count} coisa\"\n    other: \"{count} coisas\"\n",
                ),
            ],
            ..Sources::default()
        };
        let catalog = Catalog::load(
            sources,
            Policy {
                mode,
                strict: true,
                default: "en".to_string(),
            },
        )
        .unwrap();
        Locale::new(tag, catalog)
    }

    #[test]
    fn rust_gets_plain_text_with_its_arguments() {
        let en = locale(Mode::Test, "en");
        assert_eq!(en.t_with("k.hi", &[("name", &"<Ana>")]), "Hi, <Ana>");
        assert_eq!(en.t_n("k.n", 1, &[]), "1 thing");
        assert_eq!(en.t_n("k.n", 2, &[]), "2 things");
        assert_eq!(locale(Mode::Test, "pt-BR").t_n("k.n", 0, &[]), "0 coisa");
        assert_eq!(locale(Mode::Test, "pt-BR").t_n("k.n", -2, &[]), "-2 coisas");
    }

    #[test]
    #[should_panic(expected = "in no catalog")]
    fn a_missing_key_panics_in_a_test() {
        locale(Mode::Test, "en").t("k.nope");
    }

    #[test]
    #[should_panic(expected = "`name`")]
    fn a_missing_argument_panics_in_a_test() {
        locale(Mode::Test, "en").t("k.hi");
    }

    #[test]
    #[should_panic(expected = "falls back to en")]
    fn a_fallback_panics_in_a_strict_test() {
        locale(Mode::Test, "pt-BR").t_with("k.hi", &[("name", &"A")]);
    }

    #[test]
    fn dev_and_production_do_not_panic() {
        assert_eq!(locale(Mode::Dev, "en").t("k.nope"), "⟦k.nope⟧");
        assert_eq!(locale(Mode::Prod, "en").t("k.nope"), "k.nope");
        assert_eq!(
            locale(Mode::Prod, "pt-BR").t_with("k.hi", &[("name", &"A")]),
            "Hi, A"
        );
        assert_eq!(Locale::fixed("en").t("k.any"), "k.any");
    }
}
