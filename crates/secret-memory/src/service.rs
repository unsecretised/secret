//! Keeping facts, documents, and core memory.

use secret_db::memories::{self as store, Memory};
use secret_db::profiles::{self, Core};
use secret_db::{DbError, PgConnection, PgPool, begin, lock};
use secret_models::ModelService;
use secret_settings::{Context, SettingsService, keys};
use secret_types::Actor;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::text::{estimate_tokens, pieces};
use crate::{MemoryError, Result};

const MAX_FACT: usize = 4000;
const MAX_DOCUMENT: usize = 5_000_000;

/// Who wrote something down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Author {
    User,
    Agent,
}

impl Author {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Author::User => "user",
            Author::Agent => "agent",
        }
    }
}

/// The two documents of core memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreKind {
    /// `SOUL.md`: the assistant's personality.
    Soul,
    /// The user's rules and preferences.
    Rules,
}

impl CoreKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CoreKind::Soul => "soul",
            CoreKind::Rules => "rules",
        }
    }

    pub fn parse(s: &str) -> Option<CoreKind> {
        [CoreKind::Soul, CoreKind::Rules]
            .into_iter()
            .find(|k| k.as_str() == s)
    }
}

/// The memory that one chat can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub profile_id: Option<Uuid>,
    /// Also what belongs to no profile.
    pub global: bool,
}

impl Space {
    fn contains(&self, m: &Memory) -> bool {
        m.profile_id == self.profile_id || (self.global && m.profile_id.is_none())
    }
}

pub struct NewMemory {
    pub profile_id: Option<Uuid>,
    /// Makes it a document.
    pub title: Option<String>,
    pub body: String,
    pub author: Author,
    pub source_chat_id: Option<Uuid>,
}

/// Core memory as it goes into a prompt.
#[derive(Debug, Default)]
pub struct PromptCore {
    pub soul: Option<String>,
    /// Global rules first, so that the profile's have the last word.
    pub rules: Vec<String>,
    pub ids: Vec<Uuid>,
}

#[derive(Clone)]
pub struct MemoryService {
    pub(crate) pool: PgPool,
    pub(crate) settings: SettingsService,
    pub(crate) models: ModelService,
    /// Every tool that exists, for checking profiles.
    pub(crate) tools: Vec<&'static str>,
}

pub(crate) fn owner(actor: &Actor) -> Uuid {
    actor.user_id.expect("memory is only reached by users")
}

fn check_body(body: &str, limit: usize) -> Result<String> {
    let body = body.replace('\0', "").trim().to_owned();
    if body.is_empty() || body.chars().count() > limit {
        return Err(MemoryError::Invalid(format!(
            "text must be 1 to {limit} characters"
        )));
    }
    Ok(body)
}

fn check_title(title: &str) -> Result<String> {
    let title: String = title.trim().chars().filter(|c| !c.is_control()).collect();
    if title.is_empty() || title.chars().count() > 300 {
        return Err(MemoryError::Invalid(
            "title must be 1 to 300 characters".into(),
        ));
    }
    Ok(title)
}

async fn set_chunks(tx: &mut PgConnection, m: &Memory) -> Result<()> {
    Ok(store::set_chunks(tx, m.id, &pieces(&m.title, &m.body)).await?)
}

impl MemoryService {
    pub fn new(
        pool: PgPool,
        settings: SettingsService,
        models: ModelService,
        tools: Vec<&'static str>,
    ) -> MemoryService {
        MemoryService {
            pool,
            settings,
            models,
            tools,
        }
    }

    /// What a chat with this profile can see.
    pub async fn space(&self, actor: &Actor, profile_id: Option<Uuid>) -> Result<Space> {
        let global = match profile_id {
            None => true,
            Some(id) => self.profile(actor, id).await?.uses_global_memory,
        };
        Ok(Space { profile_id, global })
    }

    // ---- Facts and documents ----

    pub async fn add(&self, actor: &Actor, new: NewMemory) -> Result<Memory> {
        if let Some(id) = new.profile_id {
            self.profile(actor, id).await?;
        }
        let mut tx = begin(&self.pool, actor).await?;
        let memory = self.insert(&mut tx, actor, new).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok(memory)
    }

    async fn insert(&self, tx: &mut PgConnection, actor: &Actor, new: NewMemory) -> Result<Memory> {
        let limit = if new.title.is_some() {
            MAX_DOCUMENT
        } else {
            MAX_FACT
        };
        let now = OffsetDateTime::now_utc();
        let memory = Memory {
            id: Uuid::now_v7(),
            user_id: owner(actor),
            profile_id: new.profile_id,
            kind: if new.title.is_some() {
                "document"
            } else {
                "fact"
            }
            .into(),
            title: new
                .title
                .as_deref()
                .map(check_title)
                .transpose()?
                .unwrap_or_default(),
            body: check_body(&new.body, limit)?,
            author: new.author.as_str().into(),
            source_chat_id: new.source_chat_id,
            created_at: now,
            updated_at: now,
            last_used_at: None,
            retired_at: None,
            replaced_by: None,
        };
        store::insert(tx, &memory).await?;
        set_chunks(tx, &memory).await?;
        Ok(memory)
    }

    async fn find(&self, tx: &mut PgConnection, actor: &Actor, id: Uuid) -> Result<Memory> {
        let found = store::get(tx, owner(actor), id).await?;
        found.ok_or(MemoryError::NotFound("memory"))
    }

    pub async fn memory(&self, actor: &Actor, id: Uuid) -> Result<Memory> {
        let mut tx = begin(&self.pool, actor).await?;
        self.find(&mut tx, actor, id).await
    }

    /// Like [`MemoryService::memory`], but only what a chat can see. The
    /// assistant must not reach from one profile into another.
    pub async fn visible(&self, actor: &Actor, space: Space, id: Uuid) -> Result<Memory> {
        let memory = self.memory(actor, id).await?;
        if space.contains(&memory) && memory.retired_at.is_none() {
            Ok(memory)
        } else {
            Err(MemoryError::NotFound("memory"))
        }
    }

    pub async fn memories(
        &self,
        actor: &Actor,
        profile_id: Option<Uuid>,
        kind: Option<&str>,
        retired: bool,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Memory>> {
        let mut tx = begin(&self.pool, actor).await?;
        let user_id = owner(actor);
        Ok(store::list(&mut tx, user_id, profile_id, kind, retired, before, limit).await?)
    }

    /// Corrects a memory in place. For the user, who can see what they change.
    pub async fn edit(
        &self,
        actor: &Actor,
        id: Uuid,
        title: Option<String>,
        body: Option<String>,
    ) -> Result<Memory> {
        let mut tx = begin(&self.pool, actor).await?;
        let mut memory = self.find(&mut tx, actor, id).await?;
        let is_document = memory.kind == "document";
        if let Some(title) = title {
            if !is_document {
                return Err(MemoryError::Invalid("only documents have a title".into()));
            }
            memory.title = check_title(&title)?;
        }
        if let Some(body) = body {
            memory.body = check_body(&body, if is_document { MAX_DOCUMENT } else { MAX_FACT })?;
        }
        store::set_text(&mut tx, id, &memory.title, &memory.body).await?;
        if memory.retired_at.is_none() {
            set_chunks(&mut tx, &memory).await?;
        }
        tx.commit().await.map_err(DbError::from)?;
        self.memory(actor, id).await
    }

    /// Replaces a memory with a new one. The old one is kept, marked as
    /// superseded, so that a mistake can be undone.
    pub async fn supersede(
        &self,
        actor: &Actor,
        id: Uuid,
        title: Option<String>,
        body: String,
        author: Author,
        source_chat_id: Option<Uuid>,
    ) -> Result<Memory> {
        let mut tx = begin(&self.pool, actor).await?;
        let old = self.find(&mut tx, actor, id).await?;
        if old.retired_at.is_some() {
            return Err(MemoryError::Invalid(
                "this memory was already replaced or removed".into(),
            ));
        }
        let title = match old.kind.as_str() {
            "document" => Some(title.unwrap_or(old.title)),
            _ => None,
        };
        let new = NewMemory {
            profile_id: old.profile_id,
            title,
            body,
            author,
            source_chat_id,
        };
        let new = self.insert(&mut tx, actor, new).await?;
        store::retire(&mut tx, id, Some(new.id)).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok(new)
    }

    /// Stops recalling a memory, but keeps it.
    pub async fn retire(&self, actor: &Actor, id: Uuid) -> Result<()> {
        let mut tx = begin(&self.pool, actor).await?;
        let memory = self.find(&mut tx, actor, id).await?;
        if memory.retired_at.is_none() {
            store::retire(&mut tx, id, None).await?;
        }
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    pub async fn restore(&self, actor: &Actor, id: Uuid) -> Result<Memory> {
        let mut tx = begin(&self.pool, actor).await?;
        let memory = self.find(&mut tx, actor, id).await?;
        store::restore(&mut tx, id).await?;
        set_chunks(&mut tx, &memory).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.memory(actor, id).await
    }

    /// Deletes a memory for good, with everything made from it.
    pub async fn delete(&self, actor: &Actor, id: Uuid) -> Result<()> {
        let mut tx = begin(&self.pool, actor).await?;
        if !store::delete(&mut tx, owner(actor), id).await? {
            return Err(MemoryError::NotFound("memory"));
        }
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    // ---- Core memory ----

    /// The current core memory of exactly this profile, or the global one.
    pub async fn core(&self, actor: &Actor, profile_id: Option<Uuid>) -> Result<Vec<Core>> {
        if let Some(id) = profile_id {
            self.profile(actor, id).await?;
        }
        let mut tx = begin(&self.pool, actor).await?;
        Ok(profiles::core(&mut tx, owner(actor), profile_id).await?)
    }

    pub async fn core_history(
        &self,
        actor: &Actor,
        profile_id: Option<Uuid>,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Core>> {
        let mut tx = begin(&self.pool, actor).await?;
        Ok(profiles::core_history(&mut tx, owner(actor), profile_id, before, limit).await?)
    }

    /// Changes one document through `change`, which gets the current text.
    pub async fn change_core(
        &self,
        actor: &Actor,
        profile_id: Option<Uuid>,
        kind: CoreKind,
        author: Author,
        change: impl FnOnce(&str) -> Result<String>,
    ) -> Result<()> {
        let user_id = owner(actor);
        if let Some(id) = profile_id {
            self.profile(actor, id).await?;
        }
        let ctx = Context {
            user: Some(user_id),
            profile: profile_id,
            chat: None,
        };
        let limit = self
            .settings
            .get(actor, &ctx, keys::CORE_LIMIT)
            .await?
            .value;
        let limit = limit.as_u64().expect("validated as an integer") as usize;
        let mut tx = begin(&self.pool, actor).await?;
        // Two changes at once must not undo each other or pass the limit.
        lock(&mut tx, &format!("core:{user_id}")).await?;
        let current = profiles::core(&mut tx, user_id, profile_id).await?;
        let text = |kind: CoreKind| {
            let found = current.iter().find(|c| c.kind == kind.as_str());
            found.map_or("", |c| c.body.as_str())
        };
        let body = change(text(kind))?.replace('\0', "").trim().to_owned();
        if body == text(kind) {
            return Ok(());
        }
        let other = match kind {
            CoreKind::Soul => CoreKind::Rules,
            CoreKind::Rules => CoreKind::Soul,
        };
        let used = estimate_tokens(&body) + estimate_tokens(text(other));
        // Shortening is always allowed, in case the limit was lowered.
        if used > limit && body.len() >= text(kind).len() {
            return Err(MemoryError::CoreTooLong { used, limit });
        }
        profiles::add_core(
            &mut tx,
            user_id,
            profile_id,
            kind.as_str(),
            &body,
            author.as_str(),
        )
        .await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// What goes into every prompt in this space.
    pub async fn prompt_core(&self, actor: &Actor, space: Space) -> Result<PromptCore> {
        let mut tx = begin(&self.pool, actor).await?;
        let mut levels = Vec::new();
        if space.global {
            levels.push(None);
        }
        if space.profile_id.is_some() {
            levels.push(space.profile_id);
        }
        let mut core = PromptCore::default();
        let mut soul_id = None;
        for level in levels {
            for document in profiles::core(&mut tx, owner(actor), level).await? {
                if document.body.is_empty() {
                    continue;
                }
                if document.kind == "soul" {
                    // A profile's personality replaces the global one.
                    core.soul = Some(document.body);
                    soul_id = Some(document.id);
                } else {
                    core.rules.push(document.body);
                    core.ids.push(document.id);
                }
            }
        }
        core.ids.extend(soul_id);
        Ok(core)
    }

    // ---- What answers used ----

    pub async fn record_uses(
        &self,
        actor: &Actor,
        message_id: Uuid,
        core: &[Uuid],
        memories: &[Uuid],
        messages: &[Uuid],
    ) -> Result<()> {
        let mut tx = begin(&self.pool, actor).await?;
        store::add_uses(&mut tx, owner(actor), message_id, core, memories, messages).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    pub async fn uses(&self, actor: &Actor, message_id: Uuid) -> Result<Vec<store::Use>> {
        let mut tx = begin(&self.pool, actor).await?;
        Ok(store::uses(&mut tx, owner(actor), message_id).await?)
    }
}
