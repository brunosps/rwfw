use rwfw_core::error::AppError;

use super::{AuthError, AuthRequest, AuthResult, AuthStrategy};

pub struct LocalAuthStrategy;

impl LocalAuthStrategy {
    pub fn new() -> Self {
        Self
    }

    pub fn hash_password(password: &str) -> anyhow::Result<String> {
        rwfw_core::auth::hash_password(password)
    }

    pub fn verify_password(password: &str, hash: &str) -> anyhow::Result<bool> {
        rwfw_core::auth::verify_password(password, hash)
    }

    /// [`authenticate`](AuthStrategy::authenticate), with the hash the password matched: whoever
    /// makes the session checks, with the account locked, that it is still the account's.
    ///
    /// An email without an account and an account without a password check the password against
    /// [`FAKE_HASH`]: the three cases do the same work and answer the same, so the time of the
    /// answer does not say which emails have an account.
    pub(crate) async fn check(
        &self,
        db: &sea_orm::DatabaseConnection,
        req: &AuthRequest,
    ) -> Result<(AuthResult, String), AuthError> {
        let user = crate::repositories::user_repo::UserRepository::new(db.clone())
            .find_by_email(&req.email)
            .await?;
        let hash = user
            .as_ref()
            .and_then(|user| user.password_hash.as_deref())
            .unwrap_or(FAKE_HASH);
        let matches = rwfw_core::auth::verify_password_async(&req.password, hash).await?;
        let Some(user) = user.filter(|_| matches) else {
            return Err(AuthError::InvalidCredentials);
        };
        let Some(hash) = user.password_hash else {
            return Err(AuthError::InvalidCredentials);
        };
        let result = AuthResult {
            user_id: user.id,
            email: user.email,
            name: user.name,
        };
        Ok((result, hash))
    }
}

#[async_trait::async_trait]
impl AuthStrategy for LocalAuthStrategy {
    fn name(&self) -> &str {
        "local"
    }

    async fn authenticate(
        &self,
        db: &sea_orm::DatabaseConnection,
        req: &AuthRequest,
    ) -> Result<AuthResult, AuthError> {
        let (result, _) = self.check(db, req).await?;
        not_blocked(db, result.user_id).await?;
        Ok(result)
    }
}

/// A door of the app's own makes no session, which is what stops a blocked account at `/auth/login`:
/// it gets the 403 `account_blocked` here, after the password, so only who has it learns of the block.
pub(crate) async fn not_blocked(
    db: &sea_orm::DatabaseConnection,
    user_id: sea_orm::prelude::Uuid,
) -> Result<(), AuthError> {
    let account = crate::accounts::load(db, user_id)
        .await
        .map_err(|error| AuthError::Infra(error.into()))?;
    match account.is_some_and(|account| account.blocked) {
        true => Err(AuthError::Infra(AppError::public(
            axum::http::StatusCode::FORBIDDEN,
            rwfw_core::auth::Owes::Blocked.code(),
        ))),
        false => Ok(()),
    }
}

/// An Argon2 hash with the parameters of `Argon2::default()`, of a random secret nobody kept.
pub const FAKE_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$5Zc2Q9r4r+YjT2+5Fyj+kA$vL01wneTo8IRHFHWra0i7VqYj0ufaZ3m60arJ44xGo8";

#[cfg(test)]
mod tests {
    use super::FAKE_HASH;

    /// The fake check costs what a real one does: the parameters of the hashes `hash_password`
    /// makes.
    #[test]
    fn the_fake_hash_has_the_default_parameters() {
        let real = rwfw_core::auth::hash_password("a password").unwrap();
        let params = |hash: &str| hash.rsplitn(3, '$').nth(2).unwrap().to_string();
        assert_eq!(params(FAKE_HASH), params(&real));
        assert!(!rwfw_core::auth::verify_password("", FAKE_HASH).unwrap());
    }
}
