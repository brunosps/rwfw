//! The templates rwfw brings, under `rwfw/`: the last layer, after the app's embed, compiled into
//! the binary. An app replaces one by putting a file with the same name in its own templates.

/// The templates of the framework, by their name.
const TEMPLATES: &[(&str, &str)] = &[
    (
        "rwfw/dev/mail.html.j2",
        include_str!("../../templates/rwfw/dev/mail.html.j2"),
    ),
    (
        "rwfw/mail/layout.html.j2",
        include_str!("../../templates/rwfw/mail/layout.html.j2"),
    ),
    (
        "rwfw/mail/layout.txt.j2",
        include_str!("../../templates/rwfw/mail/layout.txt.j2"),
    ),
];

/// The source of the framework's template `name`.
pub(crate) fn template(name: &str) -> Option<&'static str> {
    TEMPLATES
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, source)| *source)
}

/// The names of the framework's templates.
pub(crate) fn names() -> impl Iterator<Item = &'static str> {
    TEMPLATES.iter().map(|(name, _)| *name)
}
