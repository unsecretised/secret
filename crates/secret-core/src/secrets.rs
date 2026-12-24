//! What people do with the secrets that code may use.

use secret_db::secrets::{self as store, Secret};
use secret_db::{DbError, audit, begin};
use secret_tools::NewSecret;
use secret_types::Actor;
use serde_json::json;

use crate::approvals::explain;
use crate::chats::owner;
use crate::engine::Engine;
use crate::{CoreError, Result};

impl Engine {
    pub async fn secrets(&self, actor: &Actor) -> Result<Vec<Secret>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::list(&mut tx, owner(actor)).await?)
    }

    /// Only call this for a person, never for the assistant or its code.
    pub async fn save_secret(&self, actor: &Actor, new: NewSecret) -> Result<Secret> {
        if let Some(id) = new.profile_id {
            self.0.memory.profile(actor, id).await?;
        }
        let saved = secret_tools::secrets::save(&self.0.pool, self.tools(), actor, new).await;
        saved.map_err(explain)
    }

    pub async fn delete_secret(&self, actor: &Actor, name: &str) -> Result<()> {
        let mut tx = begin(&self.0.pool, actor).await?;
        if !store::delete(&mut tx, owner(actor), name).await? {
            return Err(CoreError::NotFound("secret"));
        }
        audit::record(&mut tx, actor, "secret.delete", name, json!({})).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }
}
