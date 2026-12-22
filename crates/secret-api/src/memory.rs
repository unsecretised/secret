//! What the assistant remembers. Everywhere, leaving out `profile_id` means
//! global memory, which belongs to no profile.

use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use secret_db::memories::{Hit, Memory, Use};
use secret_db::profiles::Core;
use secret_memory::{Author, CoreKind, NewMemory, Search, estimate_tokens};
use secret_settings::{Context, keys};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};
use crate::settings::page_limit;

/// In bytes. Documents may have 5 million characters.
pub const MAX_UPLOAD: usize = 32 << 20;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_core_memory))
        .routes(routes!(set_core_memory))
        .routes(routes!(list_core_memory_versions))
        .routes(routes!(list_memories, add_memory))
        .routes(routes!(search_memories))
        .routes(routes!(get_memory_index))
        .routes(routes!(get_memory, change_memory, delete_memory))
        .routes(routes!(restore_memory))
        .routes(routes!(list_message_memories))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
}

// ---- Core memory ----

#[derive(Deserialize, IntoParams)]
pub struct ProfileQuery {
    /// Leave out for global memory.
    profile_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct CoreMemoryView {
    /// `SOUL.md`, the assistant's personality. A profile's replaces the
    /// global one. Empty uses the one below it, or a built-in one.
    soul: String,
    /// Rules and preferences. A profile's are added to the global ones.
    rules: String,
    /// Roughly.
    tokens: usize,
    token_limit: i64,
}

/// What is part of every prompt.
#[utoipa::path(get, path = "/v1/core-memory", tag = "memory", params(ProfileQuery), responses(
    (status = 200, body = CoreMemoryView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_core_memory(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ProfileQuery>,
) -> Result<Json<CoreMemoryView>, ApiError> {
    let memory = state.engine.memory();
    let core = memory.core(&user.actor, query.profile_id).await?;
    let ctx = Context {
        user: Some(user.id),
        profile: query.profile_id,
        chat: None,
    };
    let limit = state
        .settings
        .get(&user.actor, &ctx, keys::CORE_LIMIT)
        .await?;
    let text = |kind: CoreKind| {
        let found = core.iter().find(|c| c.kind == kind.as_str());
        found.map_or(String::new(), |c| c.body.clone())
    };
    let (soul, rules) = (text(CoreKind::Soul), text(CoreKind::Rules));
    Ok(Json(CoreMemoryView {
        tokens: estimate_tokens(&soul) + estimate_tokens(&rules),
        token_limit: limit.value.as_i64().expect("validated as an integer"),
        soul,
        rules,
    }))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CoreMemoryBody {
    text: String,
}

/// Replace `soul` or `rules`. Applies from the next message.
#[utoipa::path(put, path = "/v1/core-memory/{kind}", tag = "memory",
    params(("kind" = String, Path, description = "`soul` or `rules`"), ProfileQuery), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody, description = "Over the token limit")))]
async fn set_core_memory(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(kind): Path<String>,
    Query(query): Query<ProfileQuery>,
    Json(body): Json<CoreMemoryBody>,
) -> Result<StatusCode, ApiError> {
    let kind = CoreKind::parse(&kind).ok_or_else(|| {
        let message = "core memory consists of soul and rules";
        ApiError::new(StatusCode::NOT_FOUND, "not_found", message)
    })?;
    let memory = state.engine.memory();
    let change = |_: &str| Ok(body.text);
    memory
        .change_core(&user.actor, query.profile_id, kind, Author::User, change)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, IntoParams)]
pub struct VersionsQuery {
    /// Leave out for global memory.
    profile_id: Option<Uuid>,
    /// `next_cursor` from the previous page.
    cursor: Option<Uuid>,
    /// From 1 to 200. Defaults to the `api.default_page_size` setting.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct CoreMemoryVersion {
    id: Uuid,
    /// `soul` or `rules`.
    kind: String,
    text: String,
    /// `user` or `agent`.
    author: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<Core> for CoreMemoryVersion {
    fn from(c: Core) -> Self {
        CoreMemoryVersion {
            id: c.id,
            kind: c.kind,
            text: c.body,
            author: c.author,
            created_at: c.created_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct CoreMemoryVersions {
    items: Vec<CoreMemoryVersion>,
    /// Null on the last page.
    next_cursor: Option<Uuid>,
}

/// Every version of `soul` and `rules`, newest first. To go back to one, set
/// its text again.
#[utoipa::path(get, path = "/v1/core-memory/versions", tag = "memory", params(VersionsQuery), responses(
    (status = 200, body = CoreMemoryVersions), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn list_core_memory_versions(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<VersionsQuery>,
) -> Result<Json<CoreMemoryVersions>, ApiError> {
    let limit = page_limit(&state, &user, query.limit).await?;
    let memory = state.engine.memory();
    // One extra row shows whether another page exists.
    let mut rows = memory
        .core_history(&user.actor, query.profile_id, query.cursor, limit + 1)
        .await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    Ok(Json(CoreMemoryVersions {
        next_cursor: rows.last().filter(|_| more).map(|c| c.id),
        items: rows.into_iter().map(Into::into).collect(),
    }))
}

// ---- Facts and documents ----

#[derive(Serialize, ToSchema)]
pub struct MemoryView {
    id: Uuid,
    /// Null if it is global.
    profile_id: Option<Uuid>,
    /// `fact` or `document`.
    kind: String,
    /// Null for facts.
    title: Option<String>,
    /// In lists, documents are cut after 500 characters.
    text: String,
    /// Characters in the whole text.
    characters: usize,
    /// Who saved it: `user` or `agent`.
    author: String,
    /// The chat it was saved from, if it still exists.
    source_chat_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
    /// When it last informed an answer.
    #[serde(with = "time::serde::rfc3339::option")]
    last_used_at: Option<OffsetDateTime>,
    /// Set if it is no longer recalled, because it was replaced or forgotten.
    #[serde(with = "time::serde::rfc3339::option")]
    retired_at: Option<OffsetDateTime>,
    /// What superseded it.
    replaced_by: Option<Uuid>,
}

fn memory_view(m: Memory, whole: bool) -> MemoryView {
    let characters = m.body.chars().count();
    let text = if whole || characters <= 500 {
        m.body
    } else {
        m.body.chars().take(500).collect()
    };
    MemoryView {
        id: m.id,
        profile_id: m.profile_id,
        title: (m.kind == "document").then_some(m.title),
        kind: m.kind,
        text,
        characters,
        author: m.author,
        source_chat_id: m.source_chat_id,
        created_at: m.created_at,
        updated_at: m.updated_at,
        last_used_at: m.last_used_at,
        retired_at: m.retired_at,
        replaced_by: m.replaced_by,
    }
}

#[derive(Deserialize, IntoParams)]
pub struct MemoryQuery {
    /// Leave out for global memory.
    profile_id: Option<Uuid>,
    /// `fact` or `document`. Leave out for both.
    kind: Option<String>,
    /// Only those that were replaced or forgotten.
    #[serde(default)]
    retired: bool,
    /// `next_cursor` from the previous page.
    cursor: Option<Uuid>,
    /// From 1 to 200. Defaults to the `api.default_page_size` setting.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct MemoryList {
    items: Vec<MemoryView>,
    /// Null on the last page.
    next_cursor: Option<Uuid>,
}

/// Facts and documents of one profile, or global ones, newest first.
#[utoipa::path(get, path = "/v1/memories", tag = "memory", params(MemoryQuery), responses(
    (status = 200, body = MemoryList), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn list_memories(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<MemoryQuery>,
) -> Result<Json<MemoryList>, ApiError> {
    let kind = query.kind.as_deref();
    if kind.is_some_and(|k| k != "fact" && k != "document") {
        return Err(ApiError::invalid("kind must be fact or document"));
    }
    let limit = page_limit(&state, &user, query.limit).await?;
    let memory = state.engine.memory();
    let (profile, before) = (query.profile_id, query.cursor);
    let mut rows = memory
        .memories(&user.actor, profile, kind, query.retired, before, limit + 1)
        .await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    Ok(Json(MemoryList {
        next_cursor: rows.last().filter(|_| more).map(|m| m.id),
        items: rows.into_iter().map(|m| memory_view(m, false)).collect(),
    }))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewMemoryBody {
    /// Up to 4000 characters, or 5 million for a document.
    text: String,
    /// Makes it a document of the knowledge base.
    title: Option<String>,
    /// Leave out for global memory.
    profile_id: Option<Uuid>,
    /// An older memory that this one supersedes. The new one takes over its
    /// kind and profile.
    replaces: Option<Uuid>,
}

/// Save a fact or document. It can be found by its words at once, and by its
/// meaning soon after.
#[utoipa::path(post, path = "/v1/memories", tag = "memory", responses(
    (status = 201, body = MemoryView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn add_memory(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<NewMemoryBody>,
) -> Result<(StatusCode, Json<MemoryView>), ApiError> {
    let memory = state.engine.memory();
    let actor = &user.actor;
    let added = match body.replaces {
        Some(_) if body.profile_id.is_some() => {
            let message = "leave out profile_id: the new memory stays where the old one was";
            return Err(ApiError::invalid(message));
        }
        Some(old) => {
            memory
                .supersede(actor, old, body.title, body.text, Author::User, None)
                .await?
        }
        None => {
            let new = NewMemory {
                profile_id: body.profile_id,
                title: body.title,
                body: body.text,
                author: Author::User,
                source_chat_id: None,
            };
            memory.add(actor, new).await?
        }
    };
    state.engine.memory_changed();
    Ok((StatusCode::CREATED, Json(memory_view(added, true))))
}

/// One fact or document, in full.
#[utoipa::path(get, path = "/v1/memories/{id}", tag = "memory", params(("id" = Uuid, Path)), responses(
    (status = 200, body = MemoryView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_memory(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<MemoryView>, ApiError> {
    let found = state.engine.memory().memory(&user.actor, id).await?;
    Ok(Json(memory_view(found, true)))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MemoryChangesBody {
    text: Option<String>,
    /// Only for documents.
    title: Option<String>,
}

/// Correct a memory in place. To keep the old text, add a new memory with
/// `replaces` instead.
#[utoipa::path(patch, path = "/v1/memories/{id}", tag = "memory", params(("id" = Uuid, Path)), responses(
    (status = 200, body = MemoryView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn change_memory(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<MemoryChangesBody>,
) -> Result<Json<MemoryView>, ApiError> {
    let memory = state.engine.memory();
    let changed = memory.edit(&user.actor, id, body.title, body.text).await?;
    state.engine.memory_changed();
    Ok(Json(memory_view(changed, true)))
}

/// Delete a memory for good, with everything made from it for searching.
#[utoipa::path(delete, path = "/v1/memories/{id}", tag = "memory", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_memory(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.engine.memory().delete(&user.actor, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Bring back a memory that was replaced or forgotten. What replaced it, if
/// anything, stays too.
#[utoipa::path(post, path = "/v1/memories/{id}/restore", tag = "memory", params(("id" = Uuid, Path)), responses(
    (status = 200, body = MemoryView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn restore_memory(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<MemoryView>, ApiError> {
    let restored = state.engine.memory().restore(&user.actor, id).await?;
    state.engine.memory_changed();
    Ok(Json(memory_view(restored, true)))
}

#[derive(Deserialize, IntoParams)]
pub struct SearchMemoryQuery {
    q: String,
    /// Search as a chat with this profile would. Leave out for global memory.
    profile_id: Option<Uuid>,
    /// `fact`, `document`, or `chat`. Leave out for all.
    source: Option<String>,
    /// From 1 to 30. Defaults to 10.
    limit: Option<usize>,
}

#[derive(Serialize, ToSchema)]
pub struct MemoryHit {
    /// `fact`, `document`, or `chat`.
    source: String,
    /// For facts and documents.
    memory_id: Option<Uuid>,
    /// For past chats: the answer.
    message_id: Option<Uuid>,
    chat_id: Option<Uuid>,
    /// Of the document or chat.
    title: Option<String>,
    /// The matching piece.
    text: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<Hit> for MemoryHit {
    fn from(h: Hit) -> Self {
        MemoryHit {
            source: h.source,
            memory_id: h.memory_id,
            message_id: h.message_id,
            chat_id: h.chat_id,
            title: Some(h.title).filter(|t| !t.is_empty()),
            text: h.body,
            created_at: h.created_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct MemoryHits {
    items: Vec<MemoryHit>,
}

/// Search memory exactly as the assistant does: by words and by meaning,
/// best first. Useful for seeing why it does or does not remember something.
#[utoipa::path(get, path = "/v1/memories/search", tag = "memory", params(SearchMemoryQuery), responses(
    (status = 200, body = MemoryHits), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn search_memories(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<SearchMemoryQuery>,
) -> Result<Json<MemoryHits>, ApiError> {
    let limit = query.limit.unwrap_or(10);
    if !(1..=30).contains(&limit) {
        return Err(ApiError::invalid("limit must be from 1 to 30"));
    }
    let sources = match query.source {
        None => ["fact", "document", "chat"].map(str::to_owned).to_vec(),
        Some(s) if ["fact", "document", "chat"].contains(&s.as_str()) => vec![s],
        Some(_) => return Err(ApiError::invalid("source must be fact, document, or chat")),
    };
    let memory = state.engine.memory();
    let space = memory.space(&user.actor, query.profile_id).await?;
    let search = Search {
        query: &query.q,
        sources,
        except_chat: None,
        limit,
    };
    let hits = memory.search(&user.actor, space, search).await?;
    let items = hits.into_iter().map(Into::into).collect();
    Ok(Json(MemoryHits { items }))
}

#[derive(Serialize, ToSchema)]
pub struct MemoryIndexView {
    /// Searchable pieces of facts, documents, and past chats.
    pieces: i64,
    /// Pieces that can be found by meaning with the model in use, or with
    /// the next one while it is being prepared.
    indexed: i64,
    /// The embedding model used for searching. Null searches by words only.
    model_id: Option<Uuid>,
    /// A newly chosen model whose index is still being built.
    preparing_model_id: Option<Uuid>,
}

/// How far the search index is. It is kept up to date in the background.
#[utoipa::path(get, path = "/v1/memories/index", tag = "memory", responses(
    (status = 200, body = MemoryIndexView), (status = 401, body = ErrorBody)))]
async fn get_memory_index(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<MemoryIndexView>, ApiError> {
    let memory = state.engine.memory();
    let (pieces, indexed, model_id, preparing_model_id) = memory.index_status(&user.actor).await?;
    Ok(Json(MemoryIndexView {
        pieces,
        indexed,
        model_id,
        preparing_model_id,
    }))
}

#[derive(Serialize, ToSchema)]
pub struct UsedMemory {
    /// `soul`, `rules`, `fact`, `document`, or `chat`.
    kind: String,
    /// Of the version of core memory, the memory, or the past answer.
    id: Uuid,
    /// For past chats.
    chat_id: Option<Uuid>,
    title: Option<String>,
    /// Its first 500 characters.
    text: String,
}

impl From<Use> for UsedMemory {
    fn from(u: Use) -> Self {
        UsedMemory {
            kind: u.kind,
            id: u.id,
            chat_id: u.chat_id,
            title: Some(u.title).filter(|t| !t.is_empty()),
            text: u.body,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct UsedMemories {
    items: Vec<UsedMemory>,
}

/// Everything from memory that the assistant was given for an answer.
/// Leaves out what has been deleted since.
#[utoipa::path(get, path = "/v1/messages/{id}/memories", tag = "memory", params(("id" = Uuid, Path)), responses(
    (status = 200, body = UsedMemories), (status = 401, body = ErrorBody)))]
async fn list_message_memories(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<UsedMemories>, ApiError> {
    let uses = state.engine.memory().uses(&user.actor, id).await?;
    let items = uses.into_iter().map(Into::into).collect();
    Ok(Json(UsedMemories { items }))
}
