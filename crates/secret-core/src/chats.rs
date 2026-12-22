//! What users do with chats.

use std::sync::Arc;

use secret_db::chats::{self, Chat, Hit, Message};
use secret_db::runs::{self, NewRun, Run};
use secret_db::{DbError, begin, lock};
use secret_files::View;
use secret_models::Role;
use secret_settings::keys;
use secret_types::Actor;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::cache::Loaded;
use crate::context::{path, title_from};
use crate::engine::Engine;
use crate::parts::{self, Part};
use crate::{CoreError, Result};

/// The longest message accepted, in characters.
const MAX_TEXT: usize = 400_000;

pub(crate) type Tx = secret_db::Transaction<'static, secret_db::Postgres>;

/// Makes repeating a request harmless: the second time, the first reply is
/// returned and nothing is done.
pub struct Idempotency {
    key: String,
    hash: Vec<u8>,
}

impl Idempotency {
    /// `request` must describe everything that was asked for.
    pub fn new(key: &str, request: &str) -> Result<Idempotency> {
        if key.is_empty() || key.len() > 200 || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(CoreError::Invalid(
                "Idempotency-Key must be 1 to 200 printable characters".into(),
            ));
        }
        Ok(Idempotency {
            key: key.to_owned(),
            hash: Sha256::digest(request.as_bytes()).to_vec(),
        })
    }
}

/// What a user says.
#[derive(Default, Clone)]
pub struct Say {
    pub text: String,
    /// Artifacts to go with it. `None` keeps those of a message that is
    /// edited.
    pub attachments: Option<Vec<Uuid>>,
}

impl From<&str> for Say {
    fn from(text: &str) -> Say {
        Say {
            text: text.into(),
            attachments: None,
        }
    }
}

impl From<&String> for Say {
    fn from(text: &String) -> Say {
        text.as_str().into()
    }
}

/// The same after checking it.
struct Said {
    text: String,
    files: Vec<Part>,
}

#[derive(Default)]
pub struct NewChat {
    pub title: Option<String>,
    pub model_id: Option<Uuid>,
    /// The first message. Without one, the chat starts empty.
    pub text: Option<String>,
    /// Artifacts to go with the first message.
    pub attachments: Vec<Uuid>,
    /// Cannot be changed later, so that one job's chats stay out of another's.
    pub profile_id: Option<Uuid>,
    /// Neither read nor write memory. Cannot be changed later.
    pub no_memory: bool,
}

#[derive(Default)]
pub struct ChatChanges {
    pub title: Option<String>,
    /// `Some(None)` returns to the default model.
    pub model_id: Option<Option<Uuid>>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
}

/// What a request set in motion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Started {
    pub chat_id: Uuid,
    pub user_message_id: Option<Uuid>,
    /// The answer, which is empty at first.
    pub message_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
}

pub struct ChatDetail {
    pub loaded: Arc<Loaded>,
    pub active_run: Option<Run>,
}

impl ChatDetail {
    pub fn chat(&self) -> &Chat {
        &self.loaded.chat
    }

    pub fn all_messages(&self) -> &[Message] {
        &self.loaded.messages
    }

    /// The branch being shown, oldest first.
    pub fn visible(&self) -> Vec<&Message> {
        path(&self.loaded.messages, self.loaded.chat.head_message_id)
    }

    /// All versions of a message, itself included, oldest first.
    pub fn versions(&self, message: &Message) -> Vec<Uuid> {
        let all = self.loaded.messages.iter();
        all.filter(|m| m.parent_id == message.parent_id && m.role == message.role)
            .map(|m| m.id)
            .collect()
    }
}

pub(crate) fn owner(actor: &Actor) -> Uuid {
    actor.user_id.expect("chats are only reached by users")
}

fn check_text(text: &str, may_be_empty: bool) -> Result<String> {
    let text = text.replace('\0', "");
    if text.trim().is_empty() && !may_be_empty {
        return Err(CoreError::Invalid("the message is empty".into()));
    }
    if text.chars().count() > MAX_TEXT {
        return Err(CoreError::Invalid(format!(
            "the message is longer than {MAX_TEXT} characters"
        )));
    }
    Ok(text)
}

fn title_of(said: &Said) -> &str {
    match said.files.first() {
        Some(Part::Attachment { name, .. }) if said.text.trim().is_empty() => name,
        _ => &said.text,
    }
}

fn check_title(title: &str) -> Result<String> {
    let title: String = title.trim().chars().filter(|c| !c.is_control()).collect();
    if title.is_empty() || title.chars().count() > 200 {
        return Err(CoreError::Invalid(
            "title must be 1 to 200 characters".into(),
        ));
    }
    Ok(title)
}

pub(crate) fn message(
    chat: &Chat,
    parent_id: Option<Uuid>,
    role: &str,
    text: &str,
    status: &str,
) -> Message {
    let parts = match text {
        "" => json!([]),
        text => json!([{ "type": "text", "text": text }]),
    };
    Message {
        id: Uuid::now_v7(),
        chat_id: chat.id,
        user_id: chat.user_id,
        parent_id,
        role: role.into(),
        status: status.into(),
        parts,
        body: text.into(),
        error: None,
        model: None,
        endpoint: None,
        prompt_tokens: None,
        completion_tokens: None,
        first_output_ms: None,
        duration_ms: None,
        output_ms: None,
        created_at: OffsetDateTime::now_utc(),
    }
}

pub(crate) async fn replay(
    tx: &mut Tx,
    user_id: Uuid,
    once: &Option<Idempotency>,
) -> Result<Option<Started>> {
    let Some(once) = once else { return Ok(None) };
    // Two identical requests at the same moment take turns here.
    lock(tx, &format!("idempotency:{user_id}:{}", once.key)).await?;
    match chats::idempotent_response(tx, user_id, &once.key).await? {
        None => Ok(None),
        Some((hash, _)) if hash != once.hash => Err(CoreError::KeyReused),
        Some((_, response)) => Ok(Some(
            serde_json::from_value(response).expect("stored by us"),
        )),
    }
}

impl Engine {
    /// Commits, and makes sure the run can be followed from its first moment.
    pub(crate) async fn commit(
        &self,
        mut tx: Tx,
        user_id: Uuid,
        once: Option<Idempotency>,
        started: &Started,
    ) -> Result<()> {
        if let Some(once) = once {
            let response = serde_json::to_value(started).expect("plain data");
            chats::save_idempotent_response(&mut tx, user_id, &once.key, &once.hash, &response)
                .await?;
        }
        if let Some(run_id) = started.run_id {
            self.add_live(run_id);
        }
        if let Err(error) = tx.commit().await {
            started.run_id.inspect(|id| self.remove_live(*id));
            return Err(DbError::from(error).into());
        }
        self.0.cache.invalidate(started.chat_id);
        self.wake();
        Ok(())
    }

    /// Models to try: the one asked for, the chat's, or the profile's, and
    /// then those for the chat role.
    pub(crate) async fn candidates(
        &self,
        actor: &Actor,
        asked: Option<Uuid>,
        chat: Option<Uuid>,
        profile: Option<Uuid>,
    ) -> Result<Vec<Uuid>> {
        if let Some(id) = asked {
            self.0.models.model(actor, id).await?; // Say so if it does not exist.
        }
        let mut chat = chat;
        if let (None, None, Some(id)) = (asked, chat, profile) {
            chat = self.0.memory.profile(actor, id).await?.model_id;
        }
        Ok(self
            .0
            .models
            .candidates(actor, Role::Chat, asked.or(chat))
            .await?)
    }

    /// Adds an answer below `parent` and queues the run that writes it.
    pub(crate) async fn queue_answer(
        &self,
        tx: &mut Tx,
        actor: &Actor,
        chat: &Chat,
        parent: Uuid,
        trigger: &str,
        candidates: &[Uuid],
    ) -> Result<(Uuid, Uuid)> {
        let answer = message(chat, Some(parent), "assistant", "", "queued");
        chats::insert_message(tx, &answer).await?;
        let run_id = Uuid::now_v7();
        let run = NewRun {
            id: run_id,
            chat_id: chat.id,
            user_id: chat.user_id,
            message_id: answer.id,
            trigger,
            candidates,
            permissions: &actor.permissions.names(),
        };
        runs::insert(tx, run).await.map_err(|e| {
            if e.is_unique_violation() {
                CoreError::Busy
            } else {
                e.into()
            }
        })?;
        chats::set_head(tx, chat.id, answer.id).await?;
        Ok((answer.id, run_id))
    }

    /// `keep` are the attachments to use if none are given.
    async fn check(
        &self,
        actor: &Actor,
        profile_id: Option<Uuid>,
        new: Say,
        keep: Vec<Part>,
    ) -> Result<Said> {
        const MOST: usize = 20;
        let files = match new.attachments {
            None => keep,
            Some(ids) if ids.len() > MOST => {
                let message = format!("a message can have {MOST} attachments");
                return Err(CoreError::Invalid(message));
            }
            Some(ids) => {
                // Only files that the chat's tools can read.
                let space = self.0.memory.space(actor, profile_id).await?;
                let view = View {
                    profile_id: space.profile_id,
                    global: space.global,
                };
                let mut files = Vec::new();
                for id in ids {
                    let file = self.files().get(actor, Some(view), id).await;
                    let file = file.map_err(|e| CoreError::Invalid(e.to_string()))?;
                    files.push(Part::Attachment {
                        id: file.id,
                        version: file.version,
                        name: file.name,
                        media_type: file.media_type,
                    });
                }
                files
            }
        };
        let text = check_text(&new.text, !files.is_empty())?;
        Ok(Said { text, files })
    }

    /// Adds a user's message below `parent`, and an answer to it.
    async fn say(
        &self,
        tx: &mut Tx,
        actor: &Actor,
        chat: &Chat,
        parent: Option<Uuid>,
        new: &Said,
        candidates: &[Uuid],
    ) -> Result<Started> {
        let mut said = message(chat, parent, "user", &new.text, "complete");
        let parts = said.parts.as_array_mut().expect("made as a list");
        parts.extend(new.files.iter().map(|f| json!(f)));
        chats::insert_message(tx, &said).await?;
        let (message_id, run_id) = self
            .queue_answer(tx, actor, chat, said.id, "user", candidates)
            .await?;
        Ok(Started {
            chat_id: chat.id,
            user_message_id: Some(said.id),
            message_id: Some(message_id),
            run_id: Some(run_id),
        })
    }

    pub async fn create_chat(
        &self,
        actor: &Actor,
        new: NewChat,
        once: Option<Idempotency>,
    ) -> Result<Started> {
        let user_id = owner(actor);
        let mut said = None;
        if new.text.is_some() || !new.attachments.is_empty() {
            let say = Say {
                text: new.text.unwrap_or_default(),
                attachments: Some(new.attachments),
            };
            said = Some(self.check(actor, new.profile_id, say, Vec::new()).await?);
        }
        let title = new.title.as_deref().map(check_title).transpose()?;
        if let Some(id) = new.profile_id {
            self.0.memory.profile(actor, id).await?;
        }
        let mut candidates = Vec::new();
        if said.is_some() {
            candidates = self
                .candidates(actor, new.model_id, None, new.profile_id)
                .await?;
        } else if let Some(id) = new.model_id {
            self.0.models.model(actor, id).await?;
        }
        let now = OffsetDateTime::now_utc();
        let chat = Chat {
            id: Uuid::now_v7(),
            user_id,
            title_is_custom: title.is_some(),
            title: title.unwrap_or_else(|| title_from(said.as_ref().map_or("", title_of))),
            model_id: new.model_id,
            head_message_id: None,
            branched_from: None,
            profile_id: new.profile_id,
            memory: !new.no_memory,
            pinned: false,
            archived: false,
            created_at: now,
            updated_at: now,
        };
        let mut tx = begin(&self.0.pool, actor).await?;
        if let Some(earlier) = replay(&mut tx, user_id, &once).await? {
            return Ok(earlier);
        }
        chats::insert(&mut tx, &chat).await?;
        let started = match said {
            Some(said) => {
                self.say(&mut tx, actor, &chat, None, &said, &candidates)
                    .await?
            }
            None => Started {
                chat_id: chat.id,
                user_message_id: None,
                message_id: None,
                run_id: None,
            },
        };
        self.commit(tx, user_id, once, &started).await?;
        Ok(started)
    }

    async fn chat(&self, actor: &Actor, id: Uuid) -> Result<Chat> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let chat = chats::get(&mut tx, owner(actor), id).await?;
        chat.ok_or(CoreError::NotFound("chat"))
    }

    async fn chat_message(&self, actor: &Actor, id: Uuid) -> Result<(Chat, Message)> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let message = chats::message(&mut tx, owner(actor), id).await?;
        let message = message.ok_or(CoreError::NotFound("message"))?;
        let chat = chats::get(&mut tx, owner(actor), message.chat_id).await?;
        Ok((chat.ok_or(CoreError::NotFound("chat"))?, message))
    }

    /// Adds a message at the end of the visible branch.
    pub async fn send_message(
        &self,
        actor: &Actor,
        chat_id: Uuid,
        say: impl Into<Say>,
        model_id: Option<Uuid>,
        once: Option<Idempotency>,
    ) -> Result<Started> {
        let chat = self.chat(actor, chat_id).await?;
        let said = self
            .check(actor, chat.profile_id, say.into(), Vec::new())
            .await?;
        let candidates = self
            .candidates(actor, model_id, chat.model_id, chat.profile_id)
            .await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        if let Some(earlier) = replay(&mut tx, chat.user_id, &once).await? {
            return Ok(earlier);
        }
        // Read again, locked: the branch must not move while it is extended.
        let mut chat = chats::get_for_update(&mut tx, chat.user_id, chat_id)
            .await?
            .ok_or(CoreError::NotFound("chat"))?;
        if chat.head_message_id.is_none() && !chat.title_is_custom {
            chat.title = title_from(title_of(&said));
            chats::set_automatic_title(&mut tx, chat.id, &chat.title).await?;
        }
        let started = self
            .say(
                &mut tx,
                actor,
                &chat,
                chat.head_message_id,
                &said,
                &candidates,
            )
            .await?;
        self.commit(tx, chat.user_id, once, &started).await?;
        Ok(started)
    }

    /// Asks again with different words. The old message and its answers stay
    /// available as another version.
    pub async fn edit_message(
        &self,
        actor: &Actor,
        message_id: Uuid,
        say: impl Into<Say>,
        model_id: Option<Uuid>,
        once: Option<Idempotency>,
    ) -> Result<Started> {
        let (chat, old) = self.chat_message(actor, message_id).await?;
        let mut old_parts = parts::parse(&old.parts);
        let notices = parts::notices(&old_parts);
        if old.role != "user" || !notices.is_empty() {
            return Err(CoreError::Invalid(
                "only your own messages can be edited".into(),
            ));
        }
        old_parts.retain(|p| matches!(p, Part::Attachment { .. }));
        let said = self
            .check(actor, chat.profile_id, say.into(), old_parts)
            .await?;
        let candidates = self
            .candidates(actor, model_id, chat.model_id, chat.profile_id)
            .await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        if let Some(earlier) = replay(&mut tx, chat.user_id, &once).await? {
            return Ok(earlier);
        }
        let started = self
            .say(&mut tx, actor, &chat, old.parent_id, &said, &candidates)
            .await?;
        self.commit(tx, chat.user_id, once, &started).await?;
        Ok(started)
    }

    /// Writes another answer. Give either the answer or the question.
    pub async fn regenerate(
        &self,
        actor: &Actor,
        message_id: Uuid,
        model_id: Option<Uuid>,
        once: Option<Idempotency>,
    ) -> Result<Started> {
        let (chat, message) = self.chat_message(actor, message_id).await?;
        let question = match message.role.as_str() {
            "user" => message.id,
            _ => message.parent_id.expect("an answer has a question"),
        };
        let candidates = self
            .candidates(actor, model_id, chat.model_id, chat.profile_id)
            .await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        if let Some(earlier) = replay(&mut tx, chat.user_id, &once).await? {
            return Ok(earlier);
        }
        let (message_id, run_id) = self
            .queue_answer(&mut tx, actor, &chat, question, "user", &candidates)
            .await?;
        let started = Started {
            chat_id: chat.id,
            user_message_id: None,
            message_id: Some(message_id),
            run_id: Some(run_id),
        };
        self.commit(tx, chat.user_id, once, &started).await?;
        Ok(started)
    }

    /// Copies a chat up to and including a message into a new chat.
    pub async fn branch(
        &self,
        actor: &Actor,
        message_id: Uuid,
        once: Option<Idempotency>,
    ) -> Result<Started> {
        let (old, _) = self.chat_message(actor, message_id).await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        if let Some(earlier) = replay(&mut tx, old.user_id, &once).await? {
            return Ok(earlier);
        }
        let messages = chats::messages(&mut tx, old.user_id, old.id).await?;
        let summaries = chats::summaries(&mut tx, old.user_id, old.id).await?;
        let copied = path(&messages, Some(message_id));
        if copied.iter().any(|m| m.is_unfinished()) {
            return Err(CoreError::Busy);
        }
        let mut chat = Chat {
            id: Uuid::now_v7(),
            branched_from: Some(old.id),
            head_message_id: None,
            pinned: false,
            archived: false,
            ..old
        };
        chats::insert(&mut tx, &chat).await?;
        for m in copied {
            let copy = Message {
                id: Uuid::now_v7(),
                chat_id: chat.id,
                parent_id: chat.head_message_id,
                ..m.clone()
            };
            chats::insert_message(&mut tx, &copy).await?;
            if let Some((_, text)) = summaries.iter().find(|(id, _)| *id == m.id) {
                chats::insert_summary(&mut tx, chat.user_id, chat.id, copy.id, text).await?;
            }
            chat.head_message_id = Some(copy.id);
        }
        chats::set_head(
            &mut tx,
            chat.id,
            chat.head_message_id.expect("at least one message"),
        )
        .await?;
        let started = Started {
            chat_id: chat.id,
            user_message_id: None,
            message_id: None,
            run_id: None,
        };
        self.commit(tx, chat.user_id, once, &started).await?;
        Ok(started)
    }

    /// Shows the branch that `message_id` is on, down to its newest message.
    pub async fn show_version(&self, actor: &Actor, chat_id: Uuid, message_id: Uuid) -> Result<()> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let chat = chats::get_for_update(&mut tx, owner(actor), chat_id).await?;
        let chat = chat.ok_or(CoreError::NotFound("chat"))?;
        let messages = chats::messages(&mut tx, chat.user_id, chat_id).await?;
        let found = messages.iter().find(|m| m.id == message_id);
        let mut head = found.ok_or(CoreError::NotFound("message"))?.id;
        while let Some(child) = messages.iter().rev().find(|m| m.parent_id == Some(head)) {
            head = child.id;
        }
        chats::set_head(&mut tx, chat_id, head).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.0.cache.invalidate(chat_id);
        Ok(())
    }

    pub async fn update_chat(&self, actor: &Actor, id: Uuid, changes: ChatChanges) -> Result<Chat> {
        if let Some(Some(model)) = changes.model_id {
            self.0.models.model(actor, model).await?;
        }
        let mut tx = begin(&self.0.pool, actor).await?;
        let chat = chats::get_for_update(&mut tx, owner(actor), id).await?;
        let mut chat = chat.ok_or(CoreError::NotFound("chat"))?;
        if let Some(title) = changes.title {
            chat.title = check_title(&title)?;
            chat.title_is_custom = true;
        }
        chat.model_id = changes.model_id.unwrap_or(chat.model_id);
        chat.pinned = changes.pinned.unwrap_or(chat.pinned);
        chat.archived = changes.archived.unwrap_or(chat.archived);
        chats::update(&mut tx, &chat).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.0.cache.invalidate(id);
        Ok(chat)
    }

    /// Deletes a chat for good, stopping its answer if one is being written.
    pub async fn delete_chat(&self, actor: &Actor, id: Uuid) -> Result<()> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let active = runs::active(&mut tx, id).await?;
        if !chats::delete(&mut tx, owner(actor), id).await? {
            return Err(CoreError::NotFound("chat"));
        }
        tx.commit().await.map_err(DbError::from)?;
        self.0.cache.invalidate(id);
        self.commands().stop_chat(id);
        if let Some(run) = active {
            // Its executor, if any, sees this as an order to stop.
            self.remove_live(run.id);
            self.wake();
        }
        Ok(())
    }

    /// Deletes a profile, its memory, and its settings. With `chats`, also
    /// its chats; otherwise it must have none.
    pub async fn delete_profile(&self, actor: &Actor, id: Uuid, chats: bool) -> Result<()> {
        if chats {
            for chat in self.0.memory.profile_chats(actor, id).await? {
                match self.delete_chat(actor, chat).await {
                    Ok(()) | Err(CoreError::NotFound(_)) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(self.0.memory.delete_profile(actor, id).await?)
    }

    pub async fn chats(
        &self,
        actor: &Actor,
        archived: bool,
        pinned: Option<bool>,
        profile_id: Option<Uuid>,
        before: Option<(OffsetDateTime, Uuid)>,
        limit: i64,
    ) -> Result<Vec<Chat>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(chats::list(
            &mut tx,
            owner(actor),
            archived,
            pinned,
            profile_id,
            before,
            limit,
        )
        .await?)
    }

    pub async fn chat_detail(&self, actor: &Actor, id: Uuid) -> Result<ChatDetail> {
        let user_id = owner(actor);
        let limit = self.0.settings.system(keys::CACHED_CHATS).await?;
        let limit = limit.as_u64().expect("validated as an integer") as usize;
        let mut tx = begin(&self.0.pool, actor).await?;
        // Before the messages, so that an answer which ends in between is
        // shown as still active rather than as finished but empty.
        let active_run = runs::active(&mut tx, id).await?;
        let epoch = match self.0.cache.get(user_id, id) {
            // Without an active run, an unfinished message means that the
            // run has just ended and the cache is about to be told.
            Ok(loaded) if active_run.is_some() || !loaded.is_unfinished() => {
                return Ok(ChatDetail { loaded, active_run });
            }
            Ok(_) => None,
            Err(epoch) => Some(epoch),
        };
        let chat = chats::get(&mut tx, user_id, id).await?;
        let loaded = Arc::new(Loaded {
            chat: chat.ok_or(CoreError::NotFound("chat"))?,
            messages: chats::messages(&mut tx, user_id, id).await?,
        });
        if let Some(epoch) = epoch {
            self.0.cache.put(epoch, limit, loaded.clone());
        }
        Ok(ChatDetail { loaded, active_run })
    }

    pub async fn search_chats(&self, actor: &Actor, query: &str, limit: i64) -> Result<Vec<Hit>> {
        let query = query.replace('\0', "");
        if query.trim().is_empty() || query.chars().count() > 500 {
            return Err(CoreError::Invalid("q must be 1 to 500 characters".into()));
        }
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(chats::search(&mut tx, owner(actor), &query, limit).await?)
    }
}
