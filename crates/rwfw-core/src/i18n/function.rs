//! `t()` in the templates: `{{ t("auth.login.title") }}`, `{{ t("app.invites.sent", count=n) }}`.
//!
//! - **The locale** is the first of: the template's `locale` (normalized, and only when some
//!   catalog has it), the request's ([`current`]) and `app.locale`.
//! - **The arguments** are the keywords. `count` chooses the plural form and also fills
//!   `{count}`. An argument that is undefined is as if it were not given; `none` is empty.
//! - **The escape.** In an HTML template the text of the catalog is the author's markup, so it
//!   comes out safe, and only the arguments are escaped (one that is already safe is not
//!   escaped twice). In a `.txt.j2` nothing is.
//! - **A key that is missing** is an `Err` in a test, so the page is a visible 500 and never a
//!   panic inside MiniJinja; in dev and in production, the same as in Rust.

use std::borrow::Cow;
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

use minijinja::value::{Kwargs, Value};
use minijinja::{AutoEscape, Error, ErrorKind, State};

use super::catalog::{Arg, Catalog, Count, Policy, Sources};
use super::{current, framework_files, locale_tag};

/// The catalog the renderer's `t()` reads, set at the boot and read at each call, so the catalog
/// is the one `rwfw dev` reloaded.
pub(crate) type CatalogCell = Arc<RwLock<Option<Catalog>>>;

/// What `t()` reads in a renderer the app did not boot (`ViewRenderer::new`): the framework's
/// own texts, which its components and templates use. The files are compiled in and the boot
/// of every app loads them, so they always parse.
static FRAMEWORK: LazyLock<Catalog> = LazyLock::new(|| {
    let sources = Sources {
        framework: framework_files(),
        ..Sources::default()
    };
    Catalog::load(sources, Policy::default()).unwrap_or_default()
});

/// The locale tag `t()` translates in, for a template's `state`.
fn locale_of(state: &State, catalog: &Catalog) -> String {
    if let Some(value) = state.lookup("locale")
        && let Some(raw) = value.as_str()
        && let Some(tag) = locale_tag(raw)
        && catalog.has_catalog(&tag)
    {
        return tag;
    }
    match current() {
        Some(locale) => locale.tag().to_string(),
        None => catalog.policy().default.clone(),
    }
}

/// An argument of a call, with its text already made.
struct Given {
    name: String,
    text: String,
    safe: bool,
}

pub(crate) fn t_function(
    cell: CatalogCell,
) -> impl Fn(&State, String, Kwargs) -> Result<Value, Error> + Send + Sync + 'static {
    move |state: &State, key: String, kwargs: Kwargs| {
        let catalog = cell
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| FRAMEWORK.clone());
        let tag = locale_of(state, &catalog);
        let escape = matches!(state.auto_escape(), AutoEscape::Html);

        let mut count = Count::None;
        let mut given = Vec::new();
        for name in kwargs.args() {
            let value: Value = kwargs.peek(name)?;
            if name == "count" {
                count = match value.as_i64() {
                    Some(n) if !value.is_undefined() => Count::Int(n),
                    _ => Count::Bad,
                };
            }
            if value.is_undefined() {
                continue;
            }
            let text = if value.is_none() {
                String::new()
            } else {
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string)
            };
            given.push(Given {
                name: name.to_string(),
                text,
                safe: value.is_safe(),
            });
        }
        let args: Vec<Arg<'_>> = given
            .iter()
            .map(|arg| Arg {
                name: &arg.name,
                text: Cow::Borrowed(&arg.text),
                safe: arg.safe,
            })
            .collect();

        let found = catalog.lookup(&tag, &key, count, &args, escape);
        match catalog.react(&tag, &key, found) {
            Ok(text) if escape => Ok(Value::from_safe_string(text)),
            Ok(text) => Ok(Value::from(text)),
            Err(problem) => Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("t(\"{key}\"): {problem}"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::catalog::{Mode, Policy, RawFile, Sources};
    use super::*;
    use minijinja::{Environment, context};

    const EN: &str = "k:\n  hello: \"Hello, {name}!\"\n  dont: \"Don't <b>panic</b>\"\n  items:\n    one: \"{count} item\"\n    other: \"{count} items\"\n  only_en: \"Only English\"\n";
    const PT: &str = "k:\n  hello: \"Olá, {name}!\"\n  dont: \"Não <b>entre em pânico</b>\"\n  items:\n    one: \"{count} item\"\n    other: \"{count} itens\"\n";

    fn catalog(mode: Mode, default: &str) -> Catalog {
        let file = |locale: &str, source: &str| RawFile {
            locale: locale.to_string(),
            name: format!("{locale}.yaml"),
            source: source.to_string(),
        };
        let sources = Sources {
            framework: vec![file("en", EN), file("pt-BR", PT)],
            ..Sources::default()
        };
        Catalog::load(
            sources,
            Policy {
                mode,
                strict: true,
                default: default.to_string(),
            },
        )
        .unwrap()
    }

    fn render(catalog: Catalog, name: &str, source: &str, ctx: Value) -> Result<String, Error> {
        let mut env = Environment::new();
        env.set_undefined_behavior(minijinja::UndefinedBehavior::Chainable);
        let cell: CatalogCell = Arc::new(RwLock::new(Some(catalog)));
        env.add_function("t", t_function(cell));
        env.render_named_str(name, source, ctx)
    }

    fn html(source: &str, ctx: Value) -> Result<String, Error> {
        render(catalog(Mode::Test, "en"), "page.html.j2", source, ctx)
    }

    #[test]
    fn only_the_arguments_are_escaped_in_html() {
        let page = html(
            "{{ t('k.hello', name=who) }} {{ t('k.dont') }}",
            context! { who => "<script>'x'" },
        )
        .unwrap();
        assert_eq!(
            page,
            "Hello, &lt;script&gt;&#x27;x&#x27;! Don't <b>panic</b>"
        );
    }

    #[test]
    fn nothing_is_escaped_in_a_text_template() {
        let text = render(
            catalog(Mode::Test, "en"),
            "page.txt.j2",
            "{{ t('k.hello', name=who) }}",
            context! { who => "<b>&" },
        )
        .unwrap();
        assert_eq!(text, "Hello, <b>&!");
    }

    #[test]
    fn a_safe_argument_is_not_escaped_twice() {
        let page = html(
            "{{ t('k.hello', name=who|safe) }}",
            context! { who => "<i>x</i>" },
        )
        .unwrap();
        assert_eq!(page, "Hello, <i>x</i>!");
    }

    #[test]
    fn the_count_chooses_the_form_and_fills_the_text() {
        let items = |n: i64| html("{{ t('k.items', count=n) }}", context! { n => n }).unwrap();
        assert_eq!(items(1), "1 item");
        assert_eq!(items(0), "0 items");
        assert_eq!(items(1000), "1000 items");
        assert_eq!(items(-1), "-1 item");
        assert!(html("{{ t('k.items') }}", context! {}).is_err());
        assert!(html("{{ t('k.items', count='many') }}", context! {}).is_err());
        assert!(html("{{ t('k.items', count=1.5) }}", context! {}).is_err());
    }

    #[test]
    fn the_locale_of_the_context_comes_first() {
        let page = html(
            "{{ t('k.hello', name='A') }}",
            context! { locale => "pt_br" },
        )
        .unwrap();
        assert_eq!(page, "Olá, A!");
        // A tag that is not one, or has no catalog, falls to the app's.
        for locale in ["fr", "../x", ""] {
            let page = html(
                "{{ t('k.hello', name='A') }}",
                context! { locale => locale },
            )
            .unwrap();
            assert_eq!(page, "Hello, A!", "{locale:?}");
        }
        let default_pt = render(
            catalog(Mode::Test, "pt-BR"),
            "page.html.j2",
            "{{ t('k.hello', name='A') }}",
            context! {},
        )
        .unwrap();
        assert_eq!(default_pt, "Olá, A!");
    }

    #[test]
    fn the_request_locale_stands_in_for_the_context() {
        let catalog = catalog(Mode::Test, "en");
        let locale = super::super::Locale::new("pt-BR", catalog.clone());
        let page = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(super::super::locale::scope(locale, async {
                render(
                    catalog,
                    "page.html.j2",
                    "{{ t('k.hello', name='A') }}",
                    context! {},
                )
            }))
            .unwrap();
        assert_eq!(page, "Olá, A!");
    }

    #[test]
    fn a_missing_key_is_an_error_in_a_test_and_never_a_panic() {
        let error = html("{{ t('k.' ~ 'nope') }}", context! {}).unwrap_err();
        assert!(error.to_string().contains("k.nope"), "{error}");
        // So is an argument the text asks for and the call did not give.
        let error = html("{{ t('k.hello') }}", context! {}).unwrap_err();
        assert!(format!("{error:#}").contains("`name`"), "{error:#}");
        // An undefined argument is not given.
        assert!(html("{{ t('k.hello', name=nobody) }}", context! {}).is_err());
        // `none` is empty.
        assert_eq!(
            html("{{ t('k.hello', name=none) }}", context! {}).unwrap(),
            "Hello, !"
        );
    }

    #[test]
    fn a_fallback_is_an_error_in_a_test_with_strict() {
        let in_pt = |source: &str| {
            render(
                catalog(Mode::Test, "pt-BR"),
                "page.html.j2",
                source,
                context! {},
            )
        };
        assert!(in_pt("{{ t('k.' ~ 'only_en') }}").is_err());
        assert!(in_pt("{{ t('k.dont') }}").is_ok());
    }

    #[test]
    fn in_dev_a_missing_key_is_marked_and_in_production_it_is_the_key() {
        let source = "{{ t('k.' ~ 'a<b') }}";
        let dev = render(
            catalog(Mode::Dev, "en"),
            "page.html.j2",
            source,
            context! {},
        )
        .unwrap();
        assert_eq!(dev, "⟦k.a&lt;b⟧");
        let prod = render(
            catalog(Mode::Prod, "en"),
            "page.html.j2",
            source,
            context! {},
        )
        .unwrap();
        assert_eq!(prod, "k.a&lt;b");
        let text = render(
            catalog(Mode::Prod, "en"),
            "page.txt.j2",
            source,
            context! {},
        )
        .unwrap();
        assert_eq!(text, "k.a<b");
    }
}
