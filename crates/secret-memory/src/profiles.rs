//! Profiles: the assistant set up for one job.

use std::collections::BTreeMap;

use secret_db::memories as store;
use secret_db::profiles::{self, Profile};
use secret_db::settings::Target;
use secret_db::{DbError, begin};
use secret_types::Actor;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::service::{Author, CoreKind, MemoryService, NewMemory, owner};
use crate::{MemoryError, Result};

const FORMAT: &str = "secret.profile.v1";

pub struct NewProfile {
    pub name: String,
    pub description: String,
    pub model_id: Option<Uuid>,
    pub uses_global_memory: bool,
    pub tools: Option<Vec<String>>,
    /// The only skills it may use, by name.
    pub skills: Option<Vec<String>>,
    /// The only MCP servers it may use, by name.
    pub mcp_servers: Option<Vec<String>>,
}

#[derive(Default)]
pub struct ProfileChanges {
    pub name: Option<String>,
    pub description: Option<String>,
    /// `Some(None)` returns to the default model.
    pub model_id: Option<Option<Uuid>>,
    pub uses_global_memory: Option<bool>,
    /// `Some(None)` allows every tool.
    pub tools: Option<Option<Vec<String>>>,
    pub skills: Option<Option<Vec<String>>>,
    pub mcp_servers: Option<Option<Vec<String>>>,
}

/// A profile as a file. Has no credentials: a model is named, not described.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exported {
    format: String,
    name: String,
    description: String,
    model: Option<String>,
    uses_global_memory: bool,
    tools: Option<Vec<String>>,
    #[serde(default)]
    skills: Option<Vec<String>>,
    #[serde(default)]
    mcp_servers: Option<Vec<String>>,
    soul: String,
    rules: String,
    settings: BTreeMap<String, Value>,
    #[serde(default)]
    memories: Vec<ExportedMemory>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportedMemory {
    title: Option<String>,
    text: String,
}

pub struct Imported {
    pub profile: Profile,
    /// What could not be carried over.
    pub warnings: Vec<String>,
}

fn check_name(name: &str) -> Result<String> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).collect();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(MemoryError::Invalid(
            "name must be 1 to 100 characters".into(),
        ));
    }
    Ok(name)
}

fn check_description(text: &str) -> Result<String> {
    let text = text.replace('\0', "").trim().to_owned();
    if text.chars().count() > 1000 {
        return Err(MemoryError::Invalid(
            "description must be at most 1000 characters".into(),
        ));
    }
    Ok(text)
}

impl MemoryService {
    fn check_tools(&self, tools: Option<Vec<String>>) -> Result<Option<Vec<String>>> {
        let unknown = tools
            .iter()
            .flatten()
            .find(|t| !self.tools.contains(&t.as_str()));
        match unknown {
            Some(name) => Err(MemoryError::Invalid(format!(
                "there is no tool named {name}; use: {}",
                self.tools.join(", ")
            ))),
            None => Ok(tools),
        }
    }

    async fn save_profile(&self, actor: &Actor, profile: &Profile) -> Result<()> {
        let mut tx = begin(&self.pool, actor).await?;
        profiles::save(&mut tx, profile).await.map_err(|e| {
            if e.is_unique_violation() {
                MemoryError::NameTaken
            } else {
                e.into()
            }
        })?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    pub async fn profiles(&self, actor: &Actor) -> Result<Vec<Profile>> {
        let mut tx = begin(&self.pool, actor).await?;
        Ok(profiles::list(&mut tx, owner(actor)).await?)
    }

    pub async fn profile(&self, actor: &Actor, id: Uuid) -> Result<Profile> {
        let mut tx = begin(&self.pool, actor).await?;
        let found = profiles::get(&mut tx, owner(actor), id).await?;
        found.ok_or(MemoryError::NotFound("profile"))
    }

    pub async fn add_profile(&self, actor: &Actor, new: NewProfile) -> Result<Profile> {
        if let Some(id) = new.model_id {
            self.models.model(actor, id).await?;
        }
        let profile = Profile {
            id: Uuid::now_v7(),
            user_id: owner(actor),
            name: check_name(&new.name)?,
            description: check_description(&new.description)?,
            model_id: new.model_id,
            uses_global_memory: new.uses_global_memory,
            tools: self.check_tools(new.tools)?,
            skills: new.skills,
            mcp_servers: new.mcp_servers,
            created_at: OffsetDateTime::now_utc(),
        };
        self.save_profile(actor, &profile).await?;
        Ok(profile)
    }

    pub async fn change_profile(
        &self,
        actor: &Actor,
        id: Uuid,
        changes: ProfileChanges,
    ) -> Result<Profile> {
        let mut profile = self.profile(actor, id).await?;
        if let Some(name) = changes.name {
            profile.name = check_name(&name)?;
        }
        if let Some(text) = changes.description {
            profile.description = check_description(&text)?;
        }
        if let Some(model_id) = changes.model_id {
            if let Some(id) = model_id {
                self.models.model(actor, id).await?;
            }
            profile.model_id = model_id;
        }
        if let Some(global) = changes.uses_global_memory {
            profile.uses_global_memory = global;
        }
        if let Some(tools) = changes.tools {
            profile.tools = self.check_tools(tools)?;
        }
        if let Some(skills) = changes.skills {
            profile.skills = skills;
        }
        if let Some(servers) = changes.mcp_servers {
            profile.mcp_servers = servers;
        }
        self.save_profile(actor, &profile).await?;
        Ok(profile)
    }

    /// The profile's chats, which must be deleted before it.
    pub async fn profile_chats(&self, actor: &Actor, id: Uuid) -> Result<Vec<Uuid>> {
        let mut tx = begin(&self.pool, actor).await?;
        Ok(profiles::chats(&mut tx, owner(actor), id).await?)
    }

    /// Deletes a profile with its memory and settings. It must have no chats.
    pub async fn delete_profile(&self, actor: &Actor, id: Uuid) -> Result<()> {
        let mut tx = begin(&self.pool, actor).await?;
        let deleted = profiles::delete(&mut tx, owner(actor), id)
            .await
            .map_err(|e| {
                if e.is_foreign_key_violation() {
                    MemoryError::HasChats
                } else {
                    e.into()
                }
            })?;
        if !deleted {
            return Err(MemoryError::NotFound("profile"));
        }
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// The profile as a file, with its memories and documents if `content`.
    pub async fn export_profile(&self, actor: &Actor, id: Uuid, content: bool) -> Result<Value> {
        let profile = self.profile(actor, id).await?;
        let model = match profile.model_id {
            Some(id) => Some(self.models.model(actor, id).await?.name),
            None => None,
        };
        let core = self.core(actor, Some(id)).await?;
        let document = |kind: CoreKind| {
            let found = core.iter().find(|c| c.kind == kind.as_str());
            found.map_or(String::new(), |c| c.body.clone())
        };
        let mut tx = begin(&self.pool, actor).await?;
        let settings = profiles::settings(&mut tx, owner(actor), id).await?;
        let mut memories = Vec::new();
        if content {
            let all = store::list(&mut tx, owner(actor), Some(id), None, false, None, i64::MAX);
            // Oldest first, so that importing keeps the order.
            memories = all.await?.into_iter().rev().collect();
        }
        let exported = Exported {
            format: FORMAT.into(),
            name: profile.name,
            description: profile.description,
            model,
            uses_global_memory: profile.uses_global_memory,
            tools: profile.tools,
            skills: profile.skills,
            mcp_servers: profile.mcp_servers,
            soul: document(CoreKind::Soul),
            rules: document(CoreKind::Rules),
            settings: settings.into_iter().collect(),
            memories: memories
                .into_iter()
                .map(|m| ExportedMemory {
                    title: (m.kind == "document").then_some(m.title),
                    text: m.body,
                })
                .collect(),
        };
        Ok(serde_json::to_value(exported).expect("plain data"))
    }

    /// Creates a profile from a file. Nothing is created if any part of it
    /// is refused.
    pub async fn import_profile(
        &self,
        actor: &Actor,
        file: Value,
        name: Option<String>,
    ) -> Result<Imported> {
        let file: Exported = serde_json::from_value(file)
            .map_err(|e| MemoryError::Invalid(format!("this is not a profile: {e}")))?;
        if file.format != FORMAT {
            return Err(MemoryError::Invalid(format!("format must be {FORMAT}")));
        }
        let mut warnings = Vec::new();
        let mut model_id = None;
        if let Some(wanted) = &file.model {
            let all = self.models.models(actor).await?;
            model_id = all.iter().find(|m| m.name == *wanted).map(|m| m.id);
            if model_id.is_none() {
                warnings.push(format!(
                    "you have no model named {wanted}, so the default is used"
                ));
            }
        }
        let new = NewProfile {
            name: name.unwrap_or(file.name),
            description: file.description,
            model_id,
            uses_global_memory: file.uses_global_memory,
            tools: file.tools,
            skills: file.skills,
            mcp_servers: file.mcp_servers,
        };
        let profile = self.add_profile(actor, new).await?;
        let target = Target::profile(profile.id, profile.user_id);
        let fill = async {
            // Settings first: one of them limits core memory.
            for (key, value) in file.settings {
                // Not confirmed: a file must not change anything sensitive.
                self.settings
                    .set(actor, &target, &key, Some(value), false)
                    .await?;
            }
            for (kind, body) in [(CoreKind::Soul, file.soul), (CoreKind::Rules, file.rules)] {
                self.change_core(actor, Some(profile.id), kind, Author::User, |_| Ok(body))
                    .await?;
            }
            for m in file.memories {
                let new = NewMemory {
                    profile_id: Some(profile.id),
                    title: m.title,
                    body: m.text,
                    author: Author::User,
                    source_chat_id: None,
                };
                self.add(actor, new).await?;
            }
            Ok(())
        };
        if let Err(error) = fill.await {
            self.delete_profile(actor, profile.id).await?;
            return Err(error);
        }
        Ok(Imported { profile, warnings })
    }

    pub async fn duplicate_profile(
        &self,
        actor: &Actor,
        id: Uuid,
        name: String,
        content: bool,
    ) -> Result<Imported> {
        let model_id = self.profile(actor, id).await?.model_id;
        let file = self.export_profile(actor, id, content).await?;
        let mut copy = self.import_profile(actor, file, Some(name)).await?;
        // Two endpoints may offer models of the same name.
        let changes = ProfileChanges {
            model_id: Some(model_id),
            ..ProfileChanges::default()
        };
        copy.profile = self.change_profile(actor, copy.profile.id, changes).await?;
        Ok(copy)
    }
}
