//! Factories: rows for a test, with sample data. `#[derive(Factory)]` writes a factory's
//! builder; the builder calls what is here.
//!
//! ```ignore
//! use rwfw_core::testing::{Factory, UserFactory};
//! use rwfw_core::testing::fake::faker::lorem::en::Sentence;
//!
//! #[derive(Clone, Debug, Factory)]
//! #[factory(model = Post, timestamps)]
//! pub struct PostFactory {
//!     #[factory(fake = Sentence(2..5))]
//!     pub title: String,
//!     #[factory(belongs_to = UserFactory)]
//!     pub author_id: uuid::Uuid,
//! }
//!
//! let post = PostFactory::new().title("Hello").create(&app).await;
//! ```
//!
//! The guide is the "Factories" section of `docs/TESTING.md`.

use std::any::TypeId;
use std::collections::HashMap;
use std::future::Future;
use std::panic::Location;
use std::sync::{Mutex, MutexGuard};

use fake::rand::SeedableRng;
use fake::rand::rngs::StdRng;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ConnectionTrait, DbErr, EntityName, EntityTrait,
    FromQueryResult, IntoActiveModel, QueryResult, Statement, TryGetable, Value,
};

use super::TestApp;

/// The variable that sets the seed of the sample data, to repeat a test's values.
pub const TEST_SEED: &str = "RWFW_TEST_SEED";

/// A factory: the struct `#[derive(Factory)]` is on. Its fields are the row's columns.
pub trait Factory: Sized + 'static {
    /// What [`new`](Factory::new) returns: setters, states and `create`.
    type Builder: FactoryBuilder<Output = Self::Output>;
    /// What `create` returns: the model, a [`Row`] or the `returns` type.
    type Output;

    /// A builder with the defaults of each field.
    fn new() -> Self::Builder;
}

/// A factory's builder, for code that takes any factory, such as a `belongs_to` field.
pub trait FactoryBuilder: Sized {
    /// What [`create`](FactoryBuilder::create) returns.
    type Output;

    /// Write one row and return it.
    fn create(self, app: &TestApp) -> impl Future<Output = Self::Output>;
}

/// A row a `table` factory wrote, as the database returned it (`RETURNING *`).
pub struct Row(QueryResult);

impl Row {
    /// The value of `column`. Panics when the row has no such column or the type does not fit.
    #[track_caller]
    pub fn get<T: TryGetable>(&self, column: &str) -> T {
        self.try_get(column)
            .unwrap_or_else(|error| panic!("the row has no `{column}` of that type: {error}"))
    }

    /// The value of `column`, or the error.
    pub fn try_get<T: TryGetable>(&self, column: &str) -> Result<T, DbErr> {
        self.0.try_get("", column)
    }

    /// The row as SeaORM read it.
    pub fn query_result(&self) -> &QueryResult {
        &self.0
    }
}

impl std::fmt::Debug for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Row").field(&self.0.column_names()).finish()
    }
}

/// The sample data of one test app: a seeded generator and a sequence per factory.
pub(crate) struct State {
    seed: u64,
    rng: Mutex<StdRng>,
    sequences: Mutex<HashMap<TypeId, u64>>,
}

impl State {
    /// The seed comes from [`TEST_SEED`], or is drawn. It goes to the test's output, which
    /// `cargo test` shows when the test fails.
    pub(crate) fn new() -> anyhow::Result<Self> {
        let seed = match std::env::var(TEST_SEED) {
            Ok(value) => value
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("{TEST_SEED} must be a number, not {value:?}"))?,
            Err(_) => fake::rand::random(),
        };
        eprintln!("rwfw test seed: {seed} ({TEST_SEED}={seed} repeats this test's sample data)");
        Ok(Self::with_seed(seed))
    }

    pub(crate) fn with_seed(seed: u64) -> Self {
        Self {
            seed,
            rng: Mutex::new(StdRng::seed_from_u64(seed)),
            sequences: Mutex::default(),
        }
    }

    pub(crate) fn seed(&self) -> u64 {
        self.seed
    }

    /// The next number of `factory`'s sequence: 1, 2, 3…
    fn next(&self, factory: TypeId) -> u64 {
        let mut sequences = self.sequences.lock().unwrap_or_else(|e| e.into_inner());
        let n = sequences.entry(factory).or_default();
        *n += 1;
        *n
    }

    fn rng(&self) -> MutexGuard<'_, StdRng> {
        self.rng.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Not public API: what `#[derive(Factory)]` expands to.
#[doc(hidden)]
pub mod __private {
    use super::*;

    pub use fake::rand::rngs::StdRng;
    pub use sea_orm;

    /// The defaults of a factory: one row for the sequence number `n`.
    pub trait Definition: Sized + 'static {
        fn definition(n: u64, rng: &mut StdRng) -> Self;
    }

    type StepFn<T> = dyn Fn(&mut T, usize) + Send + Sync;

    /// A setter or a state: it changes a row, given its index in the call.
    pub struct Step<T>(Box<StepFn<T>>);

    impl<T> Step<T> {
        pub fn new(step: impl Fn(&mut T, usize) + Send + Sync + 'static) -> Self {
            Self(Box::new(step))
        }

        pub fn apply(&self, row: &mut T, index: usize) {
            (self.0)(row, index)
        }
    }

    /// The defaults of the next row of `F`, with its number in the sequence.
    pub fn definition<F: Definition>(app: &TestApp) -> F {
        let state = &app.inner.factories;
        let n = state.next(TypeId::of::<F>());
        F::definition(n, &mut state.rng())
    }

    /// Write a row through its `ActiveModel`, in the app's clock.
    pub async fn insert_model<A>(
        app: &TestApp,
        model: A,
        caller: &'static Location<'static>,
        factory: &str,
    ) -> <A::Entity as EntityTrait>::Model
    where
        A: ActiveModelTrait + ActiveModelBehavior + Send,
        <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
    {
        let entity = A::Entity::default();
        let table = match entity.schema_name() {
            Some(schema) => format!("{schema}.{}", entity.table_name()),
            None => entity.table_name().to_string(),
        };
        match app.clock().scope(model.insert(app.db())).await {
            Ok(model) => model,
            Err(error) => panic!("{caller}: {factory} could not write to {table}: {error}"),
        }
    }

    /// `INSERT INTO table (…) VALUES (…) RETURNING *`, in the app's clock.
    pub async fn insert_row(
        app: &TestApp,
        table: &str,
        columns: Vec<(&'static str, Value)>,
        caller: &'static Location<'static>,
        factory: &str,
    ) -> Row {
        let backend = app.db().get_database_backend();
        let sql = insert_sql(backend, table, columns.iter().map(|(name, _)| *name));
        let values = columns.into_iter().map(|(_, value)| value);
        let statement = Statement::from_sql_and_values(backend, sql, values);
        match app.clock().scope(app.db().query_one(statement)).await {
            Ok(Some(row)) => Row(row),
            Ok(None) => panic!("{caller}: {factory} wrote to {table}, which returned no row"),
            Err(error) => panic!("{caller}: {factory} could not write to {table}: {error}"),
        }
    }

    /// The row as the `returns` type.
    pub fn decode<T: FromQueryResult>(
        row: Row,
        caller: &'static Location<'static>,
        factory: &str,
    ) -> T {
        T::from_query_result(&row.0, "").unwrap_or_else(|error| {
            panic!(
                "{caller}: {factory} wrote the row, but it does not read as {}: {error}",
                std::any::type_name::<T>()
            )
        })
    }

    pub(super) fn insert_sql<'a>(
        backend: sea_orm::DatabaseBackend,
        table: &str,
        columns: impl Iterator<Item = &'a str>,
    ) -> String {
        let columns: Vec<_> = columns.map(super::super::quote_identifier).collect();
        let table = super::super::quote_table(table);
        if columns.is_empty() {
            return format!("INSERT INTO {table} DEFAULT VALUES RETURNING *");
        }
        let placeholders: Vec<_> = (1..=columns.len())
            .map(|index| crate::sql::placeholder(backend, index))
            .collect();
        format!(
            "INSERT INTO {table} ({}) VALUES ({}) RETURNING *",
            columns.join(", "),
            placeholders.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::__private::insert_sql;
    use super::*;
    use fake::Fake;
    use sea_orm::DatabaseBackend;

    #[test]
    fn the_insert_names_each_column_once() {
        assert_eq!(
            insert_sql(
                DatabaseBackend::Postgres,
                "billing.accounts",
                ["id", "name"].into_iter()
            ),
            "INSERT INTO \"billing\".\"accounts\" (\"id\", \"name\") VALUES ($1, $2) RETURNING *"
        );
        assert_eq!(
            insert_sql(DatabaseBackend::Sqlite, "notes", ["body"].into_iter()),
            "INSERT INTO \"notes\" (\"body\") VALUES (?) RETURNING *"
        );
        assert_eq!(
            insert_sql(DatabaseBackend::Sqlite, "notes", std::iter::empty()),
            "INSERT INTO \"notes\" DEFAULT VALUES RETURNING *"
        );
    }

    #[test]
    fn a_sequence_counts_per_factory() {
        let state = State::with_seed(1);
        assert_eq!(state.next(TypeId::of::<u8>()), 1);
        assert_eq!(state.next(TypeId::of::<u8>()), 2);
        assert_eq!(state.next(TypeId::of::<u16>()), 1);
    }

    #[test]
    fn the_same_seed_draws_the_same_values() {
        let draw = |seed| {
            let state = State::with_seed(seed);
            let mut rng = state.rng();
            (0..5)
                .map(|_| (1..1_000_000).fake_with_rng::<u32, _>(&mut *rng))
                .collect::<Vec<_>>()
        };
        assert_eq!(draw(7), draw(7));
        assert_ne!(draw(7), draw(8));
    }
}
