//! Mail that is forwarded to users.

use secret_db::emails::{self as store, Email};
use secret_db::{DbError, audit, begin};
use secret_settings::keys;
use secret_tools::email::{self, Contents, EmailError};
use secret_types::Actor;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::engine::Engine;

type Result<T> = std::result::Result<T, EmailError>;

/// Followed by the secret of an address.
pub const MAIL_PATH: &str = "/v1/inbound-email/";

fn owner(actor: &Actor) -> Uuid {
    actor.user_id.expect("mail belongs to users")
}

impl Engine {
    /// When the user's address was made, if they have one.
    pub async fn email_address(&self, actor: &Actor) -> Result<Option<OffsetDateTime>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::address(&mut tx, owner(actor)).await?)
    }

    /// The full address to forward mail to. It is shown only now.
    pub async fn new_email_address(&self, actor: &Actor) -> Result<String> {
        let base = self.0.settings.system(keys::PUBLIC_URL).await?;
        let base = base.as_str().expect("validated as text").to_owned();
        let token = email::new_address(&self.0.pool, actor).await?;
        Ok(format!("{base}{MAIL_PATH}{token}"))
    }

    pub async fn delete_email_address(&self, actor: &Actor) -> Result<()> {
        let mut tx = begin(&self.0.pool, actor).await?;
        store::delete_address(&mut tx, owner(actor)).await?;
        audit::record(&mut tx, actor, "email.address", "deleted", json!({})).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    pub async fn receive_email(&self, token: &str, raw: &[u8]) -> Result<()> {
        email::receive(&self.0.pool, &self.0.settings, token, raw).await?;
        self.0.hooks.notify_one();
        Ok(())
    }

    pub async fn emails(
        &self,
        actor: &Actor,
        search: Option<&str>,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Email>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::list(&mut tx, owner(actor), search, before, limit).await?)
    }

    pub async fn email(&self, actor: &Actor, id: Uuid) -> Result<(Email, Contents)> {
        email::open(&self.0.pool, actor, id).await
    }

    pub async fn raw_email(&self, actor: &Actor, id: Uuid) -> Result<Vec<u8>> {
        email::raw(&self.0.pool, actor, id).await
    }

    pub async fn delete_email(&self, actor: &Actor, id: Uuid) -> Result<()> {
        let mut tx = begin(&self.0.pool, actor).await?;
        if !store::delete(&mut tx, owner(actor), id).await? {
            return Err(EmailError::NotFound);
        }
        Ok(tx.commit().await.map_err(DbError::from)?)
    }
}
