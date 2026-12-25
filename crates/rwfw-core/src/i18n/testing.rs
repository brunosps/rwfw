//! What a test of the app checks in its catalogs.

use std::collections::BTreeMap;

use super::catalog::KeyInfo;
use super::{Catalog, locale_tag, plural};

/// Every key of each locale in `locales` is in the others, with the same `{names}` and the
/// plural forms its language needs; panics with the list of what differs.
///
/// The catalogs of exactly each locale are compared, over every layer (the framework's, the
/// modules' and the app's): `pt` does not stand for `pt-BR` here.
///
/// ```ignore
/// rwfw_core::i18n::testing::assert_catalog_complete(app.state().catalog(), &["en", "pt-BR"]);
/// ```
#[track_caller]
pub fn assert_catalog_complete(catalog: &Catalog, locales: &[&str]) {
    let problems = incomplete(catalog, locales);
    assert!(
        problems.is_empty(),
        "the catalogs are not complete:\n  - {}",
        problems.join("\n  - ")
    );
}

/// What [`assert_catalog_complete`] finds, one line each.
fn incomplete(catalog: &Catalog, locales: &[&str]) -> Vec<String> {
    let tags: Vec<String> = locales
        .iter()
        .map(|locale| {
            locale_tag(locale).unwrap_or_else(|| panic!("{locale:?} is not a locale tag"))
        })
        .collect();
    let keys: Vec<BTreeMap<String, KeyInfo>> =
        tags.iter().map(|tag| catalog.keys_of(tag)).collect();
    let all: std::collections::BTreeSet<&String> = keys.iter().flat_map(BTreeMap::keys).collect();

    let mut problems = Vec::new();
    for key in all {
        let mut reference: Option<(&str, &KeyInfo)> = None;
        for (tag, found) in tags.iter().zip(&keys) {
            let Some(info) = found.get(key) else {
                problems.push(format!("{tag} does not have `{key}`"));
                continue;
            };
            if let Some(forms) = &info.forms {
                for needed in plural::required(tag) {
                    if !forms.contains(needed) {
                        problems.push(format!(
                            "{tag}: `{key}` ({}) lacks the plural form `{}`",
                            info.origin,
                            needed.name()
                        ));
                    }
                }
            }
            match reference {
                None => reference = Some((tag.as_str(), info)),
                Some((other_tag, other)) => {
                    // `count` is always given to a plural, whether or not a form writes it.
                    let names = |info: &KeyInfo| {
                        let mut names = info.names.clone();
                        names.remove("count");
                        names
                    };
                    if names(info) != names(other) {
                        problems.push(format!(
                            "`{key}` has {:?} in {tag} ({}) and {:?} in {other_tag} ({})",
                            names(info),
                            info.origin,
                            names(other),
                            other.origin
                        ));
                    }
                    if info.forms.is_some() != other.forms.is_some() {
                        problems.push(format!(
                            "`{key}` is a plural text in one of {tag} ({}) and {other_tag} ({}), and a plain text in the other",
                            info.origin, other.origin
                        ));
                    }
                }
            }
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::super::catalog::{Policy, RawFile, Sources};
    use super::*;

    fn catalog(files: &[(&str, &str)]) -> Catalog {
        let sources = Sources {
            framework: files
                .iter()
                .enumerate()
                .map(|(at, (locale, source))| RawFile {
                    locale: (*locale).to_string(),
                    name: format!("file{at}.yaml"),
                    source: (*source).to_string(),
                })
                .collect(),
            ..Sources::default()
        };
        Catalog::load(sources, Policy::default()).unwrap()
    }

    const EN: &str = "rwfw:\n  hello: \"Hello {name}\"\n  n:\n    one: \"{count} item\"\n    other: \"{count} items\"\n";
    const PT: &str = "rwfw:\n  hello: \"Olá, {name}\"\n  n:\n    one: \"um item\"\n    other: \"{count} itens\"\n";

    #[test]
    fn complete_catalogs_pass() {
        let catalog = catalog(&[("en", EN), ("pt-BR", PT)]);
        assert_catalog_complete(&catalog, &["en", "pt-BR"]);
    }

    #[test]
    fn a_key_one_locale_lacks_is_listed() {
        let catalog = catalog(&[("en", EN), ("pt-BR", "rwfw:\n  hello: \"Olá, {name}\"\n")]);
        let problems = incomplete(&catalog, &["en", "pt-BR"]);
        assert_eq!(problems, ["pt-BR does not have `rwfw.n`"]);
    }

    #[test]
    fn different_names_are_listed() {
        let renamed = PT.replace("{name}", "{nome}");
        let catalog = catalog(&[("en", EN), ("pt-BR", renamed.as_str())]);
        let problems = incomplete(&catalog, &["en", "pt-BR"]);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("`rwfw.hello`"), "{problems:?}");
    }

    #[test]
    fn a_plural_form_the_language_needs_is_listed() {
        let only_other = "rwfw:\n  hello: \"Olá, {name}\"\n  n:\n    other: \"{count} itens\"\n";
        let catalog = catalog(&[("en", EN), ("pt-BR", only_other)]);
        let problems = incomplete(&catalog, &["en", "pt-BR"]);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("lacks the plural form `one`")),
            "{problems:?}"
        );
    }

    #[test]
    fn a_plural_in_one_and_a_text_in_the_other_is_listed() {
        let plain = "rwfw:\n  hello: \"Olá, {name}\"\n  n: \"itens\"\n";
        let catalog = catalog(&[("en", EN), ("pt-BR", plain)]);
        let problems = incomplete(&catalog, &["en", "pt-BR"]);
        assert!(
            problems.iter().any(|p| p.contains("plural text in one")),
            "{problems:?}"
        );
    }

    #[test]
    #[should_panic(expected = "the catalogs are not complete")]
    fn the_assert_panics_with_the_list() {
        let catalog = catalog(&[("en", EN), ("pt-BR", "x: y\n")]);
        assert_catalog_complete(&catalog, &["en", "pt-BR"]);
    }
}
