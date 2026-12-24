//! The framework's own catalogs: `crates/rwfw-core/locales/<locale>/*.yaml`, compiled in. A
//! locale may have several files, which are joined; a key in two of them stops the boot. List a
//! new file here.

use super::catalog::RawFile;

/// `(locale, file under locales/, source)`.
const FILES: &[(&str, &str, &str)] = &[
    (
        "en",
        "en/i18n.yaml",
        include_str!("../../locales/en/i18n.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/i18n.yaml",
        include_str!("../../locales/pt-BR/i18n.yaml"),
    ),
];

pub(crate) fn files() -> Vec<RawFile> {
    FILES
        .iter()
        .map(|(locale, name, source)| RawFile {
            locale: (*locale).to_string(),
            name: format!("rwfw:locales/{name}"),
            source: (*source).to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_are_named_after_their_locale() {
        for file in files() {
            assert!(
                file.name.starts_with(&format!("rwfw:locales/{}/", file.locale)),
                "{}",
                file.name
            );
        }
    }
}
