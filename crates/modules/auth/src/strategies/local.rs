use super::{AuthError, AuthRequest, AuthResult, AuthStrategy};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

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
}

#[async_trait::async_trait]
impl AuthStrategy for LocalAuthStrategy {
    fn name(&self) -> &str {
        "local"
    }

    /// An email without an account and an account without a password check the password against
    /// [`FAKE_HASH`]: the three cases do the same work and answer the same, so the time of the
    /// answer does not say which emails have an account.
    async fn authenticate(
        &self,
        db: &sea_orm::DatabaseConnection,
        req: &AuthRequest,
    ) -> Result<AuthResult, AuthError> {
        use crate::models::user::{Column, Entity as UserEntity};

        let user = UserEntity::find()
            .filter(Column::Email.eq(&req.email))
            .one(db)
            .await?;
        let hash = user
            .as_ref()
            .and_then(|user| user.password_hash.as_deref())
            .unwrap_or(FAKE_HASH);
        let matches = rwfw_core::auth::verify_password_async(&req.password, hash).await?;
        match user {
            Some(user) if matches && user.password_hash.is_some() => Ok(AuthResult {
                user_id: user.id,
                email: user.email,
                name: user.name,
            }),
            _ => Err(AuthError::InvalidCredentials),
        }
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
