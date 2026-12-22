//! Chats and their messages.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use secret_core::{ChatChanges, ChatDetail, Idempotency, NewChat, Say, Started};
use secret_db::chats::{Chat, Hit, Message};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};
use crate::models::nullable;
use crate::settings::page_limit;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_chats, create_chat))
        .routes(routes!(search_chats))
        .routes(routes!(get_chat, change_chat, delete_chat))
        .routes(routes!(send_message))
        .routes(routes!(show_version))
        .routes(routes!(export_chat))
        .routes(routes!(edit_message))
        .routes(routes!(regenerate_message))
        .routes(routes!(branch_chat))
}

/// Reads `Idempotency-Key`. `request` is everything else that was asked.
fn once(
    headers: &HeaderMap,
    what: &str,
    request: &impl Serialize,
) -> Result<Option<Idempotency>, ApiError> {
    let Some(key) = headers.get("idempotency-key") else {
        return Ok(None);
    };
    let key = key.to_str().unwrap_or(""); // Rejected as empty.
    let request = serde_json::to_string(request).expect("plain data");
    Ok(Some(Idempotency::new(key, &format!("{what} {request}"))?))
}

#[derive(Serialize, ToSchema)]
pub struct ChatView {
    id: Uuid,
    title: String,
    /// Null uses the model assigned to the chat role.
    model_id: Option<Uuid>,
    /// The chat this one was copied from.
    branched_from: Option<Uuid>,
    pinned: bool,
    archived: bool,
    profile_id: Option<Uuid>,
    /// False if it neither reads nor writes memory.
    memory: bool,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    /// When the last message was added.
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

impl From<&Chat> for ChatView {
    fn from(c: &Chat) -> Self {
        ChatView {
            id: c.id,
            title: c.title.clone(),
            model_id: c.model_id,
            branched_from: c.branched_from,
            pinned: c.pinned,
            archived: c.archived,
            profile_id: c.profile_id,
            memory: c.memory,
            created_at: c.created_at,
            updated_at: c.updated_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct Part {
    /// `text`, `thinking`, `tool_call`, `tool_output`, `attachment`, or
    /// `notice`: something Secret says in the user's place, such as that a
    /// background command has ended. More may be added.
    r#type: String,
    /// Of everything but tool calls.
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    /// Of a tool call, repeated by its output. A call without an output was
    /// interrupted, or waits for you. Of an attachment, the artifact.
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    /// The tool called, or the file attached.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// Of a tool call, as JSON text. Written by the model, so it may be wrong.
    #[serde(skip_serializing_if = "Option::is_none")]
    arguments: Option<String>,
    /// Of an output: whether the tool did what was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    ok: Option<bool>,
    /// Of an attachment.
    #[serde(skip_serializing_if = "Option::is_none")]
    media_type: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct MessageView {
    id: Uuid,
    parent_id: Option<Uuid>,
    /// `user` or `assistant`.
    role: String,
    /// `queued`, `running`, `waiting` (for your approval or answer), `complete`,
    /// `stopped`, `failed`, or `interrupted`
    /// (the server stopped). While it is running, follow the run instead.
    status: String,
    parts: Vec<Part>,
    error: Option<String>,
    /// Every version of this message, itself included, oldest first.
    versions: Vec<Uuid>,
    model: Option<String>,
    endpoint: Option<String>,
    /// As counted by the model server. Null if it does not say.
    prompt_tokens: Option<i32>,
    completion_tokens: Option<i32>,
    first_output_ms: Option<i32>,
    duration_ms: Option<i32>,
    /// After the first output.
    tokens_per_second: Option<f64>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

/// Null if the server sent everything at once, which makes speed meaningless.
fn speed(m: &Message) -> Option<f64> {
    // Without waiting for tools.
    let ms = m
        .output_ms
        .or_else(|| Some(m.duration_ms? - m.first_output_ms?))?;
    let speed = f64::from(m.completion_tokens?) / f64::from(ms) * 1000.0;
    (ms > 0).then(|| (speed * 10.0).round() / 10.0)
}

fn message_view(detail: &ChatDetail, m: &Message) -> MessageView {
    let field = |part: &Value, name: &str| part[name].as_str().map(str::to_owned);
    let parts = m.parts.as_array().into_iter().flatten();
    MessageView {
        id: m.id,
        parent_id: m.parent_id,
        role: m.role.clone(),
        status: m.status.clone(),
        parts: parts
            .map(|p| Part {
                r#type: field(p, "type").unwrap_or_default(),
                text: field(p, "text"),
                id: field(p, "id"),
                name: field(p, "name"),
                arguments: field(p, "arguments"),
                ok: p["ok"].as_bool(),
                media_type: field(p, "media_type"),
            })
            .collect(),
        error: m.error.clone(),
        versions: detail.versions(m),
        model: m.model.clone(),
        endpoint: m.endpoint.clone(),
        prompt_tokens: m.prompt_tokens,
        completion_tokens: m.completion_tokens,
        first_output_ms: m.first_output_ms,
        duration_ms: m.duration_ms,
        tokens_per_second: speed(m),
        created_at: m.created_at,
    }
}

#[derive(Serialize, ToSchema)]
pub struct ChatDetailView {
    #[serde(flatten)]
    chat: ChatView,
    /// The branch being shown, oldest first.
    messages: Vec<MessageView>,
    /// The run to follow, if an answer is queued or being written.
    active_run_id: Option<Uuid>,
}

/// What a request set in motion. Follow `run_id` for the answer.
#[derive(Serialize, ToSchema)]
pub struct StartedView {
    chat_id: Uuid,
    /// The message that was added for you, if any.
    user_message_id: Option<Uuid>,
    /// The answer, which is empty at first.
    message_id: Option<Uuid>,
    run_id: Option<Uuid>,
}

pub fn started(s: Started) -> (StatusCode, Json<StartedView>) {
    let view = StartedView {
        chat_id: s.chat_id,
        user_message_id: s.user_message_id,
        message_id: s.message_id,
        run_id: s.run_id,
    };
    (StatusCode::CREATED, Json(view))
}

#[derive(Deserialize, IntoParams)]
pub struct ChatQuery {
    #[serde(default)]
    archived: bool,
    /// Only pinned, or only unpinned.
    pinned: Option<bool>,
    /// Only this profile's.
    profile_id: Option<Uuid>,
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
    /// From 1 to 200. Defaults to the `api.default_page_size` setting.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct ChatList {
    items: Vec<ChatView>,
    /// Null on the last page.
    next_cursor: Option<String>,
}

fn parse_cursor(cursor: &str) -> Option<(OffsetDateTime, Uuid)> {
    let (time, id) = cursor.split_once('_')?;
    let time = OffsetDateTime::from_unix_timestamp_nanos(time.parse().ok()?).ok()?;
    Some((time, id.parse().ok()?))
}

/// Your chats, most recently active first.
#[utoipa::path(get, path = "/v1/chats", tag = "chats", params(ChatQuery), responses(
    (status = 200, body = ChatList), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn list_chats(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ChatQuery>,
) -> Result<Json<ChatList>, ApiError> {
    let before = query
        .cursor
        .map(|c| parse_cursor(&c).ok_or_else(|| ApiError::invalid("cursor is not valid")))
        .transpose()?;
    let limit = page_limit(&state, &user, query.limit).await?;
    // One extra row shows whether another page exists.
    let mut chats = state
        .engine
        .chats(
            &user.actor,
            query.archived,
            query.pinned,
            query.profile_id,
            before,
            limit + 1,
        )
        .await?;
    let more = chats.len() > limit as usize;
    chats.truncate(limit as usize);
    let last = chats.last().filter(|_| more);
    Ok(Json(ChatList {
        next_cursor: last.map(|c| format!("{}_{}", c.updated_at.unix_timestamp_nanos(), c.id)),
        items: chats.iter().map(Into::into).collect(),
    }))
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct NewChatBody {
    /// Without one, the first message gives the title.
    title: Option<String>,
    model_id: Option<Uuid>,
    /// The first message. Without one, the chat starts empty.
    text: Option<String>,
    /// Artifacts to go with the first message, by id.
    #[serde(default)]
    attachments: Vec<Uuid>,
    /// Cannot be changed later.
    profile_id: Option<Uuid>,
    /// Neither read nor write memory, not even the rules. Cannot be changed later.
    #[serde(default)]
    no_memory: bool,
}

/// Start a chat. Send an `Idempotency-Key` header to make repeating the
/// request safe for a day.
#[utoipa::path(post, path = "/v1/chats", tag = "chats", params(("Idempotency-Key" = Option<String>, Header)), responses(
    (status = 201, body = StartedView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn create_chat(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Json(body): Json<NewChatBody>,
) -> Result<(StatusCode, Json<StartedView>), ApiError> {
    let once = once(&headers, "create_chat", &body)?;
    let new = NewChat {
        title: body.title,
        model_id: body.model_id,
        text: body.text,
        attachments: body.attachments,
        profile_id: body.profile_id,
        no_memory: body.no_memory,
    };
    Ok(started(
        state.engine.create_chat(&user.actor, new, once).await?,
    ))
}

#[derive(Deserialize, IntoParams)]
pub struct SearchQuery {
    /// Words to find. Supports `"exact phrases"`, `or`, and `-without`.
    q: String,
    /// From 1 to 50. Defaults to 20.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct ExcerptPiece {
    text: String,
    matched: bool,
}

#[derive(Serialize, ToSchema)]
pub struct SearchHit {
    chat_id: Uuid,
    title: String,
    /// The best matching message, which may be on a branch that is not shown.
    /// Null if only the title matches.
    message_id: Option<Uuid>,
    excerpt: Vec<ExcerptPiece>,
}

fn pieces(excerpt: &str) -> Vec<ExcerptPiece> {
    let mut pieces = Vec::new();
    let mut add = |text: &str, matched| {
        if !text.is_empty() {
            pieces.push(ExcerptPiece {
                text: text.to_owned(),
                matched,
            });
        }
    };
    for (i, section) in excerpt.split('\u{2}').enumerate() {
        match section.split_once('\u{3}') {
            Some((hit, rest)) if i > 0 => {
                add(hit, true);
                add(rest, false);
            }
            _ => add(section, false),
        }
    }
    pieces
}

impl From<Hit> for SearchHit {
    fn from(hit: Hit) -> Self {
        SearchHit {
            chat_id: hit.chat_id,
            title: hit.title,
            message_id: hit.message_id,
            excerpt: pieces(&hit.excerpt.unwrap_or_default()),
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct SearchResults {
    items: Vec<SearchHit>,
}

/// Search your chats, archived ones included. Best matches first, one per chat.
#[utoipa::path(get, path = "/v1/chats/search", tag = "chats", params(SearchQuery), responses(
    (status = 200, body = SearchResults), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn search_chats(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SearchResults>, ApiError> {
    let limit = query.limit.unwrap_or(20);
    if !(1..=50).contains(&limit) {
        return Err(ApiError::invalid("limit must be from 1 to 50"));
    }
    let hits = state
        .engine
        .search_chats(&user.actor, &query.q, limit)
        .await?;
    let items = hits.into_iter().map(Into::into).collect();
    Ok(Json(SearchResults { items }))
}

#[derive(Deserialize, IntoParams)]
pub struct DetailQuery {
    /// Return every branch, not only the one being shown.
    #[serde(default)]
    all: bool,
}

/// A chat with its messages.
#[utoipa::path(get, path = "/v1/chats/{id}", tag = "chats", params(("id" = Uuid, Path), DetailQuery), responses(
    (status = 200, body = ChatDetailView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_chat(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<DetailQuery>,
) -> Result<Json<ChatDetailView>, ApiError> {
    let detail = state.engine.chat_detail(&user.actor, id).await?;
    let messages = if query.all {
        detail.all_messages().iter().collect()
    } else {
        detail.visible()
    };
    Ok(Json(ChatDetailView {
        chat: detail.chat().into(),
        messages: messages
            .into_iter()
            .map(|m| message_view(&detail, m))
            .collect(),
        active_run_id: detail.active_run.as_ref().map(|r| r.id),
    }))
}

#[derive(Deserialize, ToSchema)]
pub struct ChatChangesBody {
    title: Option<String>,
    /// Null returns to the model assigned to the chat role.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Uuid>)]
    model_id: Option<Option<Uuid>>,
    pinned: Option<bool>,
    archived: Option<bool>,
}

/// Rename, pin, archive, or choose the model. Fields left out stay as they are.
#[utoipa::path(patch, path = "/v1/chats/{id}", tag = "chats", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ChatView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn change_chat(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<ChatChangesBody>,
) -> Result<Json<ChatView>, ApiError> {
    let changes = ChatChanges {
        title: body.title,
        model_id: body.model_id,
        pinned: body.pinned,
        archived: body.archived,
    };
    let chat = state.engine.update_chat(&user.actor, id, changes).await?;
    Ok(Json((&chat).into()))
}

/// Delete a chat for good. Stops its answer if one is being written.
#[utoipa::path(delete, path = "/v1/chats/{id}", tag = "chats", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_chat(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_chat(&user.actor, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct MessageBody {
    /// May be empty if there are attachments.
    #[serde(default)]
    text: String,
    /// Up to 20 artifacts to go with it, by id. Models that can see get the
    /// images. When editing, leave this out to keep those there are.
    attachments: Option<Vec<Uuid>>,
    /// Use this model for this answer only.
    model_id: Option<Uuid>,
}

/// Add a message to the branch being shown and queue an answer. A chat has
/// one answer in progress at a time.
#[utoipa::path(post, path = "/v1/chats/{id}/messages", tag = "chats",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)), responses(
    (status = 201, body = StartedView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn send_message(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<MessageBody>,
) -> Result<(StatusCode, Json<StartedView>), ApiError> {
    let once = once(&headers, &format!("send_message {id}"), &body)?;
    let engine = &state.engine;
    let say = Say {
        text: body.text,
        attachments: body.attachments,
    };
    let sent = engine
        .send_message(&user.actor, id, say, body.model_id, once)
        .await?;
    Ok(started(sent))
}

/// Ask again with different words. The old message and what followed it stay
/// available as another version.
#[utoipa::path(post, path = "/v1/messages/{id}/edit", tag = "chats",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)), responses(
    (status = 201, body = StartedView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn edit_message(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<MessageBody>,
) -> Result<(StatusCode, Json<StartedView>), ApiError> {
    let once = once(&headers, &format!("edit_message {id}"), &body)?;
    let engine = &state.engine;
    let say = Say {
        text: body.text,
        attachments: body.attachments,
    };
    let sent = engine
        .edit_message(&user.actor, id, say, body.model_id, once)
        .await?;
    Ok(started(sent))
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct RegenerateBody {
    /// Use this model for this answer only.
    model_id: Option<Uuid>,
}

/// Write another answer. The earlier one stays available as another version.
#[utoipa::path(post, path = "/v1/messages/{id}/regenerate", tag = "chats",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)), responses(
    (status = 201, body = StartedView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody)))]
async fn regenerate_message(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(body): Json<RegenerateBody>,
) -> Result<(StatusCode, Json<StartedView>), ApiError> {
    let once = once(&headers, &format!("regenerate_message {id}"), &body)?;
    let sent = state
        .engine
        .regenerate(&user.actor, id, body.model_id, once)
        .await?;
    Ok(started(sent))
}

/// Copy the chat, up to and including this message, into a new chat.
#[utoipa::path(post, path = "/v1/messages/{id}/branch", tag = "chats",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)), responses(
    (status = 201, body = StartedView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody)))]
async fn branch_chat(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<StartedView>), ApiError> {
    let once = once(&headers, &format!("branch_chat {id}"), &())?;
    Ok(started(state.engine.branch(&user.actor, id, once).await?))
}

#[derive(Deserialize, ToSchema)]
pub struct VersionBody {
    /// One of a message's `versions`.
    message_id: Uuid,
}

/// Show another version of a message, with what followed it.
#[utoipa::path(put, path = "/v1/chats/{id}/version", tag = "chats", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn show_version(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<VersionBody>,
) -> Result<StatusCode, ApiError> {
    state
        .engine
        .show_version(&user.actor, id, body.message_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, IntoParams)]
pub struct ExportQuery {
    /// `json` has every branch and detail. `markdown` has the branch being
    /// shown, without thinking. Defaults to `json`.
    format: Option<String>,
}

/// Download a chat.
#[utoipa::path(get, path = "/v1/chats/{id}/export", tag = "chats", params(("id" = Uuid, Path), ExportQuery), responses(
    (status = 200, content((Value = "application/json"), (String = "text/markdown"))),
    (status = 401, body = ErrorBody), (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn export_chat(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    let detail = state.engine.chat_detail(&user.actor, id).await?;
    let (kind, extension, text) = match query.format.as_deref().unwrap_or("json") {
        "json" => ("application/json", "json", detail.to_json().to_string()),
        "markdown" => ("text/markdown; charset=utf-8", "md", detail.to_markdown()),
        _ => return Err(ApiError::invalid("format must be json or markdown")),
    };
    let name = format!("attachment; filename=\"chat-{id}.{extension}\"");
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_DISPOSITION, name.as_str()),
    ];
    Ok((headers, text).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpts_are_split_at_matches() {
        let got: Vec<_> = pieces("a \u{2}b\u{3} c \u{2}d\u{3}")
            .into_iter()
            .map(|p| (p.text, p.matched))
            .collect();
        let expected = [("a ", false), ("b", true), (" c ", false), ("d", true)];
        assert_eq!(got, expected.map(|(t, m)| (t.to_owned(), m)));
        assert!(pieces("").is_empty());
    }
}
