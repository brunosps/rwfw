//! API tokens for a test (R35), as if someone had created them and copied the value.

use std::future::Future;
use std::panic::Location;

use uuid::Uuid;

use super::TestApp;
use crate::api_tokens::store::{self, NewKey};
use crate::api_tokens::{Secret, Target};
use crate::authz::{Named, Policy};

/// A token of [`TestApp::token`], with its value, for
/// [`TestRequest::bearer`](super::TestRequest::bearer).
#[derive(Clone, PartialEq, Eq)]
pub struct TestToken {
    pub id: Uuid,
    /// The value: what a program sends.
    pub value: String,
}

impl std::fmt::Debug for TestToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TestToken({})", self.id)
    }
}

impl AsRef<str> for TestToken {
    fn as_ref(&self) -> &str {
        &self.value
    }
}

impl TestApp {
    /// An API token of `resource`, with `role`, that ends in 90 days. Nobody created it, so none of
    /// the rules of who creates one are asked.
    ///
    /// ```ignore
    /// let token = app.token(&project, ProjectRole::Author).await;
    /// app.post("/api/projects/1/versions").json(&body).bearer(&token).await.assert_ok();
    /// ```
    #[track_caller]
    pub fn token<'a, P: Policy>(
        &'a self,
        resource: &P,
        role: P::Role,
    ) -> impl Future<Output = TestToken> + 'a {
        self.new_token(Target::of(resource), role.name(), None)
    }

    /// A personal API token of `user` on `resource`. The token stops while the user does not have
    /// `role` there, so the test gives it to them ([`grant`](Self::grant), or a row of the app's).
    #[track_caller]
    pub fn my_token<'a, P: Policy>(
        &'a self,
        user: Uuid,
        resource: &P,
        role: P::Role,
    ) -> impl Future<Output = TestToken> + 'a {
        self.new_token(Target::of(resource), role.name(), Some(user))
    }

    /// An API token of `target`, for an app whose types are a [`Kind`](crate::api_tokens::Kind).
    #[track_caller]
    pub fn token_on<'a>(
        &'a self,
        target: &Target,
        role: &'a str,
    ) -> impl Future<Output = TestToken> + 'a {
        self.new_token(target.clone(), role, None)
    }

    /// [`token_on`](Self::token_on), a personal one of `user`.
    #[track_caller]
    pub fn my_token_on<'a>(
        &'a self,
        user: Uuid,
        target: &Target,
        role: &'a str,
    ) -> impl Future<Output = TestToken> + 'a {
        self.new_token(target.clone(), role, Some(user))
    }

    #[track_caller]
    fn new_token<'a>(
        &'a self,
        target: Target,
        role: &'a str,
        owner: Option<Uuid>,
    ) -> impl Future<Output = TestToken> + 'a {
        let caller = Location::caller();
        async move {
            let tokens = &self.state().api_tokens;
            assert!(
                tokens.is_on(),
                "{caller}: an API token: turn them on: .config(\"api_tokens.enabled\", true) and \
                 .config(\"api_tokens.prefix\", \"cs\")"
            );
            assert!(
                tokens.knows(self.state(), &target.kind, role),
                "{caller}: `{}` takes no API token with the role `{role}`: is it declared, and \
                 without a PARENT?",
                target.kind
            );
            let secret = Secret::generate(tokens.config.prefix());
            let id = Uuid::now_v7();
            let name = format!("test {id}");
            let given = async {
                let new = NewKey {
                    id,
                    target: &target,
                    name: &name,
                    role,
                    owner,
                    created_by: owner,
                    expires_at: crate::clock::now() + chrono::Duration::days(90),
                    hash: secret.hash(),
                    hint: secret.hint(),
                };
                store::insert(self.db(), new).await
            };
            self.clock()
                .scope(given)
                .await
                .unwrap_or_else(|error| panic!("{caller}: an API token: {error}"));
            TestToken {
                id,
                value: secret.reveal().to_string(),
            }
        }
    }
}
