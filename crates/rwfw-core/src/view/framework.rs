//! The templates rwfw brings, under `rwfw/`, and its components, under `components/`: the last
//! layer, after the app's embed, compiled into the binary. An app replaces one by putting a file
//! with the same name in its own templates. Also the files it serves under `/__rwfw/assets/`.

use std::sync::LazyLock;

/// The templates of the framework, by their name. The components are the one exception to the
/// `rwfw/` prefix: `<x-stream>` is written as any other component.
const TEMPLATES: &[(&str, &str)] = &[
    (
        "components/stream/index.html.j2",
        include_str!("../../templates/components/stream/index.html.j2"),
    ),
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
    (
        "components/bell/index.html.j2",
        include_str!("../../templates/components/bell/index.html.j2"),
    ),
    (
        "components/upload/index.html.j2",
        include_str!("../../templates/components/upload/index.html.j2"),
    ),
    (
        "rwfw/notifications/bell.html.j2",
        include_str!("../../templates/rwfw/notifications/bell.html.j2"),
    ),
    (
        "rwfw/queues/layout.html.j2",
        include_str!("../../templates/rwfw/queues/layout.html.j2"),
    ),
    (
        "rwfw/queues/_style.html.j2",
        include_str!("../../templates/rwfw/queues/_style.html.j2"),
    ),
    (
        "rwfw/queues/index.html.j2",
        include_str!("../../templates/rwfw/queues/index.html.j2"),
    ),
    (
        "rwfw/queues/show.html.j2",
        include_str!("../../templates/rwfw/queues/show.html.j2"),
    ),
    (
        "rwfw/mail/notification.html.j2",
        include_str!("../../templates/rwfw/mail/notification.html.j2"),
    ),
    (
        "rwfw/errors/default.html.j2",
        include_str!("../../templates/rwfw/errors/default.html.j2"),
    ),
    (
        "rwfw/mail/notification.txt.j2",
        include_str!("../../templates/rwfw/mail/notification.txt.j2"),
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

/// A file rwfw serves under `/__rwfw/assets/`: its source, type and version (a hash of it).
pub(crate) struct StaticFile {
    pub(crate) source: &'static str,
    pub(crate) mime: &'static str,
    pub(crate) version: String,
}

/// The files of the framework, by their name.
static FILES: LazyLock<Vec<(&'static str, StaticFile)>> = LazyLock::new(|| {
    [
        (
            "stream.js",
            include_str!("../../static/stream.js"),
            "text/javascript; charset=utf-8",
        ),
        (
            "bell.js",
            include_str!("../../static/bell.js"),
            "text/javascript; charset=utf-8",
        ),
        (
            "upload.js",
            include_str!("../../static/upload.js"),
            "text/javascript; charset=utf-8",
        ),
        (
            "once.js",
            include_str!("../../static/once.js"),
            "text/javascript; charset=utf-8",
        ),
        (
            "bell.css",
            include_str!("../../static/bell.css"),
            "text/css; charset=utf-8",
        ),
    ]
    .into_iter()
    .map(|(name, source, mime)| {
        let version = crate::assets::version_of(source.as_bytes());
        (
            name,
            StaticFile {
                source,
                mime,
                version,
            },
        )
    })
    .collect()
});

/// The framework's file `name`, if there is one.
pub(crate) fn file(name: &str) -> Option<&'static StaticFile> {
    FILES
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, file)| file)
}
