//! The catalogs: loaded from the YAML of each layer, looked up language by language.
//!
//! - **The layers**, from the one that wins: the app's (the overlay next to the executable, then
//!   `web/locales` on disk, then the embed), the modules' and the framework's.
//! - **The lookup** of `key` in `pt-BR` goes language by language and, inside a language, layer
//!   by layer: `pt-BR`, then `pt`, then `en`. A text found only in `en` for another language is
//!   a *fallback*; a key found nowhere is *missing*.
//! - **The text** has `{name}`, filled from the arguments, and `{{` for a literal brace. A
//!   plural text has one text for each CLDR category and chooses by `count`.
//!
//! What a missing key or a fallback does depends on the environment ([`Policy`]): see
//! [`Catalog::react`].

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use super::plural::{self, Category};
use super::yaml::{self, Raw, RawValue};
use crate::view::TemplateEmbed;

// -- The text ------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Literal(String),
    Arg(String),
}

/// A text of the catalog, with its `{name}`s found once, when the file loads.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Template {
    parts: Vec<Part>,
}

fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Template {
    /// `{name}` is a placeholder, `{{` writes a `{` and `}}` a `}`. A lone `}` is itself.
    fn parse(text: &str) -> Result<Template, String> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut chars = text.char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            if c != '{' {
                if c == '}' && chars.peek().map(|(_, next)| *next) == Some('}') {
                    chars.next();
                }
                literal.push(c);
                continue;
            }
            if chars.peek().map(|(_, next)| *next) == Some('{') {
                chars.next();
                literal.push('{');
                continue;
            }
            let rest = &text[at + 1..];
            let Some(end) = rest.find('}') else {
                return Err(
                    "a `{` without its `}`; write `{{` for a brace that is not a placeholder"
                        .to_string(),
                );
            };
            let name = &rest[..end];
            if !is_name(name) {
                return Err(format!(
                    "`{{{name}}}` is not a placeholder: a name has letters, digits and `_`; \
                     write `{{{{` for a brace that is not one"
                ));
            }
            if !literal.is_empty() {
                parts.push(Part::Literal(std::mem::take(&mut literal)));
            }
            parts.push(Part::Arg(name.to_string()));
            for _ in 0..name.chars().count() + 1 {
                chars.next();
            }
        }
        if !literal.is_empty() {
            parts.push(Part::Literal(literal));
        }
        Ok(Template { parts })
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            Part::Arg(name) => Some(name.as_str()),
            Part::Literal(_) => None,
        })
    }

    /// The text, or the name of the first argument that was not given. Only the arguments are
    /// escaped, never the text of the catalog.
    fn render(
        &self,
        args: &[Arg<'_>],
        count: Option<&Arg<'_>>,
        escape: bool,
    ) -> Result<String, String> {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                Part::Literal(text) => out.push_str(text),
                Part::Arg(name) => {
                    let arg = args
                        .iter()
                        .find(|arg| arg.name == name)
                        .or(count.filter(|arg| arg.name == name))
                        .ok_or_else(|| name.clone())?;
                    if escape && !arg.safe {
                        escape_html_into(&arg.text, &mut out);
                    } else {
                        out.push_str(&arg.text);
                    }
                }
            }
        }
        Ok(out)
    }
}

/// An argument of a text: the value as it prints, and whether it is already safe HTML.
#[derive(Debug, Clone)]
pub(crate) struct Arg<'a> {
    pub(crate) name: &'a str,
    pub(crate) text: Cow<'a, str>,
    pub(crate) safe: bool,
}

impl<'a> Arg<'a> {
    pub(crate) fn display(name: &'a str, value: &dyn std::fmt::Display) -> Self {
        Arg {
            name,
            text: Cow::Owned(value.to_string()),
            safe: false,
        }
    }
}

/// The `count` of a plural text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Count {
    /// None was given.
    None,
    Int(i64),
    /// Something that is not an integer.
    Bad,
}

/// `<`, `>`, `&`, `"`, `'` and `/`, as MiniJinja writes them, so an argument looks the same
/// whether the template or Rust escaped it.
pub(crate) fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape_html_into(text, &mut out);
    out
}

fn escape_html_into(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            '/' => out.push_str("&#x2f;"),
            c => out.push(c),
        }
    }
}

// -- The messages --------------------------------------------------------------------------

#[derive(Debug)]
enum Body {
    Text(Template),
    Plural(BTreeMap<Category, Template>),
}

#[derive(Debug)]
struct Message {
    body: Body,
    file: Arc<str>,
    line: usize,
}

impl Message {
    fn origin(&self) -> String {
        format!("{}:{}", self.file, self.line)
    }

    fn templates(&self) -> Vec<&Template> {
        match &self.body {
            Body::Text(template) => vec![template],
            Body::Plural(forms) => forms.values().collect(),
        }
    }

    fn info(&self) -> KeyInfo {
        KeyInfo {
            names: self
                .templates()
                .into_iter()
                .flat_map(Template::names)
                .map(str::to_string)
                .collect(),
            forms: match &self.body {
                Body::Text(_) => None,
                Body::Plural(forms) => Some(forms.keys().copied().collect()),
            },
            origin: self.origin(),
        }
    }
}

/// What a catalog says about a key: for the boot's check and `assert_catalog_complete`.
#[derive(Debug, Clone)]
pub(crate) struct KeyInfo {
    /// The `{names}` of the text, of every form.
    pub(crate) names: BTreeSet<String>,
    /// The forms, when the text is plural.
    pub(crate) forms: Option<BTreeSet<Category>>,
    /// `file:line`.
    pub(crate) origin: String,
}

impl KeyInfo {
    /// The arguments a call has to give: the `{names}`, and `count` for a plural.
    pub(crate) fn required(&self) -> BTreeSet<String> {
        let mut names = self.names.clone();
        if self.forms.is_some() {
            names.insert("count".to_string());
        }
        names
    }
}

type Messages = HashMap<String, Message>;

/// The layers, from the one that wins.
const OVERLAY: usize = 0;
const DISK: usize = 1;
const EMBED: usize = 2;
const MODULE: usize = 3;
const FRAMEWORK: usize = 4;
const TIERS: usize = 5;

#[derive(Debug, Default)]
struct Data {
    /// By layer, then by locale.
    tiers: [HashMap<String, Messages>; TIERS],
}

/// `pt-BR`, `pt`, then `en` unless it is already there.
fn chain(tag: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut current = tag;
    loop {
        out.push(current);
        match current.rfind('-') {
            Some(at) => current = &current[..at],
            None => break,
        }
    }
    if !out.contains(&"en") {
        out.push("en");
    }
    out
}

impl Data {
    fn find<'a>(&'a self, tag: &'a str, key: &str) -> Option<(&'a Message, &'a str)> {
        for candidate in chain(tag) {
            for tier in &self.tiers {
                if let Some(message) = tier.get(candidate).and_then(|messages| messages.get(key)) {
                    return Some((message, candidate));
                }
            }
        }
        None
    }

    /// Whether the tag or one of its parents has a catalog.
    fn has_catalog(&self, tag: &str) -> bool {
        let mut current = tag;
        loop {
            if self.tiers.iter().any(|tier| tier.contains_key(current)) {
                return true;
            }
            match current.rfind('-') {
                Some(at) => current = &current[..at],
                None => return false,
            }
        }
    }

    fn locales(&self) -> BTreeSet<&str> {
        self.tiers
            .iter()
            .flat_map(|tier| tier.keys().map(String::as_str))
            .collect()
    }
}

// -- Where the files come from -------------------------------------------------------------

/// A YAML file, read.
#[derive(Debug, Clone)]
pub(crate) struct RawFile {
    pub(crate) locale: String,
    /// For the messages: the path, or `embedded:<name>`.
    pub(crate) name: String,
    pub(crate) source: String,
}

/// The catalogs of a module: its `web/locales` on disk and what it compiles in.
#[derive(Clone)]
pub(crate) struct ModuleSource {
    pub(crate) name: String,
    pub(crate) disk: Option<PathBuf>,
    pub(crate) embedded: &'static [(&'static str, &'static str)],
}

/// Everything a catalog is built from, kept to build it again when a file changes.
#[derive(Clone, Default)]
pub(crate) struct Sources {
    /// `<exe>/web/locales`.
    pub(crate) overlay: Option<PathBuf>,
    /// The app's `web/locales`.
    pub(crate) app: Option<PathBuf>,
    pub(crate) app_embed: Option<TemplateEmbed>,
    pub(crate) modules: Vec<ModuleSource>,
    pub(crate) framework: Vec<RawFile>,
}

fn is_yaml(name: &str) -> bool {
    name.ends_with(".yaml") || name.ends_with(".yml")
}

/// The locale a file name stands for: `pt-BR.yaml` is `pt-BR`.
fn locale_of_file(name: &str) -> Result<String, String> {
    let file = name.rsplit('/').next().unwrap_or(name);
    let stem = file
        .strip_suffix(".yaml")
        .or_else(|| file.strip_suffix(".yml"))
        .unwrap_or(file);
    super::locale_tag(stem).ok_or_else(|| {
        format!(
            "{name}: the file is named after its locale, such as pt-BR.yaml; `{stem}` is not a tag"
        )
    })
}

/// Every YAML file under `dir`, with its name relative to it.
fn disk_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if let Ok(relative) = path.strip_prefix(dir)
                && let Some(relative) = relative.to_str()
            {
                let relative = relative.replace('\\', "/");
                if is_yaml(&relative) && !relative.split('/').any(|part| part.starts_with('.')) {
                    found.push((relative, path));
                }
            }
        }
    }
    found.sort();
    found
}

fn read_dir_files(dir: &Path, problems: &mut Vec<String>) -> Vec<RawFile> {
    let mut files = Vec::new();
    for (relative, path) in disk_files(dir) {
        let name = crate::view::display_path(&path);
        match (std::fs::read_to_string(&path), locale_of_file(&relative)) {
            (Ok(source), Ok(locale)) => files.push(RawFile {
                locale,
                name,
                source,
            }),
            (Err(error), _) => problems.push(format!("{name}: {error}")),
            (_, Err(problem)) => problems.push(problem),
        }
    }
    files
}

impl Sources {
    /// The folders `rwfw dev` watches.
    pub(crate) fn watch_dirs(&self) -> Vec<PathBuf> {
        self.overlay
            .iter()
            .chain(self.app.iter())
            .chain(
                self.modules
                    .iter()
                    .filter_map(|module| module.disk.as_ref()),
            )
            .filter(|dir| dir.is_dir())
            .cloned()
            .collect()
    }

    fn read(&self) -> Result<Data, CatalogError> {
        let mut problems = Vec::new();
        let mut builder = Builder::default();

        if let Some(dir) = &self.overlay {
            for file in read_dir_files(dir, &mut problems) {
                builder.add(OVERLAY, None, file, &mut problems);
            }
        }
        if let Some(dir) = &self.app {
            for file in read_dir_files(dir, &mut problems) {
                builder.add(DISK, None, file, &mut problems);
            }
        }
        if let Some(embed) = &self.app_embed {
            let mut names: Vec<_> = embed
                .iter()
                .into_iter()
                .filter(|name| is_yaml(name))
                .collect();
            names.sort();
            for name in names {
                let Some(bytes) = embed.get(&name) else {
                    continue;
                };
                let label = format!("embedded:{name}");
                let source = match std::str::from_utf8(&bytes) {
                    Ok(source) => source.to_string(),
                    Err(_) => {
                        problems.push(format!("{label}: not UTF-8"));
                        continue;
                    }
                };
                match locale_of_file(&name) {
                    Ok(locale) => builder.add(
                        EMBED,
                        None,
                        RawFile {
                            locale,
                            name: label,
                            source,
                        },
                        &mut problems,
                    ),
                    Err(problem) => problems.push(problem),
                }
            }
        }
        for module in &self.modules {
            // On disk the module's own files replace the ones it compiled in, by name.
            let mut files: BTreeMap<String, RawFile> = BTreeMap::new();
            for (name, source) in module.embedded {
                match locale_of_file(name) {
                    Ok(locale) => {
                        files.insert(
                            (*name).to_string(),
                            RawFile {
                                locale,
                                name: format!("module:{}/locales/{name}", module.name),
                                source: (*source).to_string(),
                            },
                        );
                    }
                    Err(problem) => problems.push(problem),
                }
            }
            if let Some(dir) = &module.disk {
                for (relative, path) in disk_files(dir) {
                    let name = crate::view::display_path(&path);
                    match (std::fs::read_to_string(&path), locale_of_file(&relative)) {
                        (Ok(source), Ok(locale)) => {
                            files.insert(
                                relative,
                                RawFile {
                                    locale,
                                    name,
                                    source,
                                },
                            );
                        }
                        (Err(error), _) => problems.push(format!("{name}: {error}")),
                        (_, Err(problem)) => problems.push(problem),
                    }
                }
            }
            for file in files.into_values() {
                builder.add(MODULE, Some(&module.name), file, &mut problems);
            }
        }
        for file in &self.framework {
            builder.add(FRAMEWORK, None, file.clone(), &mut problems);
        }

        if problems.is_empty() {
            Ok(builder.finish())
        } else {
            Err(CatalogError { problems })
        }
    }
}

/// The catalogs were refused: each problem is `file:line: what`.
#[derive(Debug)]
pub struct CatalogError {
    pub problems: Vec<String>,
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.problems.len();
        let problems = if count == 1 { "problem" } else { "problems" };
        write!(f, "the message catalogs have {count} {problems} to fix")?;
        for problem in &self.problems {
            write!(f, "\n  {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for CatalogError {}

/// The messages of one layer and locale while its files are added, with the groups they open.
#[derive(Default)]
struct Building {
    messages: Messages,
    /// Every proper prefix of a key, and where it was first used as one.
    groups: HashMap<String, (Arc<str>, usize)>,
}

#[derive(Default)]
struct Builder {
    layers: BTreeMap<(usize, String), Building>,
}

impl Builder {
    fn add(
        &mut self,
        tier: usize,
        module: Option<&str>,
        file: RawFile,
        problems: &mut Vec<String>,
    ) {
        let raws = match yaml::parse(&file.name, &file.source) {
            Ok(raws) => raws,
            Err(found) => {
                problems.extend(found);
                return;
            }
        };
        let name: Arc<str> = Arc::from(file.name.as_str());
        let building = self.layers.entry((tier, file.locale.clone())).or_default();
        for raw in raws {
            if let Some(module) = module
                && !raw.path.starts_with(&format!("{module}."))
            {
                problems.push(format!(
                    "{}:{}: the module `{module}` has the key `{}`, outside its own `{module}.*`",
                    name, raw.line, raw.path
                ));
                continue;
            }
            match message_of(&raw, &name) {
                Ok(message) => building.insert(raw.path, message, problems),
                Err(problem) => problems.push(format!("{}:{}: {problem}", name, raw.line)),
            }
        }
    }

    fn finish(self) -> Data {
        let mut data = Data::default();
        for ((tier, locale), building) in self.layers {
            data.tiers[tier].insert(locale, building.messages);
        }
        data
    }
}

fn message_of(raw: &Raw, file: &Arc<str>) -> Result<Message, String> {
    let body = match &raw.value {
        RawValue::Text(text) => {
            Body::Text(Template::parse(text).map_err(|e| format!("`{}`: {e}", raw.path))?)
        }
        RawValue::Plural(forms) => {
            let mut parsed = BTreeMap::new();
            for (category, text, line) in forms {
                let template = Template::parse(text).map_err(|e| {
                    format!("`{}` ({}), line {line}: {e}", raw.path, category.name())
                })?;
                parsed.insert(*category, template);
            }
            Body::Plural(parsed)
        }
    };
    Ok(Message {
        body,
        file: file.clone(),
        line: raw.line,
    })
}

impl Building {
    /// The same key twice, or a key that is text in one place and a group in another, is a
    /// problem: the two forms of one key (`a.b` and `a: {b: ..}`) end up here.
    fn insert(&mut self, path: String, message: Message, problems: &mut Vec<String>) {
        let here = message.origin();
        if let Some(old) = self.messages.get(&path) {
            problems.push(format!(
                "{here}: the key `{path}` is already defined at {}",
                old.origin()
            ));
            return;
        }
        let mut at = 0;
        while let Some(dot) = path[at..].find('.') {
            let prefix = &path[..at + dot];
            if let Some(text) = self.messages.get(prefix) {
                problems.push(format!(
                    "{here}: the key `{path}` is under `{prefix}`, which is a text at {}",
                    text.origin()
                ));
                return;
            }
            at += dot + 1;
        }
        if let Some((file, line)) = self.groups.get(&path) {
            problems.push(format!(
                "{here}: the key `{path}` is a text, and a group of keys at {file}:{line}"
            ));
            return;
        }
        let mut at = 0;
        while let Some(dot) = path[at..].find('.') {
            self.groups
                .entry(path[..at + dot].to_string())
                .or_insert((message.file.clone(), message.line));
            at += dot + 1;
        }
        self.messages.insert(path, message);
    }
}

// -- The catalog ---------------------------------------------------------------------------

/// What happens to a key that is missing or falls back, by environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// The test harness: an error.
    Test,
    /// `rwfw dev`: `⟦key⟧` or the English text, and a `warn!`.
    Dev,
    /// Production: the key and an `error!`, or the English text and a `warn!`.
    Prod,
}

/// How a catalog reacts, and the locale it falls back to.
#[derive(Debug, Clone)]
pub(crate) struct Policy {
    pub(crate) mode: Mode,
    /// `i18n.strict`: in a test, a fallback to `en` fails as a missing key does.
    pub(crate) strict: bool,
    /// `app.locale`.
    pub(crate) default: String,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            mode: Mode::Prod,
            strict: true,
            default: "en".to_string(),
        }
    }
}

/// What is wrong with a text, when something is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Issue {
    /// Only in `en`, for a locale that has catalogs of its own.
    Fallback,
    /// In no catalog.
    Missing,
    /// The text has `{name}` and the call did not give it.
    Argument(String),
    /// A plural text without an integer `count`.
    Count,
}

/// The text of a key, and what is wrong with it.
#[derive(Debug, Clone)]
pub(crate) struct Lookup {
    /// The text; the key itself (escaped, when asked) when there is none.
    pub(crate) text: String,
    pub(crate) issue: Option<Issue>,
}

/// Every message of the app, by layer and locale. Cheap to clone; in `rwfw dev` it reloads with
/// the templates, and every clone sees the new catalog.
#[derive(Clone)]
pub struct Catalog {
    shared: Arc<Shared>,
}

struct Shared {
    data: RwLock<Arc<Data>>,
    sources: Option<Sources>,
    policy: Policy,
    /// What was already logged: (key, locale, what).
    logged: Mutex<HashSet<(String, String, &'static str)>>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self::with(Data::default(), None, Policy::default())
    }
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("locales", &self.locales())
            .finish_non_exhaustive()
    }
}

impl Catalog {
    fn with(data: Data, sources: Option<Sources>, policy: Policy) -> Self {
        Catalog {
            shared: Arc::new(Shared {
                data: RwLock::new(Arc::new(data)),
                sources,
                policy,
                logged: Mutex::default(),
            }),
        }
    }

    /// A catalog without messages: every key is missing.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Read every layer. The problems of all the files come back together.
    pub(crate) fn load(sources: Sources, policy: Policy) -> Result<Self, CatalogError> {
        let data = sources.read()?;
        let catalog = Self::with(data, Some(sources), policy);
        catalog.warn_about_plural_rules();
        Ok(catalog)
    }

    pub(crate) fn policy(&self) -> &Policy {
        &self.shared.policy
    }

    fn data(&self) -> Arc<Data> {
        self.shared
            .data
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Read the files again, for every clone of this catalog. A refused file keeps the catalog
    /// of before and logs why.
    pub(crate) fn reload(&self) {
        let Some(sources) = &self.shared.sources else {
            return;
        };
        match sources.read() {
            Ok(data) => {
                *self
                    .shared
                    .data
                    .write()
                    .unwrap_or_else(PoisonError::into_inner) = Arc::new(data);
            }
            Err(error) => {
                tracing::error!(target: "rwfw::i18n", "{error}\nkeeping the catalogs of before");
            }
        }
    }

    /// The folders of the layers that live on disk, for `rwfw dev` to watch.
    pub(crate) fn watch_dirs(&self) -> Vec<PathBuf> {
        self.shared
            .sources
            .as_ref()
            .map(Sources::watch_dirs)
            .unwrap_or_default()
    }

    fn warn_about_plural_rules(&self) {
        let data = self.data();
        let mut unknown = BTreeSet::new();
        for tier in &data.tiers {
            for (locale, messages) in tier {
                if !plural::is_known(locale)
                    && messages
                        .values()
                        .any(|message| matches!(message.body, Body::Plural(_)))
                {
                    unknown.insert(locale.clone());
                }
            }
        }
        for locale in unknown {
            tracing::warn!(
                target: "rwfw::i18n",
                locale,
                "no plural rule is written for this language: `one` is for 1 and `other` for the rest"
            );
        }
    }

    /// Whether some layer has `key` in some locale.
    pub fn contains(&self, key: &str) -> bool {
        self.data()
            .tiers
            .iter()
            .flat_map(|tier| tier.values())
            .any(|messages| messages.contains_key(key))
    }

    /// The locales some layer has a catalog for, sorted.
    pub fn locales(&self) -> Vec<String> {
        self.data()
            .locales()
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// Whether `tag`, or its language, has a catalog in some layer.
    pub(crate) fn has_catalog(&self, tag: &str) -> bool {
        self.data().has_catalog(tag)
    }

    /// What the catalogs say about `key` for `tag`, looking in the same order as a lookup.
    pub(crate) fn describe(&self, tag: &str, key: &str) -> Option<KeyInfo> {
        self.data()
            .find(tag, key)
            .map(|(message, _)| message.info())
    }

    /// Every key of the catalogs of exactly `tag`, the layer that wins for each.
    pub(crate) fn keys_of(&self, tag: &str) -> BTreeMap<String, KeyInfo> {
        let data = self.data();
        let mut keys = BTreeMap::new();
        for tier in &data.tiers {
            if let Some(messages) = tier.get(tag) {
                for (key, message) in messages {
                    keys.entry(key.clone()).or_insert_with(|| message.info());
                }
            }
        }
        keys
    }

    /// The text of `key` in `locale`, with `count` choosing the plural form and `args` filling
    /// `{name}`; `escape` escapes the arguments for HTML, never the catalog's own text.
    pub(crate) fn lookup(
        &self,
        locale: &str,
        key: &str,
        count: Count,
        args: &[Arg<'_>],
        escape: bool,
    ) -> Lookup {
        let data = self.data();
        let without = |issue: Issue| Lookup {
            text: if escape {
                escape_html(key)
            } else {
                key.to_string()
            },
            issue: Some(issue),
        };
        let Some((message, found_in)) = data.find(locale, key) else {
            return without(Issue::Missing);
        };
        let template = match &message.body {
            Body::Text(template) => template,
            Body::Plural(forms) => {
                let Count::Int(n) = count else {
                    return without(Issue::Count);
                };
                let category = plural::category(found_in, n.unsigned_abs());
                match forms.get(&category).or_else(|| forms.get(&Category::Other)) {
                    Some(template) => template,
                    None => return without(Issue::Missing),
                }
            }
        };
        let count_arg = match count {
            Count::Int(n) if !args.iter().any(|arg| arg.name == "count") => Some(Arg {
                name: "count",
                text: Cow::Owned(n.to_string()),
                safe: true,
            }),
            _ => None,
        };
        let text = match template.render(args, count_arg.as_ref(), escape) {
            Ok(text) => text,
            Err(name) => return without(Issue::Argument(name)),
        };
        // The English text of a locale that has catalogs of its own is a fallback; one that has
        // none is `app.locale`, and takes the English the framework brings.
        let asked = plural::language(locale);
        let fell_back =
            plural::language(found_in) == "en" && asked != "en" && data.has_catalog(locale);
        Lookup {
            text,
            issue: fell_back.then_some(Issue::Fallback),
        }
    }

    /// The reaction to what [`lookup`](Self::lookup) found:
    ///
    /// | | Missing (and a bad argument or count) | Fallback |
    /// |---|---|---|
    /// | Test | `Err` | `Err` with `i18n.strict`, else the English and a `warn!` |
    /// | Dev | `⟦key⟧` and a `warn!` | the English and a `warn!` |
    /// | Prod | the key and an `error!` | the English and a `warn!` |
    ///
    /// The log is written once for each key and locale.
    pub(crate) fn react(&self, locale: &str, key: &str, found: Lookup) -> Result<String, String> {
        let Some(issue) = found.issue else {
            return Ok(found.text);
        };
        let policy = self.policy();
        let (what, kind) = match &issue {
            Issue::Missing => (format!("the key `{key}` is in no catalog"), "missing"),
            Issue::Fallback => (
                format!("the key `{key}` has no text in {locale}, and falls back to en"),
                "fallback",
            ),
            Issue::Argument(name) => (
                format!("the text of `{key}` needs the argument `{name}`, which was not given"),
                "argument",
            ),
            Issue::Count => (
                format!("`{key}` is a plural text, and needs an integer `count`"),
                "count",
            ),
        };
        if issue == Issue::Fallback {
            if policy.mode == Mode::Test && policy.strict {
                return Err(format!("{what} (`i18n.strict` is on)"));
            }
            if self.first_time(key, locale, kind) {
                tracing::warn!(target: "rwfw::i18n", key, locale, "{what}");
            }
            return Ok(found.text);
        }
        match policy.mode {
            Mode::Test => Err(format!("{what} (locale {locale})")),
            Mode::Dev => {
                if self.first_time(key, locale, kind) {
                    tracing::warn!(target: "rwfw::i18n", key, locale, "{what}");
                }
                Ok(format!("⟦{}⟧", found.text))
            }
            Mode::Prod => {
                if self.first_time(key, locale, kind) {
                    tracing::error!(target: "rwfw::i18n", key, locale, "{what}");
                }
                Ok(found.text)
            }
        }
    }

    fn first_time(&self, key: &str, locale: &str, kind: &'static str) -> bool {
        self.shared
            .logged
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((key.to_string(), locale.to_string(), kind))
    }

    /// [`lookup`](Self::lookup) and [`react`](Self::react) for Rust code, which writes plain text.
    pub(crate) fn text(
        &self,
        locale: &str,
        key: &str,
        count: Count,
        args: &[Arg<'_>],
    ) -> Result<String, String> {
        let found = self.lookup(locale, key, count, args, false);
        self.react(locale, key, found)
    }

    /// The text of `key` in `locale` for a test: the catalog's own, no reaction.
    #[cfg(test)]
    pub(crate) fn raw(&self, locale: &str, key: &str, count: Count, args: &[Arg<'_>]) -> Lookup {
        self.lookup(locale, key, count, args, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalog from `(layer, locale, source)`, where the layer is `app`, `module:<name>` or
    /// `framework`.
    fn catalog_with(files: &[(&str, &str, &str)], mode: Mode) -> Result<Catalog, CatalogError> {
        catalog_for(files, mode, "en", true)
    }

    fn catalog_for(
        files: &[(&str, &str, &str)],
        mode: Mode,
        default: &str,
        strict: bool,
    ) -> Result<Catalog, CatalogError> {
        let mut sources = Sources::default();
        let mut app: Vec<(String, String)> = Vec::new();
        let mut modules: BTreeMap<String, Vec<(&'static str, &'static str)>> = BTreeMap::new();
        for (layer, locale, source) in files {
            let source: &'static str = Box::leak(source.to_string().into_boxed_str());
            if *layer == "app" {
                app.push((format!("{locale}.yaml"), source.to_string()));
            } else if let Some(name) = layer.strip_prefix("module:") {
                let file: &'static str = Box::leak(format!("{locale}.yaml").into_boxed_str());
                modules
                    .entry(name.to_string())
                    .or_default()
                    .push((file, source));
            } else {
                sources.framework.push(RawFile {
                    locale: (*locale).to_string(),
                    name: format!("framework/{locale}.yaml"),
                    source: source.to_string(),
                });
            }
        }
        if !app.is_empty() {
            let app = Arc::new(app);
            let (for_get, for_iter) = (app.clone(), app);
            sources.app_embed = Some(TemplateEmbed::new(
                move |name| {
                    for_get
                        .iter()
                        .find(|(file, _)| file == name)
                        .map(|(_, source)| Cow::Owned(source.clone().into_bytes()))
                },
                move || {
                    for_iter
                        .iter()
                        .map(|(file, _)| Cow::Owned(file.clone()))
                        .collect()
                },
            ));
        }
        for (name, files) in modules {
            let embedded: &'static [(&'static str, &'static str)] =
                Box::leak(files.into_boxed_slice());
            sources.modules.push(ModuleSource {
                name,
                disk: None,
                embedded,
            });
        }
        Catalog::load(
            sources,
            Policy {
                mode,
                strict,
                default: default.to_string(),
            },
        )
    }

    fn text(catalog: &Catalog, locale: &str, key: &str) -> String {
        catalog.raw(locale, key, Count::None, &[]).text
    }

    fn arg<'a>(name: &'a str, value: &'a str) -> Arg<'a> {
        Arg {
            name,
            text: Cow::Borrowed(value),
            safe: false,
        }
    }

    fn problems(files: &[(&str, &str, &str)]) -> String {
        catalog_with(files, Mode::Test)
            .unwrap_err()
            .problems
            .join("\n")
    }

    // The search.

    #[test]
    fn the_search_goes_language_by_language_then_layer_by_layer() {
        let catalog = catalog_with(
            &[
                ("app", "pt-BR", "k:\n  a: app pt-BR\n"),
                ("module:mod", "pt-BR", "mod:\n  x: module pt-BR\n"),
                ("framework", "pt-BR", "rwfw:\n  x: framework pt-BR\n"),
                ("framework", "pt", "rwfw:\n  y: framework pt\n"),
                ("app", "en", "k:\n  a: app en\n  b: app en b\n"),
                ("module:mod", "en", "mod:\n  x: module en\n"),
                (
                    "framework",
                    "en",
                    "rwfw:\n  x: framework en\n  y: framework en y\n  z: framework en z\n",
                ),
            ],
            Mode::Test,
        )
        .unwrap();
        assert_eq!(text(&catalog, "pt-BR", "k.a"), "app pt-BR");
        assert_eq!(text(&catalog, "pt-BR", "mod.x"), "module pt-BR");
        assert_eq!(text(&catalog, "pt-BR", "rwfw.x"), "framework pt-BR");
        // `pt` comes before the app's `en`.
        assert_eq!(text(&catalog, "pt-BR", "rwfw.y"), "framework pt");
        // Only `en` has these two: a fallback.
        let b = catalog.raw("pt-BR", "k.b", Count::None, &[]);
        assert_eq!(
            (b.text.as_str(), b.issue),
            ("app en b", Some(Issue::Fallback))
        );
        assert_eq!(text(&catalog, "pt-BR", "rwfw.z"), "framework en z");
        // In `en` the app wins.
        assert_eq!(text(&catalog, "en", "k.a"), "app en");
    }

    #[test]
    fn the_apps_en_does_not_win_over_the_frameworks_pt_br() {
        let catalog = catalog_with(
            &[
                ("app", "en", "rwfw:\n  hello: Hello from the app\n"),
                ("framework", "pt-BR", "rwfw:\n  hello: Olá do framework\n"),
                ("framework", "en", "rwfw:\n  hello: Hello\n"),
            ],
            Mode::Test,
        )
        .unwrap();
        assert_eq!(text(&catalog, "pt-BR", "rwfw.hello"), "Olá do framework");
        assert_eq!(text(&catalog, "en", "rwfw.hello"), "Hello from the app");
    }

    #[test]
    fn the_nested_and_the_dotted_forms_are_the_same_key() {
        let catalog = catalog_with(
            &[
                ("app", "en", "a:\n  b:\n    c: nested\n"),
                ("framework", "pt-BR", "rwfw.d.e: dotted\n"),
            ],
            Mode::Test,
        )
        .unwrap();
        assert_eq!(text(&catalog, "en", "a.b.c"), "nested");
        assert_eq!(text(&catalog, "pt-BR", "rwfw.d.e"), "dotted");
        assert!(catalog.contains("a.b.c") && !catalog.contains("a.b"));
        assert_eq!(catalog.locales(), ["en", "pt-BR"]);
    }

    #[test]
    fn a_key_in_no_catalog_is_missing_and_is_its_own_text() {
        let catalog = catalog_with(&[("app", "en", "a: b\n")], Mode::Test).unwrap();
        let found = catalog.raw("en", "no.such", Count::None, &[]);
        assert_eq!(found.text, "no.such");
        assert_eq!(found.issue, Some(Issue::Missing));
    }

    #[test]
    fn a_locale_without_any_catalog_takes_the_english_without_a_fallback() {
        let catalog = catalog_with(
            &[
                ("framework", "en", "rwfw:\n  hi: Hi\n"),
                ("app", "pt-BR", "x: y\n"),
            ],
            Mode::Test,
        )
        .unwrap();
        let found = catalog.raw("fr", "rwfw.hi", Count::None, &[]);
        assert_eq!((found.text.as_str(), found.issue), ("Hi", None));
        assert!(
            !catalog.has_catalog("fr")
                && catalog.has_catalog("pt-BR")
                && catalog.has_catalog("en-GB")
        );
        // The base language: `pt` has none, `pt-BR` does, so asking for `pt` is not covered, and
        // an app in `pt` without a catalog takes the English as one in `fr` does.
        assert!(!catalog.has_catalog("pt"));
        for tag in ["pt", "pt-PT"] {
            let found = catalog.raw(tag, "rwfw.hi", Count::None, &[]);
            assert_eq!((found.text.as_str(), found.issue), ("Hi", None), "{tag}");
        }
    }

    // The refusals.

    #[test]
    fn two_forms_of_one_key_collide() {
        let text = problems(&[("app", "en", "a.b: x\na:\n  b: y\n")]);
        assert!(text.contains("already defined"), "{text}");
        assert!(text.contains("embedded:en.yaml:3"), "{text}");
    }

    #[test]
    fn a_text_and_a_group_of_the_same_name_collide() {
        let text = problems(&[("app", "en", "a.b: x\na.b.c: y\n")]);
        assert!(text.contains("is under `a.b`"), "{text}");
        let reverse = problems(&[("app", "en", "a.b.c: y\na.b: x\n")]);
        assert!(reverse.contains("a text, and a group"), "{reverse}");
        let nested = problems(&[("app", "en", "a:\n  b: x\n  b.c: y\n")]);
        assert!(nested.contains("under `a.b`"), "{nested}");
    }

    #[test]
    fn a_key_repeated_between_two_files_of_a_layer_is_refused() {
        let text = problems(&[
            ("framework", "en", "rwfw:\n  a: one\n"),
            ("framework", "en", "rwfw:\n  a: two\n"),
        ]);
        assert!(text.contains("already defined"), "{text}");
    }

    #[test]
    fn a_module_may_only_define_its_own_keys() {
        let text = problems(&[("module:blog", "en", "blog:\n  ok: x\nauth:\n  login: y\n")]);
        assert!(text.contains("outside its own `blog.*`"), "{text}");
        assert!(text.contains("`auth.login`"), "{text}");
        assert!(catalog_with(&[("module:blog", "en", "blog:\n  ok: x\n")], Mode::Test).is_ok());
        // The app may override anything.
        assert!(
            catalog_with(
                &[("app", "en", "blog:\n  ok: x\nauth:\n  login: y\n")],
                Mode::Test
            )
            .is_ok()
        );
    }

    #[test]
    fn a_file_named_after_no_locale_is_refused() {
        let mut sources = Sources::default();
        sources.app_embed = Some(TemplateEmbed::new(
            |_| Some(Cow::Borrowed(b"a: b\n".as_slice())),
            || vec![Cow::Borrowed("português!.yaml")],
        ));
        let error = Catalog::load(sources, Policy::default()).unwrap_err();
        assert!(
            error.to_string().contains("named after its locale"),
            "{error}"
        );
    }

    #[test]
    fn a_text_with_a_bad_placeholder_is_refused() {
        let text = problems(&[("app", "en", "a: \"Hello {name\"\nb: \"{ x }\"\n")]);
        assert!(
            text.contains("embedded:en.yaml:1") && text.contains("embedded:en.yaml:2"),
            "{text}"
        );
    }

    #[test]
    fn every_problem_of_every_file_comes_together() {
        let text = problems(&[("app", "en", "a: 1\n"), ("framework", "pt-BR", "b: ~\n")]);
        assert_eq!(text.lines().count(), 2, "{text}");
    }

    // The text.

    #[test]
    fn an_argument_fills_its_placeholder_and_an_extra_one_is_ignored() {
        let catalog = catalog_with(
            &[("app", "en", "hi: \"Hello {name}, welcome to {place}\"\n")],
            Mode::Test,
        )
        .unwrap();
        let args = [arg("name", "Ana"), arg("place", "Rio"), arg("extra", "x")];
        let found = catalog.raw("en", "hi", Count::None, &args);
        assert_eq!(found.text, "Hello Ana, welcome to Rio");
        assert_eq!(found.issue, None);
    }

    #[test]
    fn a_missing_argument_is_an_issue_and_the_text_is_the_key() {
        let catalog = catalog_with(&[("app", "en", "hi: \"Hello {name}\"\n")], Mode::Test).unwrap();
        let found = catalog.raw("en", "hi", Count::None, &[]);
        assert_eq!(found.issue, Some(Issue::Argument("name".to_string())));
        assert_eq!(found.text, "hi");
    }

    #[test]
    fn a_double_brace_writes_a_brace() {
        let catalog = catalog_with(
            &[(
                "app",
                "en",
                "a: \"{{name}} and {x}\"\nb: \"1 } 2\"\nc: \"{{{x}}}\"\n",
            )],
            Mode::Test,
        )
        .unwrap();
        let found = catalog.raw("en", "a", Count::None, &[arg("x", "X")]);
        assert_eq!(found.text, "{name} and X");
        assert_eq!(text(&catalog, "en", "b"), "1 } 2");
        let around = catalog.raw("en", "c", Count::None, &[arg("x", "X")]);
        assert_eq!(around.text, "{X}");
    }

    #[test]
    fn only_the_arguments_are_escaped_never_the_text() {
        let catalog = catalog_with(
            &[("app", "en", "a: \"Don't <b>{who}</b> & co\"\n")],
            Mode::Test,
        )
        .unwrap();
        let args = [arg("who", "<script>alert('x')</script>")];
        let escaped = catalog.lookup("en", "a", Count::None, &args, true);
        assert_eq!(
            escaped.text,
            "Don't <b>&lt;script&gt;alert(&#x27;x&#x27;)&lt;&#x2f;script&gt;</b> & co"
        );
        let plain = catalog.lookup("en", "a", Count::None, &args, false);
        assert_eq!(plain.text, "Don't <b><script>alert('x')</script></b> & co");
        // An argument that is already safe is not escaped twice.
        let safe = [Arg {
            name: "who",
            text: Cow::Borrowed("<i>x</i>"),
            safe: true,
        }];
        assert_eq!(
            catalog.lookup("en", "a", Count::None, &safe, true).text,
            "Don't <b><i>x</i></b> & co"
        );
    }

    // The plural.

    const INVITES_EN: &str = "n:\n  one: \"{count} invite\"\n  other: \"{count} invites\"\n";
    const INVITES_PT: &str = "n:\n  one: \"{count} convite\"\n  other: \"{count} convites\"\n";

    fn counted(catalog: &Catalog, locale: &str, count: i64) -> String {
        catalog.raw(locale, "n", Count::Int(count), &[]).text
    }

    #[test]
    fn english_plural_forms() {
        let catalog = catalog_with(&[("app", "en", INVITES_EN)], Mode::Test).unwrap();
        assert_eq!(counted(&catalog, "en", 0), "0 invites");
        assert_eq!(counted(&catalog, "en", 1), "1 invite");
        assert_eq!(counted(&catalog, "en", 2), "2 invites");
        assert_eq!(counted(&catalog, "en", 1000), "1000 invites");
        assert_eq!(counted(&catalog, "en", -1), "-1 invite");
        assert_eq!(counted(&catalog, "en", -3), "-3 invites");
    }

    #[test]
    fn portuguese_plural_forms_have_one_for_zero_and_one() {
        let catalog = catalog_with(&[("app", "pt-BR", INVITES_PT)], Mode::Test).unwrap();
        assert_eq!(counted(&catalog, "pt-BR", 0), "0 convite");
        assert_eq!(counted(&catalog, "pt-BR", 1), "1 convite");
        assert_eq!(counted(&catalog, "pt-BR", 2), "2 convites");
        assert_eq!(counted(&catalog, "pt-BR", 1000), "1000 convites");
        assert_eq!(counted(&catalog, "pt-BR", -1), "-1 convite");
    }

    #[test]
    fn the_plural_of_a_fallback_follows_the_language_it_was_found_in() {
        let catalog = catalog_with(
            &[("app", "en", INVITES_EN), ("framework", "pt-BR", "x: y\n")],
            Mode::Test,
        )
        .unwrap();
        let found = catalog.raw("pt-BR", "n", Count::Int(0), &[]);
        assert_eq!(found.text, "0 invites");
        assert_eq!(found.issue, Some(Issue::Fallback));
    }

    #[test]
    fn a_plural_without_a_count_is_an_issue() {
        let catalog = catalog_with(&[("app", "en", INVITES_EN)], Mode::Test).unwrap();
        assert_eq!(
            catalog.raw("en", "n", Count::None, &[]).issue,
            Some(Issue::Count)
        );
        assert_eq!(
            catalog.raw("en", "n", Count::Bad, &[]).issue,
            Some(Issue::Count)
        );
    }

    #[test]
    fn a_count_fills_a_text_that_is_not_plural_too() {
        let catalog =
            catalog_with(&[("app", "en", "left: \"{count} left\"\n")], Mode::Test).unwrap();
        assert_eq!(catalog.raw("en", "left", Count::Int(3), &[]).text, "3 left");
    }

    #[test]
    fn a_form_a_language_does_not_have_falls_to_other() {
        let catalog = catalog_with(
            &[("app", "es", "n:\n  one: uno\n  other: otros\n")],
            Mode::Test,
        )
        .unwrap();
        assert_eq!(
            catalog.raw("es", "n", Count::Int(1_000_000), &[]).text,
            "otros"
        );
    }

    #[test]
    fn a_map_without_other_is_a_group_not_a_plural() {
        let catalog =
            catalog_with(&[("app", "en", "n:\n  one: uno\n  two: dos\n")], Mode::Test).unwrap();
        assert!(!catalog.contains("n"));
        assert_eq!(text(&catalog, "en", "n.one"), "uno");
        assert_eq!(
            catalog.raw("en", "n", Count::Int(1), &[]).issue,
            Some(Issue::Missing)
        );
    }

    // The reaction.

    fn fallback_catalog(mode: Mode, strict: bool) -> Catalog {
        catalog_for(
            &[
                ("app", "pt-BR", "a: Sim\n"),
                ("framework", "en", "a: Yes\nonly_en: Only\n"),
            ],
            mode,
            "pt-BR",
            strict,
        )
        .unwrap()
    }

    fn react(catalog: &Catalog, locale: &str, key: &str) -> Result<String, String> {
        catalog.text(locale, key, Count::None, &[])
    }

    #[test]
    fn in_a_test_a_missing_key_and_a_fallback_are_errors() {
        let catalog = fallback_catalog(Mode::Test, true);
        assert_eq!(react(&catalog, "pt-BR", "a").unwrap(), "Sim");
        assert!(
            react(&catalog, "pt-BR", "no.such")
                .unwrap_err()
                .contains("no catalog")
        );
        assert!(
            react(&catalog, "pt-BR", "only_en")
                .unwrap_err()
                .contains("falls back to en")
        );
    }

    #[test]
    fn in_a_test_without_strict_a_fallback_gives_the_english() {
        let catalog = fallback_catalog(Mode::Test, false);
        assert_eq!(react(&catalog, "pt-BR", "only_en").unwrap(), "Only");
        assert!(react(&catalog, "pt-BR", "no.such").is_err());
    }

    #[test]
    fn in_dev_a_missing_key_is_marked_and_a_fallback_is_the_english() {
        let catalog = fallback_catalog(Mode::Dev, true);
        assert_eq!(react(&catalog, "pt-BR", "no.such").unwrap(), "⟦no.such⟧");
        assert_eq!(react(&catalog, "pt-BR", "only_en").unwrap(), "Only");
    }

    #[test]
    fn in_production_a_missing_key_is_the_key_and_a_fallback_is_the_english() {
        let catalog = fallback_catalog(Mode::Prod, true);
        assert_eq!(react(&catalog, "pt-BR", "no.such").unwrap(), "no.such");
        assert_eq!(react(&catalog, "pt-BR", "only_en").unwrap(), "Only");
    }

    #[test]
    fn with_en_as_the_locale_there_is_no_fallback() {
        let catalog =
            catalog_for(&[("framework", "en", "a: Yes\n")], Mode::Test, "en", true).unwrap();
        assert_eq!(react(&catalog, "en", "a").unwrap(), "Yes");
        assert_eq!(react(&catalog, "en-GB", "a").unwrap(), "Yes");
    }

    #[test]
    fn a_bad_argument_or_count_follows_the_missing_key_policy() {
        let files = [
            ("app", "en", "hi: \"Hi {name}\"\n"),
            ("app", "en", INVITES_EN),
        ];
        for (mode, expected) in [
            (Mode::Dev, Some("⟦hi⟧")),
            (Mode::Prod, Some("hi")),
            (Mode::Test, None),
        ] {
            let catalog = catalog_with(&files[..1], mode).unwrap();
            assert_eq!(
                react(&catalog, "en", "hi").ok().as_deref(),
                expected,
                "{mode:?}"
            );
        }
        let plural = catalog_with(&files[1..], Mode::Test).unwrap();
        assert!(
            react(&plural, "en", "n")
                .unwrap_err()
                .contains("integer `count`")
        );
    }

    #[test]
    fn the_log_is_written_once_for_each_key_and_locale() {
        let catalog = fallback_catalog(Mode::Prod, true);
        assert!(catalog.first_time("k", "pt-BR", "missing"));
        assert!(!catalog.first_time("k", "pt-BR", "missing"));
        assert!(catalog.first_time("k", "en", "missing"));
        let clone = catalog.clone();
        assert!(
            !clone.first_time("k", "pt-BR", "missing"),
            "a clone shares the record"
        );
    }

    #[test]
    fn a_reload_reaches_every_clone() {
        let dir = std::env::temp_dir().join(format!("rwfw-i18n-reload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("en.yaml"), "a: one\n").unwrap();
        let sources = Sources {
            app: Some(dir.clone()),
            ..Sources::default()
        };
        let catalog = Catalog::load(sources, Policy::default()).unwrap();
        let clone = catalog.clone();
        assert_eq!(text(&clone, "en", "a"), "one");
        std::fs::write(dir.join("en.yaml"), "a: two\n").unwrap();
        catalog.reload();
        assert_eq!(text(&clone, "en", "a"), "two");
        // A broken file keeps the catalog of before.
        std::fs::write(dir.join("en.yaml"), "a: 12\n").unwrap();
        catalog.reload();
        assert_eq!(text(&clone, "en", "a"), "two");
        assert_eq!(catalog.watch_dirs(), [dir.clone()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_disk_wins_over_the_embed_by_key_inside_the_app() {
        let dir = std::env::temp_dir().join(format!("rwfw-i18n-disk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("en.yaml"), "a: disk\n").unwrap();
        let embedded = TemplateEmbed::new(
            |_| Some(Cow::Borrowed(b"a: embed\nb: embed b\n".as_slice())),
            || vec![Cow::Borrowed("en.yaml")],
        );
        let sources = Sources {
            app: Some(dir.clone()),
            app_embed: Some(embedded),
            ..Sources::default()
        };
        let catalog = Catalog::load(sources, Policy::default()).unwrap();
        assert_eq!(text(&catalog, "en", "a"), "disk");
        assert_eq!(text(&catalog, "en", "b"), "embed b");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
