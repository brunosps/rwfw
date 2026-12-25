//! The check at boot: every key the templates and the Rust code use is in the catalogs.
//!
//! - The `t("literal")` of each template that wins (`routes::scan::scan_template(source, "t")`);
//! - the `i18n::key!("literal")` of the binary ([`super::key_uses`]).
//!
//! The key has to be in some catalog of the chain of `app.locale` (that locale, its language,
//! then `en`), in any layer, so an app that writes only `pt-BR` boots. A `t()` call also gives
//! the arguments the text asks for: every `{name}`, and `count` for a plural.
//!
//! Like the route check, it refuses the boot and lists every problem. A key built at run time
//! (`t("auth.duration." ~ unit)`) is left to the render.

use super::KeyUse;
use super::catalog::Catalog;
use crate::routes::{TemplateSource, scan_template};

/// One call that names a key the catalogs do not have, or arguments the text does not get.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct KeyProblem {
    /// `file:line`.
    pub location: String,
    pub call: String,
    pub problem: String,
}

/// The check failed: the list of every call to fix.
#[derive(Debug)]
pub struct KeyCheckError {
    pub problems: Vec<KeyProblem>,
}

impl std::fmt::Display for KeyCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.problems.len();
        let calls = if count == 1 { "call" } else { "calls" };
        write!(f, "message catalog check failed: {count} {calls} to fix")?;
        for problem in &self.problems {
            write!(
                f,
                "\n  {}  {}\n      {}",
                problem.location, problem.call, problem.problem
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for KeyCheckError {}

/// Check the `t("…")` calls of `templates` and the `key!` of `uses` against the catalogs of
/// `locale`, the app's.
pub(crate) fn check<'a>(
    catalog: &Catalog,
    locale: &str,
    templates: &[TemplateSource],
    uses: impl IntoIterator<Item = &'a KeyUse>,
) -> Result<(), KeyCheckError> {
    let mut problems = Vec::new();
    let known = |key: &str| catalog.describe(locale, key);
    let missing = |key: &str| {
        format!(
            "no catalog has this key for {locale}{}",
            if locale == "en" {
                ""
            } else {
                ", its language or en"
            }
        ) + &suggestion(catalog, locale, key)
    };

    for template in templates {
        for call in scan_template(&template.source, "t") {
            let location = format!("{}:{}", template.location, call.line);
            let text = format!("t(\"{}\")", call.pattern);
            let Some(info) = known(&call.pattern) else {
                problems.push(KeyProblem {
                    location,
                    call: text,
                    problem: missing(&call.pattern),
                });
                continue;
            };
            let Some(given) = call.kwargs else {
                continue;
            };
            let lacking: Vec<String> = info
                .required()
                .into_iter()
                .filter(|name| !given.iter().any(|kwarg| kwarg == name))
                .map(|name| format!("`{name}`"))
                .collect();
            if !lacking.is_empty() {
                let noun = if lacking.len() == 1 {
                    "argument"
                } else {
                    "arguments"
                };
                problems.push(KeyProblem {
                    location,
                    call: text,
                    problem: format!(
                        "missing {noun} {} (the text is at {})",
                        lacking.join(", "),
                        info.origin
                    ),
                });
            }
        }
    }
    for used in uses {
        if known(used.key).is_none() {
            problems.push(KeyProblem {
                location: format!("{}:{}", used.file, used.line),
                call: format!("i18n::key!(\"{}\")", used.key),
                problem: missing(used.key),
            });
        }
    }
    problems.sort();
    problems.dedup();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(KeyCheckError { problems })
    }
}

/// `; did you mean "x"?` when a key of the locale differs from `key` by one edit.
fn suggestion(catalog: &Catalog, locale: &str, key: &str) -> String {
    let mut best: Option<(usize, String)> = None;
    for candidate in catalog
        .keys_of(locale)
        .into_keys()
        .chain(catalog.keys_of("en").into_keys())
    {
        let distance = edit_distance(key, &candidate);
        if distance <= 2 && best.as_ref().is_none_or(|(d, _)| distance < *d) {
            best = Some((distance, candidate));
        }
    }
    best.map_or_else(String::new, |(_, key)| format!("; did you mean \"{key}\"?"))
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > 2 {
        return usize::MAX;
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut row = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            row.push(
                (previous[j] + cost)
                    .min(previous[j + 1] + 1)
                    .min(row[j] + 1),
            );
        }
        previous = row;
    }
    previous[b.len()]
}

#[cfg(test)]
mod tests {
    use super::super::catalog::{Policy, RawFile, Sources};
    use super::*;

    fn catalog(locale: &str, source: &str) -> Catalog {
        let sources = Sources {
            framework: vec![RawFile {
                locale: locale.to_string(),
                name: "framework.yaml".to_string(),
                source: source.to_string(),
            }],
            ..Sources::default()
        };
        Catalog::load(sources, Policy::default()).unwrap()
    }

    fn template(source: &str) -> TemplateSource {
        TemplateSource {
            location: "page.html.j2".to_string(),
            source: source.to_string(),
        }
    }

    fn run(catalog: &Catalog, locale: &str, source: &str, uses: &[KeyUse]) -> String {
        match check(catalog, locale, &[template(source)], uses) {
            Ok(()) => String::new(),
            Err(error) => error.to_string(),
        }
    }

    const PT: &str = "app:\n  hello: \"Olá, {name}\"\n  items:\n    one: \"{count} item\"\n    other: \"{count} itens\"\n";

    #[test]
    fn a_key_in_the_catalog_with_its_arguments_passes() {
        let catalog = catalog("pt-BR", PT);
        let source = "{{ t('app.hello', name=user.name) }} {{ t(\"app.items\", count=n) }}";
        assert_eq!(run(&catalog, "pt-BR", source, &[]), "");
    }

    #[test]
    fn an_app_only_in_pt_br_boots() {
        // No `en` anywhere: the key is in the chain of `pt-BR`.
        let catalog = catalog("pt-BR", PT);
        assert_eq!(
            run(&catalog, "pt-BR", "{{ t('app.hello', name=x) }}", &[]),
            ""
        );
        // The language's own catalog counts for `pt-BR` too.
        let pt = self::catalog("pt", PT);
        assert_eq!(run(&pt, "pt-BR", "{{ t('app.hello', name=x) }}", &[]), "");
    }

    #[test]
    fn a_key_that_is_nowhere_stops_the_boot_with_its_line() {
        let catalog = catalog("pt-BR", PT);
        let text = run(
            &catalog,
            "pt-BR",
            "<p>a</p>\n{{ t('app.helo', name=x) }}",
            &[],
        );
        assert!(text.contains("page.html.j2:2"), "{text}");
        assert!(text.contains("t(\"app.helo\")"), "{text}");
        assert!(text.contains("did you mean \"app.hello\""), "{text}");
    }

    #[test]
    fn a_missing_argument_is_listed() {
        let catalog = catalog("pt-BR", PT);
        let text = run(&catalog, "pt-BR", "{{ t('app.hello') }}", &[]);
        assert!(text.contains("missing argument `name`"), "{text}");
        let plural = run(&catalog, "pt-BR", "{{ t('app.items') }}", &[]);
        assert!(plural.contains("missing argument `count`"), "{plural}");
    }

    #[test]
    fn a_call_the_scan_cannot_read_is_checked_for_its_key_only() {
        let catalog = catalog("pt-BR", PT);
        assert_eq!(
            run(&catalog, "pt-BR", "{{ t('app.hello', name) }}", &[]),
            ""
        );
        assert!(run(&catalog, "pt-BR", "{{ t('nope', name) }}", &[]).contains("nope"));
    }

    #[test]
    fn a_key_built_at_run_time_is_left_to_the_render() {
        let catalog = catalog("pt-BR", PT);
        assert_eq!(run(&catalog, "pt-BR", "{{ t('app.' ~ unit) }}", &[]), "");
    }

    #[test]
    fn a_key_of_the_rust_code_is_checked() {
        let catalog = catalog("pt-BR", PT);
        let good = KeyUse {
            key: "app.hello",
            file: "src/a.rs",
            line: 3,
        };
        let bad = KeyUse {
            key: "app.nope",
            file: "src/b.rs",
            line: 9,
        };
        assert_eq!(run(&catalog, "pt-BR", "", &[good]), "");
        let text = run(&catalog, "pt-BR", "", &[bad]);
        assert!(
            text.contains("src/b.rs:9") && text.contains("i18n::key!(\"app.nope\")"),
            "{text}"
        );
    }
}
