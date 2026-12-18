//! The user of a test: a row in `auth_users` with a known password, and the roles and
//! permissions the test gives it.

use std::future::Future;
use std::panic::Location;
use std::sync::OnceLock;

use fake::Fake;
use fake::faker::name::en::Name;

use super::TestApp;
use super::factory::__private::{Definition, StdRng, Step, definition};
use super::factory::{Factory, FactoryBuilder};

/// The password of a [`UserFactory`] user, unless the test gives another.
pub const DEFAULT_PASSWORD: &str = "password";

/// A user in `auth_users`, the table of mod-auth:
///
/// ```ignore
/// let editor = UserFactory::new().role("editor").create(&app).await;
/// app.sign_in(editor.id).await;
/// ```
///
/// The name comes from `fake`, the e-mail is `user{n}@example.test`, the password is
/// [`DEFAULT_PASSWORD`] and the e-mail is confirmed (`.unverified()` leaves it pending).
#[derive(Clone, Debug)]
pub struct UserFactory {
    pub name: String,
    pub email: String,
    pub password: String,
    /// `auth_users.email_verified_at` is set at the insert.
    pub email_verified: bool,
}

/// The user a [`UserFactory`] wrote, with its password in clear for a sign-in form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestUser {
    pub id: uuid::Uuid,
    pub name: String,
    pub email: String,
    pub password: String,
}

/// The builder of [`UserFactory`].
#[must_use]
pub struct UserFactoryBuilder {
    steps: Vec<Step<UserFactory>>,
    roles: Vec<String>,
    permissions: Vec<String>,
}

impl UserFactory {
    /// A builder with the defaults.
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> UserFactoryBuilder {
        UserFactoryBuilder {
            steps: Vec::new(),
            roles: Vec::new(),
            permissions: Vec::new(),
        }
    }
}

impl Definition for UserFactory {
    fn definition(n: u64, rng: &mut StdRng) -> Self {
        Self {
            name: Name().fake_with_rng(rng),
            email: format!("user{n}@example.test"),
            password: DEFAULT_PASSWORD.to_string(),
            email_verified: true,
        }
    }
}

impl Factory for UserFactory {
    type Builder = UserFactoryBuilder;
    type Output = TestUser;

    fn new() -> UserFactoryBuilder {
        UserFactory::new()
    }
}

impl FactoryBuilder for UserFactoryBuilder {
    type Output = TestUser;

    fn create(self, app: &TestApp) -> impl Future<Output = TestUser> {
        UserFactoryBuilder::create(self, app)
    }
}

impl UserFactoryBuilder {
    /// The name.
    pub fn name(self, name: impl Into<String>) -> Self {
        let name = name.into();
        self.state(move |user| user.name = name.clone())
    }

    /// The e-mail. Two users of a test cannot share one.
    pub fn email(self, email: impl Into<String>) -> Self {
        let email = email.into();
        self.state(move |user| user.email = email.clone())
    }

    /// The password, in clear: the factory stores its hash.
    pub fn password(self, password: impl Into<String>) -> Self {
        let password = password.into();
        self.state(move |user| user.password = password.clone())
    }

    /// A user who has not confirmed the e-mail: `email_verified_at` stays empty.
    pub fn unverified(self) -> Self {
        self.state(|user| user.email_verified = false)
    }

    /// Change the row after the defaults, in the order of the calls.
    pub fn state(mut self, state: impl Fn(&mut UserFactory) + Send + Sync + 'static) -> Self {
        self.steps.push(Step::new(move |user, _| state(user)));
        self
    }

    /// A [`state`](Self::state) that takes the index of the row in this call (0, 1, 2…).
    pub fn sequence(
        mut self,
        state: impl Fn(&mut UserFactory, usize) + Send + Sync + 'static,
    ) -> Self {
        self.steps.push(Step::new(state));
        self
    }

    /// Give the user `role`, created when the app has no such role.
    pub fn role(mut self, role: impl Into<String>) -> Self {
        self.roles.push(role.into());
        self
    }

    /// [`role`](Self::role)`("admin")`: every permission.
    pub fn admin(self) -> Self {
        self.role("admin")
    }

    /// Give the user `permission`, through a role of its own. A permission no module declares
    /// fails the test.
    pub fn permission(mut self, permission: impl Into<String>) -> Self {
        self.permissions.push(permission.into());
        self
    }

    /// The row, without writing it.
    pub fn make(self, app: &TestApp) -> UserFactory {
        let mut user = definition::<UserFactory>(app);
        for step in &self.steps {
            step.apply(&mut user, 0);
        }
        user
    }

    /// Write one user.
    #[track_caller]
    pub fn create<'a>(self, app: &'a TestApp) -> impl Future<Output = TestUser> + 'a {
        let caller = Location::caller();
        async move {
            let mut users = self.write(app, 1, caller).await;
            users.pop().expect("one user")
        }
    }

    /// Write `count` users.
    #[track_caller]
    pub fn create_many<'a>(
        self,
        app: &'a TestApp,
        count: usize,
    ) -> impl Future<Output = Vec<TestUser>> + 'a {
        let caller = Location::caller();
        async move { self.write(app, count, caller).await }
    }

    async fn write(
        self,
        app: &TestApp,
        count: usize,
        caller: &'static Location<'static>,
    ) -> Vec<TestUser> {
        let mut users = Vec::with_capacity(count);
        for index in 0..count {
            let mut user = definition::<UserFactory>(app);
            for step in &self.steps {
                step.apply(&mut user, index);
            }
            let written = app
                .clock()
                .scope(insert(app, user, &self.roles, &self.permissions))
                .await;
            users.push(written.unwrap_or_else(|error| {
                panic!("{caller}: UserFactory could not write to auth_users: {error:#}")
            }));
        }
        users
    }
}

async fn insert(
    app: &TestApp,
    user: UserFactory,
    roles: &[String],
    permissions: &[String],
) -> anyhow::Result<TestUser> {
    use crate::auth;

    let db = app.db();
    let id = uuid::Uuid::new_v4();
    let now = crate::clock::now().fixed_offset();
    let name = &user.name;
    let email = &user.email;
    let password_hash = password_hash(&user.password)?;
    let verified_at = user.email_verified.then_some(now);
    crate::sql!(
        "INSERT INTO auth_users \
             (id, name, email, password_hash, created_at, updated_at, email_verified_at) \
         VALUES ({id}, {name}, {email}, {password_hash}, {now}, {now}, {verified_at})"
    )
    .execute(db)
    .await?;

    for role in roles {
        if !auth::role_exists(db, role).await? {
            auth::ensure_role(db, role, "Created by a test").await?;
        }
        auth::assign_role(db, id, role).await?;
    }
    if !permissions.is_empty() {
        let own = format!("user-{id}");
        auth::ensure_role(db, &own, "The permissions of one test user").await?;
        for permission in permissions {
            auth::grant_permission_to_role(db, &own, permission)
                .await
                .map_err(|error| {
                    anyhow::anyhow!("{error}; a module declares it in `permissions()`")
                })?;
        }
        auth::assign_role(db, id, &own).await?;
    }

    Ok(TestUser {
        id,
        name: user.name,
        email: user.email,
        password: user.password,
    })
}

/// Argon2 is slow on purpose: the hash of [`DEFAULT_PASSWORD`] is made once a process.
fn password_hash(password: &str) -> anyhow::Result<String> {
    static DEFAULT: OnceLock<String> = OnceLock::new();
    if password == DEFAULT_PASSWORD {
        if let Some(hash) = DEFAULT.get() {
            return Ok(hash.clone());
        }
        let hash = crate::auth::hash_password(password)?;
        return Ok(DEFAULT.get_or_init(|| hash).clone());
    }
    crate::auth::hash_password(password)
}
