//! The types of an app that does not declare them with `RwfwApp::resource`: a name, the roles and
//! the question whether an account still has one.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use uuid::Uuid;

use crate::app::AppState;
use crate::authz::AuthzId;
use crate::error::AppError;
use crate::scope::ScopedTransaction;

/// A type that takes tokens in an app with rules of its own, declared with `RwfwApp::api_tokens`.
///
/// ```ignore
/// RwfwApp::new(config).api_tokens(
///     Kind::new("project", &["author", "reviewer"]).owner_holds(access::owner_holds),
/// )
///
/// async fn owner_holds(check: OwnerCheck<'_>) -> Result<bool, AppError> {
///     let project: Uuid = check.resource()?;
///     let (user, role) = (check.user, check.role);
///     Ok(sql!("SELECT 1 FROM members WHERE project_id = {project} AND user_id = {user} AND role = {role}")
///         .optional(check.db)
///         .await?
///         .is_some())
/// }
/// ```
#[derive(Clone)]
pub struct Kind {
    pub(crate) name: &'static str,
    pub(crate) roles: Vec<&'static str>,
    holds: Option<Holds>,
}

type Answer<'a> = Pin<Box<dyn Future<Output = Result<bool, AppError>> + Send + 'a>>;
type Holds = Arc<dyn for<'a> Fn(OwnerCheck<'a>) -> Answer<'a> + Send + Sync>;

impl std::fmt::Debug for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kind")
            .field("name", &self.name)
            .field("roles", &self.roles)
            .field("owner_holds", &self.holds.is_some())
            .finish()
    }
}

impl Kind {
    pub fn new(name: &'static str, roles: &[&'static str]) -> Self {
        Kind {
            name,
            roles: roles.to_vec(),
            holds: None,
        }
    }

    /// Whether the owner of a personal token still has its role there: an `async fn` of an
    /// [`OwnerCheck`]. It runs when the token is created and rotated, in each call and right before
    /// a call's commit. `false` is a 401; an error goes out as it is. Without it the type takes no
    /// personal token.
    pub fn owner_holds<F>(mut self, rule: F) -> Self
    where
        F: for<'a> OwnerRule<'a> + 'static,
    {
        let rule = Arc::new(rule);
        self.holds = Some(Arc::new(move |check| {
            let rule = rule.clone();
            Box::pin(async move { rule.ask(check).await })
        }));
        self
    }

    pub(crate) fn takes_personal(&self) -> bool {
        self.holds.is_some()
    }

    pub(crate) async fn holds(&self, check: OwnerCheck<'_>) -> Result<bool, AppError> {
        match &self.holds {
            Some(holds) => holds(check).await,
            None => Ok(false),
        }
    }
}

/// What [`Kind::owner_holds`] asks.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct OwnerCheck<'a> {
    /// In the token's tenant, with the owner as the user.
    pub db: &'a ScopedTransaction,
    pub state: &'a AppState,
    /// The owner.
    pub user: Uuid,
    pub kind: &'a str,
    /// The resource's id as the table keeps it: a `Uuid` without hyphens.
    pub resource_id: &'a str,
    pub role: &'a str,
    pub tenant: Option<&'a str>,
}

impl OwnerCheck<'_> {
    /// The resource's id, by its type.
    pub fn resource<T: AuthzId>(&self) -> Result<T, AppError> {
        parse(self.kind, self.resource_id)
    }
}

/// An `async fn(OwnerCheck<'_>) -> Result<bool, AppError>`: every one is a rule.
pub trait OwnerRule<'a>: Send + Sync {
    fn ask(&self, check: OwnerCheck<'a>) -> impl Future<Output = Result<bool, AppError>> + Send;
}

impl<'a, F, Fut> OwnerRule<'a> for F
where
    F: Fn(OwnerCheck<'a>) -> Fut + Send + Sync,
    Fut: Future<Output = Result<bool, AppError>> + Send + 'a,
{
    fn ask(&self, check: OwnerCheck<'a>) -> impl Future<Output = Result<bool, AppError>> + Send {
        self(check)
    }
}

/// The id a token keeps, read back.
pub(super) fn parse<T: AuthzId>(kind: &str, id: &str) -> Result<T, AppError> {
    T::parse_canonical(id).ok_or_else(|| {
        AppError::Internal(anyhow::anyhow!(
            "api_tokens: the id `{id}` of a `{kind}` is not a {}",
            std::any::type_name::<T>()
        ))
    })
}

/// The resource of a token, where the app has no [`Policy`](crate::authz::Policy) for it:
/// `Target::new("project", project_id).tenant(org_id)`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    pub(crate) tenant: String,
    pub(crate) kind: String,
    pub(crate) id: String,
}

impl Target {
    pub fn new(kind: impl Into<String>, id: impl AuthzId) -> Self {
        Target {
            tenant: String::new(),
            kind: kind.into(),
            id: id.canonical(),
        }
    }

    /// The tenant of the resource, which is the scope of every request of its tokens.
    pub fn tenant(mut self, tenant: impl std::fmt::Display) -> Self {
        self.tenant = tenant.to_string();
        self
    }

    /// The tenant, where the table keeps an empty text for none.
    pub(crate) fn tenant_id(&self) -> Option<&str> {
        Some(self.tenant.as_str()).filter(|tenant| !tenant.is_empty())
    }

    /// The type of the resource.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The resource's id, by its type.
    pub fn resource<T: AuthzId>(&self) -> Result<T, AppError> {
        parse(&self.kind, &self.id)
    }

    /// The target of a type declared with `RwfwApp::resource`.
    pub fn of<P: crate::authz::Policy>(resource: &P) -> Self {
        Target {
            tenant: resource.tenant().unwrap_or_default(),
            kind: P::KIND.to_string(),
            id: resource.id().canonical(),
        }
    }
}
