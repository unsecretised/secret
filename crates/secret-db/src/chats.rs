//! Chats, their message trees, summaries, and search.

use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Chat {
    pub id: Uuid,
    pub user_id: Uuid,
    pub title: String,
    pub title_is_custom: bool,
    pub model_id: Option<Uuid>,
    pub head_message_id: Option<Uuid>,
    pub branched_from: Option<Uuid>,
    pub profile_id: Option<Uuid>,
    /// False neither reads nor writes memory.
    pub memory: bool,
    pub pinned: bool,
    pub archived: bool,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, FromRow)]
pub struct Message {
    pub id: Uuid,
    pub chat_id: Uuid,
    pub user_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub role: String,
    pub status: String,
    pub parts: Value,
    pub body: String,
    pub error: Option<String>,
    pub model: Option<String>,
    pub endpoint: Option<String>,
    pub prompt_tokens: Option<i32>,
    pub completion_tokens: Option<i32>,
    pub first_output_ms: Option<i32>,
    pub duration_ms: Option<i32>,
    /// Time spent receiving output, without waiting for tools.
    pub output_ms: Option<i32>,
    pub created_at: OffsetDateTime,
}

impl Message {
    pub fn is_unfinished(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "running" | "waiting")
    }
}

/// Every message column except the search index.
macro_rules! message_columns {
    () => {
        "id, chat_id, user_id, parent_id, role, status, parts, body, error, model, endpoint,
         prompt_tokens, completion_tokens, first_output_ms, duration_ms, output_ms, created_at"
    };
}

pub async fn insert(conn: &mut PgConnection, chat: &Chat) -> Result<()> {
    sqlx::query(
        "INSERT INTO chats (id, user_id, title, title_is_custom, model_id, head_message_id, branched_from,
            profile_id, memory)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(chat.id)
    .bind(chat.user_id)
    .bind(&chat.title)
    .bind(chat.title_is_custom)
    .bind(chat.model_id)
    .bind(chat.head_message_id)
    .bind(chat.branched_from)
    .bind(chat.profile_id)
    .bind(chat.memory)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Option<Chat>> {
    Ok(
        sqlx::query_as("SELECT * FROM chats WHERE user_id = $1 AND id = $2")
            .bind(user_id)
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

/// Like [`get`], but makes other changes to the chat wait.
pub async fn get_for_update(
    conn: &mut PgConnection,
    user_id: Uuid,
    id: Uuid,
) -> Result<Option<Chat>> {
    Ok(
        sqlx::query_as("SELECT * FROM chats WHERE user_id = $1 AND id = $2 FOR UPDATE")
            .bind(user_id)
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

/// Most recently active first, starting after `before` if given.
pub async fn list(
    conn: &mut PgConnection,
    user_id: Uuid,
    archived: bool,
    pinned: Option<bool>,
    profile_id: Option<Uuid>,
    before: Option<(OffsetDateTime, Uuid)>,
    limit: i64,
) -> Result<Vec<Chat>> {
    let (time, id) = before.unzip();
    Ok(sqlx::query_as(
        "SELECT * FROM chats WHERE user_id = $1 AND archived = $2
         AND ($3::boolean IS NULL OR pinned = $3) AND ($7::uuid IS NULL OR profile_id = $7)
         AND ($4::timestamptz IS NULL OR (updated_at, id) < ($4, $5))
         ORDER BY updated_at DESC, id DESC LIMIT $6",
    )
    .bind(user_id)
    .bind(archived)
    .bind(pinned)
    .bind(time)
    .bind(id)
    .bind(limit)
    .bind(profile_id)
    .fetch_all(conn)
    .await?)
}

/// Saves the title, model, pinned, and archived fields.
pub async fn update(conn: &mut PgConnection, chat: &Chat) -> Result<()> {
    sqlx::query(
        "UPDATE chats SET title = $3, title_is_custom = $4, model_id = $5, pinned = $6, archived = $7
         WHERE user_id = $1 AND id = $2",
    )
    .bind(chat.user_id)
    .bind(chat.id)
    .bind(&chat.title)
    .bind(chat.title_is_custom)
    .bind(chat.model_id)
    .bind(chat.pinned)
    .bind(chat.archived)
    .execute(conn)
    .await?;
    Ok(())
}

/// Sets a title that automatic ones must not replace.
pub async fn rename(conn: &mut PgConnection, user_id: Uuid, id: Uuid, title: &str) -> Result<()> {
    sqlx::query(
        "UPDATE chats SET title = $3, title_is_custom = true WHERE user_id = $1 AND id = $2",
    )
    .bind(user_id)
    .bind(id)
    .bind(title)
    .execute(conn)
    .await?;
    Ok(())
}

/// Sets a generated title, unless a person has chosen one.
pub async fn set_automatic_title(conn: &mut PgConnection, id: Uuid, title: &str) -> Result<bool> {
    let done = sqlx::query("UPDATE chats SET title = $2 WHERE id = $1 AND NOT title_is_custom")
        .bind(id)
        .bind(title)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn set_head(conn: &mut PgConnection, id: Uuid, message_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE chats SET head_message_id = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(message_id)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    sqlx::query("DELETE FROM settings WHERE user_id = $1 AND scope = 'chat' AND scope_id = $2")
        .bind(user_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    let done = sqlx::query("DELETE FROM chats WHERE user_id = $1 AND id = $2")
        .bind(user_id)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn insert_message(conn: &mut PgConnection, m: &Message) -> Result<()> {
    sqlx::query(
        "INSERT INTO messages (id, chat_id, user_id, parent_id, role, status, parts, body, error,
            model, endpoint, prompt_tokens, completion_tokens, first_output_ms, duration_ms, created_at, output_ms)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)",
    )
    .bind(m.id)
    .bind(m.chat_id)
    .bind(m.user_id)
    .bind(m.parent_id)
    .bind(&m.role)
    .bind(&m.status)
    .bind(&m.parts)
    .bind(&m.body)
    .bind(&m.error)
    .bind(&m.model)
    .bind(&m.endpoint)
    .bind(m.prompt_tokens)
    .bind(m.completion_tokens)
    .bind(m.first_output_ms)
    .bind(m.duration_ms)
    .bind(m.created_at)
    .bind(m.output_ms)
    .execute(conn)
    .await?;
    Ok(())
}

/// Saves the outcome of an answer: everything but its place in the tree.
pub async fn finish_message(conn: &mut PgConnection, m: &Message) -> Result<()> {
    sqlx::query(
        "UPDATE messages SET status = $2, parts = $3, body = $4, error = $5, model = $6, endpoint = $7,
            prompt_tokens = $8, completion_tokens = $9, first_output_ms = $10, duration_ms = $11,
            output_ms = $12
         WHERE id = $1",
    )
    .bind(m.id)
    .bind(&m.status)
    .bind(&m.parts)
    .bind(&m.body)
    .bind(&m.error)
    .bind(&m.model)
    .bind(&m.endpoint)
    .bind(m.prompt_tokens)
    .bind(m.completion_tokens)
    .bind(m.first_output_ms)
    .bind(m.duration_ms)
    .bind(m.output_ms)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn set_message_status(conn: &mut PgConnection, id: Uuid, status: &str) -> Result<()> {
    sqlx::query("UPDATE messages SET status = $2 WHERE id = $1")
        .bind(id)
        .bind(status)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn message(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Option<Message>> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        message_columns!(),
        " FROM messages WHERE user_id = $1 AND id = $2"
    ))
    .bind(user_id)
    .bind(id)
    .fetch_optional(conn)
    .await?)
}

/// The whole tree, oldest first.
pub async fn messages(
    conn: &mut PgConnection,
    user_id: Uuid,
    chat_id: Uuid,
) -> Result<Vec<Message>> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        message_columns!(),
        " FROM messages WHERE user_id = $1 AND chat_id = $2 ORDER BY id"
    ))
    .bind(user_id)
    .bind(chat_id)
    .fetch_all(conn)
    .await?)
}

pub async fn insert_summary(
    conn: &mut PgConnection,
    user_id: Uuid,
    chat_id: Uuid,
    upto_message_id: Uuid,
    body: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO chat_summaries (id, chat_id, user_id, upto_message_id, body)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (upto_message_id) DO UPDATE SET body = excluded.body",
    )
    .bind(Uuid::now_v7())
    .bind(chat_id)
    .bind(user_id)
    .bind(upto_message_id)
    .bind(body)
    .execute(conn)
    .await?;
    Ok(())
}

/// Summaries as (last message covered, text).
pub async fn summaries(
    conn: &mut PgConnection,
    user_id: Uuid,
    chat_id: Uuid,
) -> Result<Vec<(Uuid, String)>> {
    Ok(sqlx::query_as(
        "SELECT upto_message_id, body FROM chat_summaries WHERE user_id = $1 AND chat_id = $2",
    )
    .bind(user_id)
    .bind(chat_id)
    .fetch_all(conn)
    .await?)
}

#[derive(Debug, Clone, FromRow)]
pub struct Hit {
    pub chat_id: Uuid,
    pub title: String,
    pub message_id: Option<Uuid>,
    /// Matching words are between U+0002 and U+0003.
    pub excerpt: Option<String>,
}

/// Best-matching chats, by message text or title. One hit per chat.
pub async fn search(
    conn: &mut PgConnection,
    user_id: Uuid,
    query: &str,
    limit: i64,
) -> Result<Vec<Hit>> {
    Ok(sqlx::query_as(
        "WITH q AS (SELECT websearch_to_tsquery('simple', $2) AS query),
         hits AS (
            SELECT DISTINCT ON (m.chat_id) m.chat_id, m.id AS message_id, m.body,
                   ts_rank(m.search, q.query) AS rank
            FROM messages m, q WHERE m.user_id = $1 AND m.search @@ q.query
            ORDER BY m.chat_id, rank DESC, m.id DESC
         )
         SELECT c.id AS chat_id, c.title, h.message_id,
                ts_headline('simple', left(h.body, 200000), q.query,
                    'StartSel=' || chr(2) || ', StopSel=' || chr(3) || ', MaxWords=30, MinWords=10') AS excerpt
         FROM q, chats c LEFT JOIN hits h ON h.chat_id = c.id
         WHERE c.user_id = $1
           AND (h.chat_id IS NOT NULL OR to_tsvector('simple', c.title) @@ q.query)
         ORDER BY (to_tsvector('simple', c.title) @@ q.query) DESC, h.rank DESC NULLS LAST, c.updated_at DESC
         LIMIT $3",
    )
    .bind(user_id)
    .bind(query)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// A stored answer to a repeated request: (request hash, response).
pub async fn idempotent_response(
    conn: &mut PgConnection,
    user_id: Uuid,
    key: &str,
) -> Result<Option<(Vec<u8>, Value)>> {
    Ok(sqlx::query_as(
        "SELECT request_hash, response FROM idempotency_keys WHERE user_id = $1 AND key = $2",
    )
    .bind(user_id)
    .bind(key)
    .fetch_optional(conn)
    .await?)
}

pub async fn save_idempotent_response(
    conn: &mut PgConnection,
    user_id: Uuid,
    key: &str,
    request_hash: &[u8],
    response: &Value,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO idempotency_keys (user_id, key, request_hash, response) VALUES ($1, $2, $3, $4)",
    )
    .bind(user_id)
    .bind(key)
    .bind(request_hash)
    .bind(response)
    .execute(conn)
    .await?;
    Ok(())
}
