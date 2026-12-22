//! The channels a page may listen to: each module's `channels.rs`, the patterns, the values of
//! their parameters, and the rule that says who listens.
//!
//! ```ignore
//! use rwfw_core::streams::{Channels, Listen, rules};
//!
//! pub fn declare(c: &mut Channels) {
//!     c.channel("shop.products", rules::anyone);
//!     c.channel("shop.orders.{id}", order_owner);
//! }
//!
//! async fn order_owner(l: Listen) -> Result<bool, AppError> {
//!     let Some(user) = l.user() else { return Ok(false) };
//!     let id: i64 = l.param("id")?;
//!     Ok(OrderRepository::new(l.state().db.clone()).owner_of(id).await? == Some(user.id))
//! }
//! ```

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;

use crate::app::AppState;
use crate::auth::CurrentUser;
use crate::error::AppError;

/// The most bytes of a parameter's value, once encoded.
pub(crate) const MAX_VALUE: usize = 100;
/// The most bytes of a channel's name, as the bus takes it.
pub(crate) const MAX_NAME: usize = 200;

/// A byte a value keeps as it is; any other is written `:XX`.
fn plain(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// A byte of a literal segment: the bus's characters without the dot.
fn literal_byte(byte: u8) -> bool {
    plain(byte) || byte == b':'
}

/// Why a value cannot go in a channel's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueProblem {
    Empty,
    TooLong,
}

impl fmt::Display for ValueProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValueProblem::Empty => f.write_str("is empty"),
            ValueProblem::TooLong => write!(f, "is over {MAX_VALUE} bytes once encoded"),
        }
    }
}

/// A parameter's value as a segment of the name: every byte outside `[A-Za-z0-9_-]` becomes
/// `:XX`, in upper-case hex, so `acme.com.br` is `acme:2Ecom:2Ebr`. Reversible by [`decode`].
pub(crate) fn encode(value: &str) -> Result<String, ValueProblem> {
    if value.is_empty() {
        return Err(ValueProblem::Empty);
    }
    let mut out = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if plain(byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!(":{byte:02X}"));
        }
        if out.len() > MAX_VALUE {
            return Err(ValueProblem::TooLong);
        }
    }
    Ok(out)
}

/// The value an encoded segment holds; `None` when it is not what [`encode`] writes (a byte
/// escaped that did not need it, lower-case hex, a `:` alone, text that is not UTF-8).
pub(crate) fn decode(segment: &str) -> Option<String> {
    if segment.is_empty() || segment.len() > MAX_VALUE {
        return None;
    }
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if plain(byte) {
            out.push(byte);
            at += 1;
        } else if byte == b':' && at + 2 < bytes.len() {
            let hex = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            let value = hex(bytes[at + 1])? * 16 + hex(bytes[at + 2])?;
            if plain(value) {
                return None;
            }
            out.push(value);
            at += 3;
        } else {
            return None;
        }
    }
    String::from_utf8(out).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(String),
    Param(String),
}

/// A channel pattern: segments split by `.`, each a literal or a whole parameter, `{id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChannelPattern {
    text: String,
    segments: Vec<Segment>,
}

impl ChannelPattern {
    /// `shop.orders.{id}`. A literal segment is `[A-Za-z0-9_:-]`; a parameter takes the whole
    /// segment and its name is `[a-z_][a-z0-9_]*`, once.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        Self::parse_as(text, false)
    }

    /// [`parse`](Self::parse), and with `framework` the prefix `rwfw.` is allowed: the core's
    /// own channels, such as the bell's.
    pub(crate) fn parse_as(text: &str, framework: bool) -> Result<Self, String> {
        if text.is_empty() {
            return Err("a pattern is not empty".to_string());
        }
        if text.len() > MAX_NAME {
            return Err(format!("a pattern is at most {MAX_NAME} bytes"));
        }
        let mut segments = Vec::new();
        for part in text.split('.') {
            if part.is_empty() {
                return Err("a pattern has no empty segment".to_string());
            }
            if part.contains(['{', '}']) {
                let name = part
                    .strip_prefix('{')
                    .and_then(|part| part.strip_suffix('}'))
                    .ok_or_else(|| format!("a parameter is a whole segment: {part}"))?;
                let mut chars = name.chars();
                let valid = chars
                    .next()
                    .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
                    && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
                if !valid {
                    return Err(format!(
                        "{part}: a parameter's name is lower-case letters, digits and `_`"
                    ));
                }
                if segments
                    .iter()
                    .any(|segment| matches!(segment, Segment::Param(known) if known == name))
                {
                    return Err(format!("the parameter {{{name}}} appears twice"));
                }
                segments.push(Segment::Param(name.to_string()));
            } else {
                if !part.bytes().all(literal_byte) {
                    return Err(format!(
                        "{part}: a segment is ASCII letters, digits, `_`, `:` and `-`"
                    ));
                }
                segments.push(Segment::Literal(part.to_string()));
            }
        }
        let rwfw = matches!(segments.first(), Some(Segment::Literal(first)) if first == "rwfw");
        if rwfw != framework {
            return Err(if framework {
                "a channel of the framework starts with rwfw.".to_string()
            } else {
                "the prefix rwfw. belongs to the framework".to_string()
            });
        }
        Ok(Self {
            text: text.to_string(),
            segments,
        })
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    /// The parameter names, in order.
    pub(crate) fn params(&self) -> impl Iterator<Item = &str> {
        self.segments.iter().filter_map(|segment| match segment {
            Segment::Param(name) => Some(name.as_str()),
            Segment::Literal(_) => None,
        })
    }

    /// The concrete name for `values`, already encoded. `None` when a parameter has no value.
    pub(crate) fn name(&self, values: &BTreeMap<&str, String>) -> Option<String> {
        let mut parts = Vec::with_capacity(self.segments.len());
        for segment in &self.segments {
            match segment {
                Segment::Literal(text) => parts.push(text.as_str()),
                Segment::Param(name) => parts.push(values.get(name.as_str())?.as_str()),
            }
        }
        Some(parts.join("."))
    }

    /// The decoded values of the parameters when `name` is a name of this pattern.
    pub(crate) fn matches(&self, name: &str) -> Option<BTreeMap<String, String>> {
        let parts: Vec<&str> = name.split('.').collect();
        if parts.len() != self.segments.len() {
            return None;
        }
        let mut values = BTreeMap::new();
        for (segment, part) in self.segments.iter().zip(parts) {
            match segment {
                Segment::Literal(text) if text == part => {}
                Segment::Literal(_) => return None,
                Segment::Param(param) => {
                    values.insert(param.clone(), decode(part)?);
                }
            }
        }
        Some(values)
    }

    /// Whether some name matches both patterns. Conservative: a parameter against a literal
    /// counts, even when no value would encode to that literal.
    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        self.segments.len() == other.segments.len()
            && self
                .segments
                .iter()
                .zip(&other.segments)
                .all(|pair| match pair {
                    (Segment::Literal(a), Segment::Literal(b)) => a == b,
                    _ => true,
                })
    }

    /// The shape with the parameter names erased: `shop.orders.{}`.
    fn shape(&self) -> String {
        self.segments
            .iter()
            .map(|segment| match segment {
                Segment::Literal(text) => text.as_str(),
                Segment::Param(_) => "{}",
            })
            .collect::<Vec<_>>()
            .join(".")
    }
}

/// What a rule's future gives: `Ok(true)` listens, `Ok(false)` refuses, and an `Err` is "not
/// known now" when it is a server error (the database, a deadline), or a refusal when it says
/// the request was wrong (`NotFound`, `Forbidden`, `BadRequest`: a parameter that does not
/// convert).
pub type RuleFuture = Pin<Box<dyn Future<Output = Result<bool, AppError>> + Send>>;

type CustomRule = Arc<dyn Fn(Listen) -> RuleFuture + Send + Sync>;

#[derive(Clone)]
pub(crate) enum RuleKind {
    Anyone,
    Authenticated,
    Can(Arc<str>),
    Nobody,
    Custom(CustomRule),
}

/// Who may listen to a channel: one of [`rules`], or an `async fn(Listen) -> Result<bool,
/// AppError>` of the module.
#[derive(Clone)]
pub struct Rule(pub(crate) RuleKind);

impl fmt::Debug for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            RuleKind::Anyone => f.write_str("anyone"),
            RuleKind::Authenticated => f.write_str("authenticated"),
            RuleKind::Can(permission) => write!(f, "can({permission:?})"),
            RuleKind::Nobody => f.write_str("nobody"),
            RuleKind::Custom(_) => f.write_str("custom"),
        }
    }
}

/// What the stream makes of a rule's answer.
#[derive(Debug)]
pub(crate) enum Verdict {
    Yes,
    No,
    /// The rule could not decide now: the stream keeps what it had and asks again.
    Unknown(AppError),
}

impl Verdict {
    pub(crate) fn of(answer: Result<bool, AppError>) -> Self {
        match answer {
            Ok(true) => Verdict::Yes,
            Ok(false) => Verdict::No,
            Err(
                AppError::NotFound(_)
                | AppError::Unauthorized(_)
                | AppError::Forbidden(_)
                | AppError::BadRequest(_)
                | AppError::Validation(_),
            ) => Verdict::No,
            Err(error) => Verdict::Unknown(error),
        }
    }
}

impl Rule {
    /// Whether the rule is [`rules::nobody`]: no page listens to the channel.
    pub(crate) fn is_nobody(&self) -> bool {
        matches!(self.0, RuleKind::Nobody)
    }

    /// Whether the rule is one of [`rules`], which decide from the user alone.
    pub(crate) fn is_ready_made(&self) -> bool {
        !matches!(self.0, RuleKind::Custom(_))
    }

    /// Run the rule.
    pub(crate) async fn decide(&self, listen: Listen) -> Verdict {
        match &self.0 {
            RuleKind::Anyone => Verdict::Yes,
            RuleKind::Authenticated => Verdict::of(Ok(listen.user().is_some())),
            RuleKind::Can(permission) => Verdict::of(Ok(listen.can(permission))),
            RuleKind::Nobody => Verdict::No,
            RuleKind::Custom(rule) => Verdict::of(rule(listen).await),
        }
    }
}

/// What a module passes as a channel's rule: a [`Rule`] or an `async fn(Listen)`.
pub trait IntoRule {
    fn into_rule(self) -> Rule;
}

impl IntoRule for Rule {
    fn into_rule(self) -> Rule {
        self
    }
}

impl<F, Fut> IntoRule for F
where
    F: Fn(Listen) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<bool, AppError>> + Send + 'static,
{
    fn into_rule(self) -> Rule {
        Rule(RuleKind::Custom(Arc::new(move |listen| {
            Box::pin(self(listen))
        })))
    }
}

/// The ready-made rules. They decide from the user alone, with no query of their own, also
/// when the stream checks again. The module is named like `input::rules`, with other
/// signatures: write `rules::anyone`.
#[allow(non_upper_case_globals)]
pub mod rules {
    use super::{Rule, RuleKind};

    /// Anyone, with or without a session, a pending user included.
    pub const anyone: Rule = Rule(RuleKind::Anyone);

    /// Whoever has an admitted session (not a pending user).
    pub const authenticated: Rule = Rule(RuleKind::Authenticated);

    /// No page: a channel only the app's data streams (`streams::Data`) listen to, declared so
    /// that `channel!` checks who publishes on it.
    pub const nobody: Rule = Rule(RuleKind::Nobody);

    /// Whoever has `permission` (the role `admin` has them all).
    pub fn can(permission: &str) -> Rule {
        Rule(RuleKind::Can(permission.into()))
    }
}

/// What a rule sees: who asks, for which channel, and the app.
#[derive(Clone)]
pub struct Listen {
    inner: Arc<ListenInner>,
}

struct ListenInner {
    user: Option<CurrentUser>,
    signed_in: Option<CurrentUser>,
    channel: String,
    params: BTreeMap<String, String>,
    state: AppState,
}

impl Listen {
    pub(crate) fn new(
        state: AppState,
        signed_in: Option<CurrentUser>,
        user: Option<CurrentUser>,
        channel: String,
        params: BTreeMap<String, String>,
    ) -> Self {
        Self {
            inner: Arc::new(ListenInner {
                user,
                signed_in,
                channel,
                params,
                state,
            }),
        }
    }

    /// The admitted user of the session, loaded now; `None` without a session and for a user
    /// who still has to confirm the email, as everywhere in rwfw.
    pub fn user(&self) -> Option<&CurrentUser> {
        self.inner.user.as_ref()
    }

    /// The user of the session, pending or not, as the extractor `SignedIn` sees it: for the
    /// rule of a channel of the person's own, such as a page that waits for the confirmation.
    pub fn signed_in(&self) -> Option<&CurrentUser> {
        self.inner.signed_in.as_ref()
    }

    /// Whether the admitted user has `permission`.
    pub fn can(&self, permission: &str) -> bool {
        self.user().is_some_and(|user| user.can(permission))
    }

    /// The value of the parameter `name`, decoded and converted. A value that does not convert
    /// is a refusal (`BadRequest`).
    pub fn param<T: FromStr>(&self, name: &str) -> Result<T, AppError> {
        let text = self.inner.params.get(name).ok_or_else(|| {
            AppError::BadRequest(format!(
                "channel `{}` has no parameter `{name}`",
                self.inner.channel
            ))
        })?;
        text.parse().map_err(|_| {
            AppError::BadRequest(format!(
                "channel `{}`: parameter `{name}` does not convert",
                self.inner.channel
            ))
        })
    }

    /// The concrete name: `shop.orders.42`.
    pub fn channel(&self) -> &str {
        &self.inner.channel
    }

    pub fn state(&self) -> &AppState {
        &self.inner.state
    }
}

/// The declarations of the modules and of the app: `channels.rs` fills it.
pub struct Channels {
    pub(crate) entries: Vec<Declared>,
    /// The module declaring now, for the messages.
    pub(crate) module: String,
}

pub(crate) struct Declared {
    pub(crate) pattern: String,
    pub(crate) module: String,
    pub(crate) rule: Rule,
    /// A channel of the core: the only ones that may start with `rwfw.`.
    pub(crate) framework: bool,
}

impl Channels {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
            module: "app".to_string(),
        }
    }

    /// Declare the pattern `shop.orders.{id}`, which pages may listen to when `rule` says so.
    pub fn channel(&mut self, pattern: &str, rule: impl IntoRule) -> &mut Self {
        self.entries.push(Declared {
            pattern: pattern.to_string(),
            module: self.module.clone(),
            rule: rule.into_rule(),
            framework: false,
        });
        self
    }

    /// A channel of the core, with the prefix `rwfw.`.
    pub(crate) fn framework_channel(&mut self, pattern: &str, rule: impl IntoRule) {
        self.entries.push(Declared {
            pattern: pattern.to_string(),
            module: "rwfw".to_string(),
            rule: rule.into_rule(),
            framework: true,
        });
    }
}

/// One declared channel.
pub(crate) struct Entry {
    pub(crate) pattern: ChannelPattern,
    pub(crate) module: String,
    pub(crate) rule: Rule,
}

/// The channels of the app, checked: no two patterns match the same name.
#[derive(Default)]
pub(crate) struct ChannelTable {
    entries: Vec<Entry>,
}

impl ChannelTable {
    /// Check every declaration and give every problem in one message.
    pub(crate) fn build(channels: Channels) -> anyhow::Result<Self> {
        let mut problems = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        for declared in channels.entries {
            let module = &declared.module;
            let pattern = match ChannelPattern::parse_as(&declared.pattern, declared.framework) {
                Ok(pattern) => pattern,
                Err(problem) => {
                    problems.push(format!(
                        "module `{module}`: channel pattern \"{}\": {problem}",
                        declared.pattern
                    ));
                    continue;
                }
            };
            if let Some(known) = entries
                .iter()
                .find(|entry| entry.pattern.overlaps(&pattern))
            {
                if known.pattern.as_str() == pattern.as_str() {
                    problems.push(format!(
                        "channel pattern \"{}\" is declared twice (module `{}` and module \
                         `{module}`)",
                        pattern.as_str(),
                        known.module
                    ));
                } else {
                    problems.push(format!(
                        "channel patterns \"{}\" (module `{}`) and \"{}\" (module `{module}`) \
                         match the same names",
                        known.pattern.as_str(),
                        known.module,
                        pattern.as_str()
                    ));
                }
                continue;
            }
            entries.push(Entry {
                pattern,
                module: declared.module,
                rule: declared.rule,
            });
        }
        if !problems.is_empty() {
            anyhow::bail!("{}", problems.join("\n"));
        }
        Ok(Self { entries })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether some page may listen: a channel whose rule is not `nobody`.
    pub(crate) fn has_listenable(&self) -> bool {
        self.entries.iter().any(|entry| !entry.rule.is_nobody())
    }

    /// The modules that declare a channel some page may listen to.
    pub(crate) fn listenable_modules(&self) -> Vec<&str> {
        let mut modules: Vec<&str> = self
            .entries
            .iter()
            .filter(|entry| !entry.rule.is_nobody())
            .map(|entry| entry.module.as_str())
            .collect();
        modules.dedup();
        modules
    }

    /// The declaration of `pattern`, as written.
    pub(crate) fn get(&self, pattern: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.pattern.as_str() == pattern)
    }

    /// The declaration a concrete name falls under, with the decoded values.
    pub(crate) fn find(&self, name: &str) -> Option<(&Entry, BTreeMap<String, String>)> {
        self.entries
            .iter()
            .find_map(|entry| entry.pattern.matches(name).map(|values| (entry, values)))
    }

    /// A declared pattern close to `pattern`: the same shape, or a few edits away.
    pub(crate) fn suggest(&self, pattern: &str) -> Option<&str> {
        if let Ok(parsed) = ChannelPattern::parse(pattern) {
            let shape = parsed.shape();
            if let Some(found) = self
                .entries
                .iter()
                .find(|entry| entry.pattern.shape() == shape)
            {
                return Some(found.pattern.as_str());
            }
        }
        self.entries
            .iter()
            .map(|entry| {
                (
                    crate::routes::distance(entry.pattern.as_str(), pattern),
                    entry.pattern.as_str(),
                )
            })
            .min()
            .filter(|(distance, _)| *distance <= 3 && *distance < pattern.len())
            .map(|(_, known)| known)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip() {
        for value in [
            "42",
            "acme",
            "acme.com.br",
            "joão",
            "a:b",
            "x y",
            "-_-",
            "ünï",
        ] {
            let encoded = encode(value).unwrap();
            assert!(encoded.bytes().all(literal_byte), "{encoded}");
            assert!(!encoded.contains('.'));
            assert_eq!(decode(&encoded).as_deref(), Some(value), "{encoded}");
        }
        assert_eq!(encode("acme.com.br").unwrap(), "acme:2Ecom:2Ebr");
        assert_eq!(encode("joão").unwrap(), "jo:C3:A3o");
        assert_eq!(encode(""), Err(ValueProblem::Empty));
        assert_eq!(encode(&"a".repeat(101)), Err(ValueProblem::TooLong));
        assert_eq!(encode(&".".repeat(34)), Err(ValueProblem::TooLong));
        assert!(encode(&".".repeat(33)).is_ok());
    }

    #[test]
    fn decode_takes_only_what_encode_writes() {
        for bad in ["", ":", ":2", ":2e", ":41", "a:", "a:G0", ":FF", "a.b"] {
            assert_eq!(decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn patterns_parse() {
        let pattern = ChannelPattern::parse("shop.orders.{id}").unwrap();
        assert_eq!(pattern.params().collect::<Vec<_>>(), ["id"]);
        assert!(ChannelPattern::parse("a:b.c-d_e").is_ok());
        for (bad, problem) in [
            ("", "not empty"),
            ("shop..orders", "empty segment"),
            (
                "shop.orders-{id}",
                "a parameter is a whole segment: orders-{id}",
            ),
            ("shop.{Id}", "lower-case"),
            ("shop.{id}.{id}", "appears twice"),
            ("shop.ord ers", "ASCII letters"),
            ("rwfw.x", "the prefix rwfw. belongs to the framework"),
        ] {
            let error = ChannelPattern::parse(bad).unwrap_err();
            assert!(error.contains(problem), "{bad}: {error}");
        }
        assert!(ChannelPattern::parse("rwfwx.y").is_ok());
    }

    #[test]
    fn only_the_framework_has_the_prefix_rwfw() {
        let bell = ChannelPattern::parse_as("rwfw.notifications.{user}", true).unwrap();
        assert_eq!(bell.params().collect::<Vec<_>>(), ["user"]);
        let error = ChannelPattern::parse_as("shop.x", true).unwrap_err();
        assert!(error.contains("starts with rwfw."), "{error}");
        let mut channels = Channels::new();
        channels.framework_channel("rwfw.notifications.{user}", rules::anyone);
        channels.channel("rwfw.notifications.{user}", rules::anyone);
        let error = ChannelTable::build(channels).err().unwrap().to_string();
        assert!(
            error.contains("the prefix rwfw. belongs to the framework"),
            "{error}"
        );
    }

    #[test]
    fn names_match_with_decoded_values() {
        let pattern = ChannelPattern::parse("accounts.{account}.mailboxes").unwrap();
        let values = pattern.matches("accounts.acme:2Ecom.mailboxes").unwrap();
        assert_eq!(values["account"], "acme.com");
        assert!(pattern.matches("accounts.acme.com.mailboxes").is_none());
        assert!(pattern.matches("accounts.acme.inbox").is_none());
        assert!(pattern.matches("accounts.acme:2ecom.mailboxes").is_none());
        let mut given = BTreeMap::new();
        given.insert("account", encode("acme.com").unwrap());
        assert_eq!(
            pattern.name(&given).unwrap(),
            "accounts.acme:2Ecom.mailboxes"
        );
    }

    #[test]
    fn overlapping_patterns_are_found() {
        let parse = |text| ChannelPattern::parse(text).unwrap();
        assert!(parse("shop.orders.{id}").overlaps(&parse("shop.orders.recent")));
        assert!(parse("a.{x}.c").overlaps(&parse("a.{y}.c")));
        assert!(!parse("shop.orders.{id}").overlaps(&parse("shop.orders.{id}.items")));
        assert!(!parse("shop.orders").overlaps(&parse("shop.products")));
    }

    fn declare(entries: &[(&str, &str)]) -> anyhow::Result<ChannelTable> {
        let mut channels = Channels::new();
        for (module, pattern) in entries {
            channels.module = module.to_string();
            channels.channel(pattern, rules::anyone);
        }
        ChannelTable::build(channels)
    }

    #[test]
    fn the_table_refuses_every_problem_at_once() {
        let error = declare(&[
            ("shop", "shop.orders.{id}"),
            ("shop", "shop.orders.recent"),
            ("shop", "rwfw.x"),
            ("blog", "shop.orders.{id}"),
            ("shop", "shop.orders-{id}"),
        ])
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains(
            "channel patterns \"shop.orders.{id}\" (module `shop`) and \"shop.orders.recent\" \
             (module `shop`) match the same names"
        ));
        assert!(error.contains(
            "module `shop`: channel pattern \"rwfw.x\": the prefix rwfw. belongs to the framework"
        ));
        assert!(error.contains(
            "channel pattern \"shop.orders.{id}\" is declared twice (module `shop` and module \
             `blog`)"
        ));
        assert!(error.contains(
            "module `shop`: channel pattern \"shop.orders-{id}\": a parameter is a whole \
             segment: orders-{id}"
        ));
    }

    #[test]
    fn the_table_finds_and_suggests() {
        let table = declare(&[("shop", "shop.orders.{id}"), ("shop", "shop.products")]).unwrap();
        let (entry, values) = table.find("shop.orders.42").unwrap();
        assert_eq!(entry.pattern.as_str(), "shop.orders.{id}");
        assert_eq!(values["id"], "42");
        assert!(table.find("shop.orders").is_none());
        assert_eq!(table.suggest("shop.order.{id}"), Some("shop.orders.{id}"));
        assert_eq!(
            table.suggest("shop.orders.{order}"),
            Some("shop.orders.{id}")
        );
        assert_eq!(table.suggest("billing.x"), None);
    }

    #[test]
    fn errors_of_a_request_are_refusals() {
        assert!(matches!(Verdict::of(Ok(true)), Verdict::Yes));
        assert!(matches!(Verdict::of(Ok(false)), Verdict::No));
        assert!(matches!(
            Verdict::of(Err(AppError::BadRequest("x".into()))),
            Verdict::No
        ));
        assert!(matches!(
            Verdict::of(Err(AppError::Internal(anyhow::anyhow!("db")))),
            Verdict::Unknown(_)
        ));
    }
}
