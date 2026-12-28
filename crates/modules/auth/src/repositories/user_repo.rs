use crate::models::user::{self, ActiveModel, Entity as UserEntity};
use sea_orm::*;
use serde::Deserialize;

pub struct UserRepository {
    db: DatabaseConnection,
}

#[derive(Debug, Deserialize)]
pub struct CreateUser {
    pub name: String,
    pub email: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateOauthUser {
    pub name: String,
    pub email: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateUser {
    pub name: Option<String>,
    pub email: Option<String>,
}

impl UserRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }

    pub async fn find_by_id(&self, id: uuid::Uuid) -> anyhow::Result<Option<user::Model>> {
        Ok(UserEntity::find_by_id(id).one(&self.db).await?)
    }

    /// The account of a typed email, by its canonical form (`rwfw_core::auth::email_key`): `Ana@X.com`
    /// finds `ana@x.com`.
    pub async fn find_by_email(&self, email: &str) -> anyhow::Result<Option<user::Model>> {
        match rwfw_core::auth::find_user_id_by_email_key(&self.db, email).await? {
            Some(id) => self.find_by_id(id).await,
            None => Ok(None),
        }
    }

    /// Whether an account holds the email's canonical form, or a live undo of a change of email
    /// reserves it (`crate::tokens::reserved`).
    pub async fn email_taken(&self, email: &str) -> anyhow::Result<bool> {
        crate::accounts::key_taken(&self.db, &rwfw_core::auth::email_key(email)).await
    }

    pub async fn create(&self, data: CreateUser) -> anyhow::Result<user::Model> {
        let password_hash = rwfw_core::auth::hash_password_async(&data.password).await?;
        let now = rwfw_core::clock::now().fixed_offset();
        let model = ActiveModel {
            id: Set(uuid::Uuid::new_v4()),
            name: Set(data.name),
            email: Set(rwfw_core::auth::email_to_store(&data.email)),
            password_hash: Set(Some(password_hash)),
            email_verified_at: Set(None),
            credentials_changed_at: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        };
        Ok(model.insert(&self.db).await?)
    }

    pub async fn create_oauth_user(&self, data: CreateOauthUser) -> anyhow::Result<user::Model> {
        let now = rwfw_core::clock::now().fixed_offset();
        let model = ActiveModel {
            id: Set(uuid::Uuid::new_v4()),
            name: Set(data.name),
            email: Set(rwfw_core::auth::email_to_store(&data.email)),
            password_hash: Set(None),
            email_verified_at: Set(None),
            credentials_changed_at: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        };
        Ok(model.insert(&self.db).await?)
    }

    /// Change the name or the email of the account.
    ///
    /// An email with another canonical form (`rwfw_core::auth::email_key`) is one nobody proved, so
    /// the mark `email_verified_at` goes with the old one, and the account confirms the new one:
    /// `mod_auth::links::send_email_confirmation`. The same email in another case keeps the mark.
    ///
    /// For a person who changes their own email there is `/auth/email/change`, with the password,
    /// the link to the new address and the undo at the old one.
    pub async fn update(&self, id: uuid::Uuid, data: UpdateUser) -> anyhow::Result<user::Model> {
        let txn = self.db.begin().await?;
        // Locked, so no confirmation of the old email lands between the read and the write.
        crate::accounts::lock(&txn, id).await?;
        let user = UserEntity::find_by_id(id)
            .one(&txn)
            .await?
            .ok_or_else(|| anyhow::anyhow!("User not found"))?;

        let old_key = rwfw_core::auth::email_key(&user.email);
        let mut active: ActiveModel = user.into();
        if let Some(name) = data.name {
            active.name = Set(name);
        }
        if let Some(email) = data.email {
            if rwfw_core::auth::email_key(&email) != old_key {
                active.email_verified_at = Set(None);
            }
            active.email = Set(rwfw_core::auth::email_to_store(&email));
        }
        active.updated_at = Set(rwfw_core::clock::now().fixed_offset());
        let user = active.update(&txn).await?;
        txn.commit().await?;
        Ok(user)
    }
}
