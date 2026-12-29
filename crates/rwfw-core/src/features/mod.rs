//! Features: a function of the app turned on or off by command, without a new version, for
//! everyone at once. The guide is `docs/FEATURES.md` (`rwfw docs features`).
//!
//! ```ignore
//! rwfw_core::feature! {
//!     /// The new checkout, with the address on the same page.
//!     pub NEW_CHECKOUT = "new-checkout", default: false;
//! }
//!
//! if state.features.on(NEW_CHECKOUT) { /* .. */ }
//! ```
//!
//! The values live in memory, so reading one asks the database nothing, and a request, or an
//! attempt of a job, sees the same value from start to end. `rwfw_features` has a row only for
//! what a command changed. A change is told on the bus, and each process reads the table again
//! every 30 s besides.

pub(crate) mod admin;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use minijinja::{Error, ErrorKind};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, DbErr, TransactionTrait};
use tokio::time::Instant;

use crate::bus::{Bus, Message, Subscription};
use crate::sql::{Sql, get_bool, sql};

/// The channel a change is told on; the id is the feature's name.
const CHANNEL: &str = "rwfw.features";
/// How often each process reads the table again, whatever the bus says.
const REREAD: Duration = Duration::from_secs(30);
/// The least time between two warnings of a reading that failed.
const WARN_EVERY: Duration = Duration::from_secs(60);
const MAX_NAME: usize = 64;
/// The longest reason of a change, in characters.
const MAX_REASON: usize = 500;

/// A feature the code declares with [`feature!`](crate::feature).
#[derive(Clone, Copy, Debug)]
pub struct Feature {
    name: &'static str,
    default: bool,
    about: &'static str,
    file: &'static str,
    line: u32,
}

impl Feature {
    /// What [`feature!`](crate::feature) calls. In a `const`, a name that is not one stops the
    /// compilation.
    #[doc(hidden)]
    pub const fn __declare(
        name: &'static str,
        default: bool,
        about: &'static str,
        file: &'static str,
        line: u32,
    ) -> Self {
        let bytes = name.as_bytes();
        assert!(
            !bytes.is_empty() && bytes.len() <= MAX_NAME,
            "a feature's name has 1 to 64 characters"
        );
        let mut i = 0;
        while i < bytes.len() {
            assert!(
                matches!(bytes[i], b'a'..=b'z' | b'0'..=b'9' | b'-'),
                "a feature's name is lower-case ASCII letters, digits and `-`"
            );
            i += 1;
        }
        Self {
            name,
            default,
            about,
            file,
            line,
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The value while no command changed it.
    pub fn default(&self) -> bool {
        self.default
    }

    /// The description, from the `///` lines of the declaration.
    pub fn about(&self) -> &'static str {
        self.about.trim()
    }
}

/// A declaration linked into the binary.
#[doc(hidden)]
pub struct Declared(pub Feature);

inventory::collect!(Declared);

/// Declare features, each with its description, its name and the value it starts with:
///
/// ```ignore
/// rwfw_core::feature! {
///     /// The new checkout, with the address on the same page.
///     pub NEW_CHECKOUT = "new-checkout", default: false;
///     /// The export to a spreadsheet.
///     pub(crate) EXPORT = "export", default: true;
/// }
/// ```
///
/// Each is a `const` of [`Feature`](crate::features::Feature). The name is lower-case ASCII
/// letters, digits and `-`, 1 to 64 characters; another does not compile. Two features of the
/// same name stop the boot.
#[macro_export]
macro_rules! feature {
    ($(
        $(#[doc = $doc:literal])*
        $vis:vis $ident:ident = $name:literal, default: $default:expr;
    )+) => {
        $(
            $(#[doc = $doc])*
            $vis const $ident: $crate::features::Feature = $crate::features::Feature::__declare(
                $name,
                $default,
                ::core::concat!($($doc),*),
                ::core::file!(),
                ::core::line!(),
            );
            $crate::__private::inventory::submit! { $crate::features::Declared($ident) }
        )+
    };
}

/// The values of the features that have a row; the others have the code's.
#[derive(Clone, Debug, Default)]
pub(crate) struct Values(HashMap<String, bool>);

impl Values {
    fn get(&self, feature: Feature) -> bool {
        self.0.get(feature.name).copied().unwrap_or(feature.default)
    }
}

/// The app's features: `state.features`. Clones share it. See the [module](self).
#[derive(Clone)]
pub struct Features {
    inner: Arc<Inner>,
}

struct Inner {
    declared: Vec<Feature>,
    db: DatabaseConnection,
    bus: Bus,
    live: RwLock<Arc<Values>>,
    /// Held from a reading or a writing of the table until the memory has it, so an older
    /// reading never takes the place of a newer value.
    table: tokio::sync::Mutex<()>,
    /// When a failed reading was last warned of.
    warned: Mutex<Option<Instant>>,
}

impl std::fmt::Debug for Features {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Features").finish_non_exhaustive()
    }
}

impl Features {
    /// Whether `feature` is on. It asks the database nothing, and gives the same answer from the
    /// start to the end of a request or of a job's attempt.
    pub fn on(&self, feature: Feature) -> bool {
        crate::trace::record::frozen_features(|| self.inner.live()).get(feature)
    }

    /// Every feature linked into the binary, by name; two of the same name are an error.
    pub(crate) fn declared() -> anyhow::Result<Vec<Feature>> {
        unique(
            inventory::iter::<Declared>
                .into_iter()
                .map(|declared| declared.0)
                .collect(),
        )
    }

    /// The app's features, read from `db`, and the task that follows their changes. With none
    /// declared, neither the table nor the bus is touched.
    pub(crate) async fn start(db: DatabaseConnection, bus: Bus) -> anyhow::Result<Self> {
        let declared = Self::declared()?;
        if declared.is_empty() {
            return Ok(Self::new(declared, Values::default(), db, bus));
        }
        // Before the first reading, so no change falls between the two.
        let subscription = match bus.subscribe([CHANNEL]).await {
            Ok(subscription) => Some(subscription),
            Err(error) => {
                tracing::warn!(
                    target: "rwfw::features",
                    "the features do not hear their changes on the bus ({error}); they are read \
                     again every 30 s"
                );
                None
            }
        };
        let values = match read(&db).await {
            Ok(values) => values,
            Err(error) if is_missing_table(&error) => {
                tracing::error!(
                    target: "rwfw::features",
                    "the rwfw_features table is missing: run the app's `migrate` command. Until \
                     then every feature has the value of the code"
                );
                Values::default()
            }
            Err(error) => anyhow::bail!(
                "could not read the features (rwfw_features): {error}. The app does not start: \
                 with the values of the code, a feature that was turned off would come back on"
            ),
        };
        let features = Self::new(declared, values, db, bus);
        tokio::spawn(follow(features.inner.clone(), subscription));
        Ok(features)
    }

    fn new(declared: Vec<Feature>, values: Values, db: DatabaseConnection, bus: Bus) -> Self {
        Self {
            inner: Arc::new(Inner {
                declared,
                db,
                bus,
                live: RwLock::new(Arc::new(values)),
                table: tokio::sync::Mutex::new(()),
                warned: Mutex::new(None),
            }),
        }
    }

    /// Turn `feature` on or off for every instance, with a `reason` of up to 500 characters.
    pub async fn set(
        &self,
        feature: Feature,
        enabled: bool,
        reason: Option<&str>,
    ) -> anyhow::Result<()> {
        check_reason(reason)?;
        self.change(feature, Some((enabled, reason))).await
    }

    /// Give `feature` the value of the code again.
    pub async fn reset(&self, feature: Feature) -> anyhow::Result<()> {
        self.change(feature, None).await
    }

    async fn change(&self, feature: Feature, value: Option<Row<'_>>) -> anyhow::Result<()> {
        let inner = &self.inner;
        let _table = inner.table.lock().await;
        store(&inner.db, Some(&inner.bus), &[(feature.name, value)]).await?;
        let mut next = Values::clone(&inner.live());
        match value {
            Some((enabled, _)) => next.0.insert(feature.name.to_string(), enabled),
            None => next.0.remove(feature.name),
        };
        inner.replace(next);
        Ok(())
    }
}

impl Inner {
    fn live(&self) -> Arc<Values> {
        self.live
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Put `next` in the memory, with a line of the log for each feature it changes.
    fn replace(&self, next: Values) {
        let mut live = self.live.write().unwrap_or_else(PoisonError::into_inner);
        for feature in &self.declared {
            let (before, after) = (live.get(*feature), next.get(*feature));
            if before != after {
                tracing::info!(
                    target: "rwfw::features",
                    feature = feature.name,
                    before,
                    after,
                    "feature `{}` changed",
                    feature.name
                );
            }
        }
        *live = Arc::new(next);
    }

    /// Read the table again. When it fails, the values stay.
    async fn refresh(&self) {
        let _table = self.table.lock().await;
        match read(&self.db).await {
            Ok(values) => self.replace(values),
            Err(error) => {
                let mut warned = self.warned.lock().unwrap_or_else(PoisonError::into_inner);
                if warned.is_none_or(|at| at.elapsed() >= WARN_EVERY) {
                    *warned = Some(Instant::now());
                    tracing::warn!(
                        target: "rwfw::features",
                        "could not read the features ({error}); they keep their last values"
                    );
                }
            }
        }
    }
}

/// Read the table again at each notice of the bus, at each gap and every 30 s, until the bus
/// closes.
async fn follow(inner: Arc<Inner>, mut subscription: Option<Subscription>) {
    let mut tick = tokio::time::interval_at(Instant::now() + REREAD, REREAD);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        match &mut subscription {
            Some(subscription) => tokio::select! {
                delivery = subscription.recv() => if delivery.is_none() {
                    return;
                },
                _ = tick.tick() => {}
            },
            None => {
                tick.tick().await;
            }
        }
        if inner.bus.is_closed() {
            return;
        }
        inner.refresh().await;
    }
}

/// `features` by name; an error names the two places of a name declared twice.
fn unique(mut features: Vec<Feature>) -> anyhow::Result<Vec<Feature>> {
    features.sort_by_key(|feature| (feature.name, feature.file, feature.line));
    if let Some([first, second]) = features
        .windows(2)
        .find(|pair| pair[0].name == pair[1].name)
    {
        anyhow::bail!(
            "two features are named `{}`: one at {}:{}, the other at {}:{}",
            first.name,
            first.file,
            first.line,
            second.file,
            second.line
        );
    }
    Ok(features)
}

fn check_reason(reason: Option<&str>) -> anyhow::Result<()> {
    if let Some(reason) = reason {
        if reason.chars().count() > MAX_REASON {
            anyhow::bail!("the reason is longer than {MAX_REASON} characters");
        }
        if reason.chars().any(char::is_control) {
            anyhow::bail!("the reason has a control character, such as a line break");
        }
    }
    Ok(())
}

fn table(backend: DatabaseBackend) -> &'static str {
    match backend {
        DatabaseBackend::Sqlite => "rwfw_features",
        _ => "public.rwfw_features",
    }
}

/// Postgres's `undefined_table`, SQLite's "no such table".
fn is_missing_table(error: &DbErr) -> bool {
    let text = error.to_string();
    text.contains("rwfw_features")
        && (text.contains("does not exist") || text.contains("no such table"))
}

/// A database error of a change or of a command, with the way out when the table is missing.
fn table_error(error: DbErr) -> anyhow::Error {
    if is_missing_table(&error) {
        anyhow::anyhow!("the rwfw_features table is missing: run the app's `migrate` command")
    } else {
        error.into()
    }
}

async fn read(db: &DatabaseConnection) -> Result<Values, DbErr> {
    let table = table(db.get_database_backend());
    let rows = sql!("SELECT name, enabled FROM {table:raw}")
        .all(db)
        .await?;
    let mut values = HashMap::with_capacity(rows.len());
    for row in &rows {
        values.insert(row.try_get("", "name")?, get_bool(row, "enabled")?);
    }
    Ok(Values(values))
}

/// What a row says: on or off, and why.
type Row<'a> = (bool, Option<&'a str>);

/// Write each name's row, or delete it with `None`, and tell the bus, in one transaction. Without
/// a bus, the processes see it when they read the table again.
async fn store(
    db: &DatabaseConnection,
    bus: Option<&Bus>,
    changes: &[(&str, Option<Row<'_>>)],
) -> anyhow::Result<()> {
    let table = table(db.get_database_backend());
    let txn = db.begin().await?;
    for &(name, value) in changes {
        let statement = match value {
            Some((enabled, reason)) => {
                let reason = reason.map(str::to_string);
                let at = Sql::now();
                sql!(
                    "INSERT INTO {table:raw} (name, enabled, reason, changed_at) \
                     VALUES ({name}, {enabled}, {reason}, {at}) \
                     ON CONFLICT (name) DO UPDATE SET enabled = excluded.enabled, \
                     reason = excluded.reason, changed_at = excluded.changed_at"
                )
            }
            None => sql!("DELETE FROM {table:raw} WHERE name = {name}"),
        };
        statement.execute(&txn).await.map_err(table_error)?;
        if let Some(bus) = bus {
            bus.publish_in(&txn, Message::new(CHANNEL, name)).await?;
        }
    }
    txn.commit().await?;
    Ok(())
}

/// The features `feature()` reads in a renderer, set at the boot.
pub(crate) type FeaturesCell = Arc<RwLock<Option<Features>>>;

/// `{% if feature("new-checkout") %}` in the templates.
pub(crate) fn feature_function(
    cell: FeaturesCell,
) -> impl Fn(String) -> Result<bool, Error> + Send + Sync + 'static {
    move |name: String| {
        let problem = |text: String| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("feature(\"{name}\"): {text}"),
            )
        };
        let features = cell.read().unwrap_or_else(PoisonError::into_inner).clone();
        let Some(features) = features else {
            return Err(problem(
                "this renderer has no app behind it (ViewRenderer::new), so it has no features"
                    .to_string(),
            ));
        };
        let declared = &features.inner.declared;
        match declared.iter().find(|feature| feature.name == name) {
            Some(feature) => Ok(features.on(*feature)),
            None => Err(problem(format!(
                "no feature has this name; {}",
                names(declared)
            ))),
        }
    }
}

/// The declared names, for an error.
fn names(declared: &[Feature]) -> String {
    if declared.is_empty() {
        return "the app declares none".to_string();
    }
    let names: Vec<&str> = declared.iter().map(Feature::name).collect();
    format!("the declared ones are {}", names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use minijinja::{Environment, context};

    const ONE: Feature = Feature::__declare("one", false, " One.", "a.rs", 3);
    const TWO: Feature = Feature::__declare("two", true, "", "b.rs", 7);

    fn render(cell: FeaturesCell, source: &str) -> Result<String, Error> {
        let mut env = Environment::new();
        env.add_function("feature", feature_function(cell));
        env.render_str(source, context! {})
    }

    #[test]
    fn a_name_declared_twice_is_an_error_with_both_places() {
        assert_eq!(unique(vec![TWO, ONE]).unwrap()[0].name(), "one");
        let again = Feature::__declare("one", true, "", "c.rs", 9);
        let error = unique(vec![ONE, TWO, again]).unwrap_err().to_string();
        assert!(error.contains("`one`"), "{error}");
        assert!(
            error.contains("a.rs:3") && error.contains("c.rs:9"),
            "{error}"
        );
    }

    #[test]
    fn the_template_function_reads_the_row_or_the_code() {
        let values = Values(HashMap::from([("one".to_string(), true)]));
        let features = Features::new(
            vec![ONE, TWO],
            values,
            DatabaseConnection::Disconnected,
            Bus::memory_for_test(8, Duration::ZERO),
        );
        let cell: FeaturesCell = Arc::new(RwLock::new(Some(features)));
        let page = render(cell.clone(), "{{ feature('one') }} {{ feature('two') }}").unwrap();
        assert_eq!(page, "True True");
        let error = format!("{:#}", render(cell, "{{ feature('three') }}").unwrap_err());
        assert!(error.contains("feature(\"three\")"), "{error}");
        assert!(error.contains("one, two"), "{error}");
    }

    #[test]
    fn without_an_app_the_template_function_says_so() {
        let error = render(FeaturesCell::default(), "{{ feature('one') }}").unwrap_err();
        assert!(
            format!("{error:#}").contains("no app behind it"),
            "{error:#}"
        );
    }

    #[test]
    fn a_reason_is_short_and_has_one_line() {
        assert!(check_reason(None).is_ok());
        assert!(check_reason(Some(&"é".repeat(500))).is_ok());
        assert!(check_reason(Some(&"é".repeat(501))).is_err());
        assert!(check_reason(Some("a\nb")).is_err());
    }
}
