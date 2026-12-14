pub mod local;
#[cfg(feature = "oidc")]
pub mod oidc;
#[cfg(not(feature = "oidc"))]
#[path = "oidc_disabled.rs"]
pub mod oidc;

use rwfw_core::error::AppError;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct AuthRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug)]
pub struct AuthResult {
    pub user_id: sea_orm::prelude::Uuid,
    pub email: String,
    pub name: String,
}

/// Why a sign-in failed. Only [`AuthError::InvalidCredentials`] is an attempt: it answers
/// "Invalid email or password" and counts in the sign-in limits. A failure of the infrastructure
/// (the database, the password check busy) keeps its own answer, a 500 or a 503, and gives the
/// limits' slots back.
#[derive(Debug)]
pub enum AuthError {
    InvalidCredentials,
    Infra(AppError),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::InvalidCredentials => f.write_str("invalid email or password"),
            AuthError::Infra(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for AuthError {}

impl From<AppError> for AuthError {
    fn from(error: AppError) -> Self {
        AuthError::Infra(error)
    }
}

impl From<anyhow::Error> for AuthError {
    fn from(error: anyhow::Error) -> Self {
        AuthError::Infra(error.into())
    }
}

impl From<sea_orm::DbErr> for AuthError {
    fn from(error: sea_orm::DbErr) -> Self {
        AuthError::Infra(error.into())
    }
}

#[async_trait::async_trait]
pub trait AuthStrategy: Send + Sync {
    fn name(&self) -> &str;
    fn login_url(&self) -> Option<String> {
        None
    }
    async fn authenticate(
        &self,
        db: &sea_orm::DatabaseConnection,
        req: &AuthRequest,
    ) -> Result<AuthResult, AuthError>;
}
