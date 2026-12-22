//! Links that show a file or a chat to everyone who has them.

use std::path::PathBuf;

use secret_db::artifacts::Artifact;
use secret_db::shares::{self as store, Share};
use secret_db::{DbError, begin, begin_system};
use secret_tools::shares::{self, NewShare, Shown};
use secret_types::Actor;
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::approvals::explain;
use crate::engine::Engine;
use crate::{CoreError, Result};

/// How a link is limited.
#[derive(Debug, Default)]
pub struct Limits {
    pub password: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
    pub max_uses: Option<i32>,
}

/// What someone with a link gets.
pub enum Visit {
    /// The link does not work, or no longer.
    Nothing,
    /// They have to ask for it, and give the password if there is one.
    Closed {
        password: bool,
        wrong: bool,
        file: Option<(String, i64)>,
    },
    File(Box<Artifact>, PathBuf),
    Chat(Value),
}

impl Engine {
    pub async fn shares(&self, actor: &Actor) -> Result<Vec<Share>> {
        let user_id = actor.user_id.expect("shares belong to users");
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::list(&mut tx, user_id).await?)
    }

    /// What others would see of a chat: the text of the branch in use, or of
    /// these messages of it. No thinking, tools, files, or anything that
    /// arrived from elsewhere.
    pub async fn shown_of_chat(
        &self,
        actor: &Actor,
        chat_id: Uuid,
        only: Option<&[Uuid]>,
    ) -> Result<Value> {
        let detail = self.chat_detail(actor, chat_id).await?;
        let visible = detail.visible();
        if let Some(only) = only
            && !only.iter().all(|id| visible.iter().any(|m| m.id == *id))
        {
            return Err(CoreError::NotFound(
                "message in the visible part of this chat",
            ));
        }
        let messages: Vec<Value> = visible
            .iter()
            .filter(|m| only.is_none_or(|ids| ids.contains(&m.id)))
            .filter(|m| !m.body.trim().is_empty())
            .map(|m| json!({ "role": m.role, "text": m.body.trim() }))
            .collect();
        if messages.is_empty() {
            return Err(CoreError::Invalid("there is nothing to show".into()));
        }
        Ok(json!({ "title": detail.chat().title, "messages": messages }))
    }

    /// Returns the share, and its address, which is not kept.
    pub async fn share_chat(
        &self,
        actor: &Actor,
        chat_id: Uuid,
        only: Option<&[Uuid]>,
        limits: Limits,
    ) -> Result<(Share, String)> {
        let content = self.shown_of_chat(actor, chat_id, only).await?;
        let name = content["title"].as_str().unwrap_or_default().to_owned();
        let shown = Shown::Chat {
            id: chat_id,
            content,
        };
        self.share(actor, name, shown, limits).await
    }

    pub async fn share_file(
        &self,
        actor: &Actor,
        id: Uuid,
        version: Option<i32>,
        limits: Limits,
    ) -> Result<(Share, String)> {
        let missing = |_| CoreError::NotFound("artifact");
        let artifact = self.files().get(actor, None, id).await.map_err(missing)?;
        let version = version.unwrap_or(artifact.version);
        // Whether there is such a version.
        let path = self.files().path(actor, &artifact, Some(version)).await;
        path.map_err(|_| CoreError::NotFound("version"))?;
        let shown = Shown::File { id, version };
        self.share(actor, artifact.name, shown, limits).await
    }

    async fn share(
        &self,
        actor: &Actor,
        name: String,
        shown: Shown,
        limits: Limits,
    ) -> Result<(Share, String)> {
        let new = NewShare {
            name,
            shown,
            password: limits.password,
            expires_at: limits.expires_at,
            max_uses: limits.max_uses,
        };
        let made = shares::create(&self.0.pool, &self.0.settings, actor, new).await;
        made.map_err(explain)
    }

    pub async fn delete_share(&self, actor: &Actor, id: Uuid) -> Result<()> {
        if !self.shares(actor).await?.iter().any(|s| s.id == id) {
            return Err(CoreError::NotFound("share"));
        }
        let deleted = shares::delete(&self.0.pool, actor, id).await;
        deleted.map_err(explain)
    }

    /// Someone followed a link. `asked` is the password they entered, maybe
    /// empty, once they have asked for what is there.
    pub async fn visit(&self, token: &str, asked: Option<&str>) -> Result<Visit> {
        let found = shares::find(&self.0.pool, &self.0.settings, token).await;
        let Some(share) = found.map_err(explain)? else {
            return Ok(Visit::Nothing);
        };
        // Nothing of a suspended user is shown.
        let Some(owner) = self.acting(share.user_id, None).await? else {
            return Ok(Visit::Nothing);
        };
        let mut file = None;
        if let (Some(id), Some(version)) = (share.artifact_id, share.artifact_version) {
            let files = self.files();
            let Ok(artifact) = files.get(&owner, None, id).await else {
                return Ok(Visit::Nothing);
            };
            let versions = files.versions(&owner, id).await.unwrap_or_default();
            let size = versions.iter().find(|v| v.version == version);
            let Some(size) = size.map(|v| v.size_bytes) else {
                return Ok(Visit::Nothing);
            };
            let Ok(path) = files.path(&owner, &artifact, Some(version)).await else {
                return Ok(Visit::Nothing);
            };
            file = Some((artifact, path, size));
        }
        let password = share.password.is_some();
        let closed = |wrong| Visit::Closed {
            password,
            wrong,
            // Not even its name is told before the password.
            file: file
                .as_ref()
                .filter(|_| !password)
                .map(|(a, _, size)| (a.name.clone(), *size)),
        };
        // Apps that preview links must not use them up.
        let at_once = file.is_none() && !password && share.max_uses.is_none();
        match asked {
            None if !at_once => return Ok(closed(false)),
            Some(given) if !shares::is_password(&share, given).await.map_err(explain)? => {
                return Ok(closed(true));
            }
            _ => {}
        }
        let mut tx = begin_system(&self.0.pool).await?;
        if !store::count_use(&mut tx, share.id).await? {
            return Ok(Visit::Nothing);
        }
        tx.commit().await.map_err(DbError::from)?;
        Ok(match (file, share.content) {
            (Some((artifact, path, _)), _) => Visit::File(Box::new(artifact), path),
            (None, Some(content)) => Visit::Chat(content),
            (None, None) => Visit::Nothing,
        })
    }
}
