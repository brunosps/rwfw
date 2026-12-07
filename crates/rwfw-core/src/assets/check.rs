//! The check at boot: every `asset('…')` with a literal path in the templates names a file.

use std::fmt;

use super::AssetStore;
use super::template::path_problem;
use crate::routes::TemplateSource;

/// One `asset('…')` the check at boot found broken.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AssetProblem {
    /// `file:line`.
    pub location: String,
    /// The call as written: `asset("app.cs")`.
    pub call: String,
    pub problem: String,
}

/// The check at boot failed: the list of every broken `asset('…')`.
#[derive(Debug)]
pub struct AssetCheckError {
    pub problems: Vec<AssetProblem>,
}

impl fmt::Display for AssetCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.problems.len();
        let assets = if count == 1 { "asset" } else { "assets" };
        write!(f, "asset check failed: {count} {assets} to fix")?;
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

impl std::error::Error for AssetCheckError {}

/// Why `path` is not found, with the file it probably meant.
pub(super) fn missing(store: &AssetStore, path: &str) -> String {
    match suggest(&store.disk_asset_paths(), path) {
        Some(known) => format!("no such file under web/assets; did you mean \"{known}\"?"),
        None => "no such file under web/assets".to_string(),
    }
}

/// The file a wrong path probably meant: one a few characters away, or else the only one with the
/// same name in another folder.
fn suggest<'a>(known: &'a [String], path: &str) -> Option<&'a str> {
    let close = known
        .iter()
        .map(|file| (crate::routes::distance(file, path), file))
        .min()
        .filter(|(distance, _)| *distance <= 3 && *distance < path.len())
        .map(|(_, file)| file.as_str());
    if close.is_some() {
        return close;
    }
    let name = path.rsplit('/').next()?;
    let mut same_name = known
        .iter()
        .filter(|file| file.rsplit('/').next() == Some(name));
    match (same_name.next(), same_name.next()) {
        (Some(file), None) => Some(file.as_str()),
        _ => None,
    }
}

/// Check the `asset('…')` calls with a literal path in `templates` against `store`.
pub(crate) fn check(
    store: &AssetStore,
    templates: &[TemplateSource],
) -> Result<(), AssetCheckError> {
    let mut problems = Vec::new();
    for template in templates {
        for call in crate::routes::scan_template(&template.source, "asset") {
            let problem = match path_problem(&call.pattern) {
                Some(problem) => problem.to_string(),
                None if store.version(&call.pattern).is_none() => missing(store, &call.pattern),
                None => continue,
            };
            problems.push(AssetProblem {
                location: format!("{}:{}", template.location, call.line),
                call: format!("asset(\"{}\")", call.pattern),
                problem,
            });
        }
    }
    problems.sort();
    problems.dedup();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(AssetCheckError { problems })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{temp_web, write};
    use super::*;

    fn template(location: &str, source: &str) -> TemplateSource {
        TemplateSource {
            location: location.to_string(),
            source: source.to_string(),
        }
    }

    #[test]
    fn it_lists_every_broken_asset_with_a_suggestion() {
        let web = temp_web();
        write(&web, "assets/app.css", "");
        write(&web, "assets/boot.js", "");
        write(&web, "assets/brand/logo.svg", "");
        let store = AssetStore::new(None, Some(web), None);
        let templates = [
            template(
                "layouts/base.html.j2",
                "<link href=\"{{ asset('app.css') }}\">\n\
                 <link href=\"{{ asset('app.cs') }}\">\n\
                 {{ asset(name) }}{# {{ asset('gone.js') }} #}",
            ),
            template(
                "home/index.html.j2",
                "<x-img :src=\"asset('logo.svg')\" />\n{{ asset('/boot.js') }}\n{{ asset('nothing/like/it.woff2') }}",
            ),
        ];
        let error = check(&store, &templates).unwrap_err();
        assert_eq!(
            error.to_string(),
            "asset check failed: 4 assets to fix\n\
             \x20 home/index.html.j2:1  asset(\"logo.svg\")\n\
             \x20     no such file under web/assets; did you mean \"brand/logo.svg\"?\n\
             \x20 home/index.html.j2:2  asset(\"/boot.js\")\n\
             \x20     write the path under web/assets, without the leading /\n\
             \x20 home/index.html.j2:3  asset(\"nothing/like/it.woff2\")\n\
             \x20     no such file under web/assets\n\
             \x20 layouts/base.html.j2:2  asset(\"app.cs\")\n\
             \x20     no such file under web/assets; did you mean \"app.css\"?"
        );
    }

    #[test]
    fn it_passes_when_every_file_is_there() {
        let web = temp_web();
        write(&web, "assets/app.css", "");
        let store = AssetStore::new(None, Some(web), None);
        let templates = [template(
            "layouts/base.html.j2",
            "{{ asset('app.css') }}{{ my_asset('x') }}{{ helpers.asset('y') }}",
        )];
        check(&store, &templates).unwrap();
    }
}
