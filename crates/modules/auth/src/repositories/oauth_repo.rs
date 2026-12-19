use crate::models::oauth_login_state::{
    ActiveModel as LoginStateActiveModel, Column as LoginStateColumn, Entity as LoginStateEntity,
    Model as LoginStateModel,
};
use sea_orm::*;

pub struct OauthRepository {
    db: DatabaseConnection,
}

pub struct CreateLoginState {
    pub provider: String,
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
    pub return_to: Option<String>,
    pub expires_at: chrono::DateTime<chrono::FixedOffset>,
}

pub struct ExternalIdentity {
    pub provider: String,
    pub issuer: String,
    pub subject: String,
    pub email: String,
    pub email_verified: bool,
    pub name: String,
    pub claims: serde_json::Value,
}

impl OauthRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }

    pub async fn save_login_state(&self, data: CreateLoginState) -> anyhow::Result<()> {
        let model = LoginStateActiveModel {
            id: Set(uuid::Uuid::new_v4()),
            provider: Set(data.provider),
            state: Set(data.state),
            nonce: Set(data.nonce),
            pkce_verifier: Set(data.pkce_verifier),
            return_to: Set(data.return_to),
            expires_at: Set(data.expires_at),
            created_at: Set(rwfw_core::clock::now().fixed_offset()),
        };
        model.insert(&self.db).await?;
        Ok(())
    }

    pub async fn take_login_state(
        &self,
        provider: &str,
        state: &str,
    ) -> anyhow::Result<Option<LoginStateModel>> {
        let row = LoginStateEntity::find()
            .filter(LoginStateColumn::Provider.eq(provider))
            .filter(LoginStateColumn::State.eq(state))
            .one(&self.db)
            .await?;

        let Some(row) = row else {
            return Ok(None);
        };

        LoginStateEntity::delete_by_id(row.id)
            .exec(&self.db)
            .await?;

        if row.expires_at <= rwfw_core::clock::now().fixed_offset() {
            return Ok(None);
        }

        Ok(Some(row))
    }
}
