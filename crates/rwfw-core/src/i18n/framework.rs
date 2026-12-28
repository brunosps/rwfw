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
        "en",
        "en/validation.yaml",
        include_str!("../../locales/en/validation.yaml"),
    ),
    (
        "en",
        "en/errors.yaml",
        include_str!("../../locales/en/errors.yaml"),
    ),
    (
        "en",
        "en/authz.yaml",
        include_str!("../../locales/en/authz.yaml"),
    ),
    (
        "en",
        "en/api_tokens.yaml",
        include_str!("../../locales/en/api_tokens.yaml"),
    ),
    (
        "en",
        "en/storage.yaml",
        include_str!("../../locales/en/storage.yaml"),
    ),
    (
        "en",
        "en/bell.yaml",
        include_str!("../../locales/en/bell.yaml"),
    ),
    (
        "en",
        "en/queues.yaml",
        include_str!("../../locales/en/queues.yaml"),
    ),
    (
        "en",
        "en/upload.yaml",
        include_str!("../../locales/en/upload.yaml"),
    ),
    (
        "en",
        "en/mail.yaml",
        include_str!("../../locales/en/mail.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/i18n.yaml",
        include_str!("../../locales/pt-BR/i18n.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/validation.yaml",
        include_str!("../../locales/pt-BR/validation.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/errors.yaml",
        include_str!("../../locales/pt-BR/errors.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/authz.yaml",
        include_str!("../../locales/pt-BR/authz.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/api_tokens.yaml",
        include_str!("../../locales/pt-BR/api_tokens.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/storage.yaml",
        include_str!("../../locales/pt-BR/storage.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/bell.yaml",
        include_str!("../../locales/pt-BR/bell.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/queues.yaml",
        include_str!("../../locales/pt-BR/queues.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/upload.yaml",
        include_str!("../../locales/pt-BR/upload.yaml"),
    ),
    (
        "pt-BR",
        "pt-BR/mail.yaml",
        include_str!("../../locales/pt-BR/mail.yaml"),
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
                file.name
                    .starts_with(&format!("rwfw:locales/{}/", file.locale)),
                "{}",
                file.name
            );
        }
    }
}
