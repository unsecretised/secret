//! Facts, documents, and searching them together with past chats.

use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Memory {
    pub id: Uuid,
    pub user_id: Uuid,
    pub profile_id: Option<Uuid>,
    /// `fact` or `document`.
    pub kind: String,
    /// Empty for facts.
    pub title: String,
    pub body: String,
    /// `user` or `agent`.
    pub author: String,
    pub source_chat_id: Option<Uuid>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
    pub retired_at: Option<OffsetDateTime>,
    pub replaced_by: Option<Uuid>,
}

pub async fn insert(conn: &mut PgConnection, m: &Memory) -> Result<()> {
    sqlx::query(
        "INSERT INTO memories (id, user_id, profile_id, kind, title, body, author, source_chat_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(m.id)
    .bind(m.user_id)
    .bind(m.profile_id)
    .bind(&m.kind)
    .bind(&m.title)
    .bind(&m.body)
    .bind(&m.author)
    .bind(m.source_chat_id)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Option<Memory>> {
    Ok(
        sqlx::query_as("SELECT * FROM memories WHERE user_id = $1 AND id = $2 FOR UPDATE")
            .bind(user_id)
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

/// Newest first, for exactly this profile or for none.
pub async fn list(
    conn: &mut PgConnection,
    user_id: Uuid,
    profile_id: Option<Uuid>,
    kind: Option<&str>,
    retired: bool,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Memory>> {
    Ok(sqlx::query_as(
        "SELECT * FROM memories
         WHERE user_id = $1 AND profile_id IS NOT DISTINCT FROM $2 AND ($3::text IS NULL OR kind = $3)
           AND (retired_at IS NOT NULL) = $4 AND ($5::uuid IS NULL OR id < $5)
         ORDER BY id DESC LIMIT $6",
    )
    .bind(user_id)
    .bind(profile_id)
    .bind(kind)
    .bind(retired)
    .bind(before)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

pub async fn set_text(conn: &mut PgConnection, id: Uuid, title: &str, body: &str) -> Result<()> {
    sqlx::query("UPDATE memories SET title = $2, body = $3, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(title)
        .bind(body)
        .execute(conn)
        .await?;
    Ok(())
}

/// Stops recalling a memory, in favour of another one if given.
pub async fn retire(conn: &mut PgConnection, id: Uuid, replaced_by: Option<Uuid>) -> Result<()> {
    sqlx::query("UPDATE memories SET retired_at = now(), replaced_by = $2 WHERE id = $1")
        .bind(id)
        .bind(replaced_by)
        .execute(&mut *conn)
        .await?;
    set_chunks(conn, id, &[]).await
}

/// The caller must add its chunks again.
pub async fn restore(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    sqlx::query("UPDATE memories SET retired_at = NULL, replaced_by = NULL WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let done = sqlx::query("DELETE FROM memories WHERE user_id = $1 AND id = $2")
        .bind(user_id)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Replaces the searchable pieces of a memory.
pub async fn set_chunks(conn: &mut PgConnection, id: Uuid, pieces: &[String]) -> Result<()> {
    sqlx::query("DELETE FROM chunks WHERE memory_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO chunks (id, user_id, profile_id, source, memory_id, position, body)
         SELECT gen_random_uuid(), m.user_id, m.profile_id, m.kind, m.id, p.position, p.body
         FROM memories m, unnest($2::text[]) WITH ORDINALITY AS p (body, position) WHERE m.id = $1",
    )
    .bind(id)
    .bind(pieces)
    .execute(conn)
    .await?;
    Ok(())
}

/// A finished exchange that cannot be found from other chats yet.
#[derive(Debug, FromRow)]
pub struct Unindexed {
    pub message_id: Uuid,
    pub question: Option<String>,
    pub answer: String,
    /// False if its chat stays out of memory.
    pub memory: bool,
}

/// Needs `begin_system`.
pub async fn unindexed_messages(conn: &mut PgConnection, limit: i64) -> Result<Vec<Unindexed>> {
    Ok(sqlx::query_as(
        "SELECT m.id AS message_id, q.body AS question, m.body AS answer, c.memory
         FROM messages m JOIN chats c ON c.id = m.chat_id LEFT JOIN messages q ON q.id = m.parent_id
         WHERE NOT m.indexed AND m.role = 'assistant' AND m.status NOT IN ('queued', 'running', 'waiting')
         ORDER BY m.id LIMIT $1",
    )
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// Makes an exchange findable. Needs `begin_system`.
pub async fn index_message(conn: &mut PgConnection, id: Uuid, pieces: &[String]) -> Result<()> {
    // Does nothing if the message was deleted or indexed in the meantime.
    sqlx::query(
        "WITH m AS (UPDATE messages SET indexed = true WHERE id = $1 AND NOT indexed
                    RETURNING id, user_id, chat_id)
         INSERT INTO chunks (id, user_id, profile_id, source, message_id, chat_id, position, body)
         SELECT gen_random_uuid(), m.user_id, c.profile_id, 'chat', m.id, m.chat_id, p.position, p.body
         FROM m JOIN chats c ON c.id = m.chat_id, unnest($2::text[]) WITH ORDINALITY AS p (body, position)",
    )
    .bind(id)
    .bind(pieces)
    .execute(conn)
    .await?;
    Ok(())
}

// ---- Vectors ----

/// Everyone who has something to search. Needs `begin_system`.
pub async fn users_with_chunks(conn: &mut PgConnection) -> Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM users u WHERE EXISTS (SELECT 1 FROM chunks WHERE user_id = u.id)",
    )
    .fetch_all(conn)
    .await?)
}

/// The model whose vectors are searched.
pub async fn index_model(conn: &mut PgConnection, user_id: Uuid) -> Result<Option<Uuid>> {
    Ok(sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT model_id FROM memory_index WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_optional(conn)
    .await?
    .flatten())
}

/// Pieces without a vector from `model_id`, as (id, text). Newest first.
pub async fn missing_vectors(
    conn: &mut PgConnection,
    user_id: Uuid,
    model_id: Uuid,
    limit: i64,
) -> Result<Vec<(Uuid, String)>> {
    Ok(sqlx::query_as(
        "SELECT c.id, c.body FROM chunks c
         WHERE c.user_id = $1 AND NOT EXISTS (SELECT 1 FROM embeddings e
            WHERE e.user_id = $1 AND e.model_id = $2 AND e.chunk_id = c.id)
         ORDER BY c.source = 'chat', c.id LIMIT $3",
    )
    .bind(user_id)
    .bind(model_id)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// (pieces, pieces that `model_id` has handled).
pub async fn index_progress(
    conn: &mut PgConnection,
    user_id: Uuid,
    model_id: Option<Uuid>,
) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT (SELECT count(*) FROM chunks WHERE user_id = $1),
                (SELECT count(*) FROM embeddings WHERE user_id = $1 AND model_id = $2)",
    )
    .bind(user_id)
    .bind(model_id)
    .fetch_one(conn)
    .await?)
}

fn vector_text(vector: &[f32]) -> String {
    let numbers: Vec<String> = vector.iter().map(f32::to_string).collect();
    format!("[{}]", numbers.join(","))
}

/// Stores a vector, or `None` if the model refused the text. Does nothing if
/// the piece is gone.
pub async fn add_vector(
    conn: &mut PgConnection,
    chunk_id: Uuid,
    model_id: Uuid,
    vector: Option<&[f32]>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO embeddings (chunk_id, model_id, user_id, embedding, dims)
         SELECT id, $2, user_id, $3::text::halfvec, $4 FROM chunks WHERE id = $1 FOR KEY SHARE
         ON CONFLICT DO NOTHING",
    )
    .bind(chunk_id)
    .bind(model_id)
    .bind(vector.map(vector_text))
    .bind(vector.map(|v| v.len() as i32))
    .execute(conn)
    .await?;
    Ok(())
}

/// Searches with `model_id` from now on, and drops other models' vectors.
pub async fn switch_index(conn: &mut PgConnection, user_id: Uuid, model_id: Uuid) -> Result<()> {
    sqlx::query(
        "INSERT INTO memory_index (user_id, model_id) VALUES ($1, $2)
         ON CONFLICT (user_id) DO UPDATE SET model_id = excluded.model_id",
    )
    .bind(user_id)
    .bind(model_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM embeddings WHERE user_id = $1 AND model_id <> $2")
        .bind(user_id)
        .bind(model_id)
        .execute(conn)
        .await?;
    Ok(())
}

// ---- Searching ----

/// Where to look.
#[derive(Debug, Clone)]
pub struct Reach {
    pub user_id: Uuid,
    pub profile_id: Option<Uuid>,
    /// Also what belongs to no profile.
    pub global: bool,
    /// Any of `fact`, `document`, and `chat`.
    pub sources: Vec<String>,
    /// Leave out this chat's own messages.
    pub except_chat: Option<Uuid>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Hit {
    pub chunk_id: Uuid,
    pub source: String,
    pub memory_id: Option<Uuid>,
    pub message_id: Option<Uuid>,
    pub chat_id: Option<Uuid>,
    /// Of the document or chat. Empty for facts.
    pub title: String,
    pub body: String,
    pub created_at: OffsetDateTime,
}

/// The filter for [`Reach`], bound as $1 to $5. The filter is part of the
/// search, so nothing outside it is ever ranked or returned.
macro_rules! within_reach {
    () => {
        " c.user_id = $1 AND (c.profile_id IS NOT DISTINCT FROM $2 OR ($3 AND c.profile_id IS NULL))
          AND c.source = ANY($4) AND ($5::uuid IS NULL OR c.chat_id IS DISTINCT FROM $5) "
    };
}

macro_rules! describe {
    ($ranked:expr) => {
        concat!(
            "WITH ranked AS (",
            $ranked,
            ")
             SELECT c.id AS chunk_id, c.source, c.memory_id, c.message_id, c.chat_id,
                    coalesce(m.title, t.title, '') AS title, c.body,
                    coalesce(m.updated_at, a.created_at) AS created_at
             FROM ranked r JOIN chunks c ON c.id = r.id
             LEFT JOIN memories m ON m.id = c.memory_id
             LEFT JOIN messages a ON a.id = c.message_id LEFT JOIN chats t ON t.id = c.chat_id
             ORDER BY r.score DESC, c.id"
        )
    };
}

/// Splits text into words exactly as the search index does.
pub async fn words(conn: &mut PgConnection, text: &str) -> Result<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT unnest(tsvector_to_array(to_tsvector('simple', $1)))")
            .bind(text)
            .fetch_all(conn)
            .await?,
    )
}

/// Pieces that contain any of `words`, best first.
pub async fn keyword_search(
    conn: &mut PgConnection,
    reach: &Reach,
    words: &[String],
    limit: i64,
) -> Result<Vec<Hit>> {
    let query: Vec<String> = words
        .iter()
        .map(|w| format!("'{}'", w.replace('\\', "\\\\").replace('\'', "''")))
        .collect();
    Ok(sqlx::query_as(describe!(concat!(
        "SELECT c.id, ts_rank(c.search, q)::double precision AS score
         FROM chunks c, to_tsquery('simple', $6) q WHERE c.search @@ q AND",
        within_reach!(),
        "ORDER BY score DESC, c.id LIMIT $7"
    )))
    .bind(reach.user_id)
    .bind(reach.profile_id)
    .bind(reach.global)
    .bind(&reach.sources)
    .bind(reach.except_chat)
    .bind(query.join(" | "))
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// Pieces closest in meaning, best first. Compares with every vector in
/// reach: exact, and fast enough for one person's memory.
pub async fn vector_search(
    conn: &mut PgConnection,
    reach: &Reach,
    model_id: Uuid,
    vector: &[f32],
    min_similarity: f64,
    limit: i64,
) -> Result<Vec<Hit>> {
    Ok(sqlx::query_as(describe!(concat!(
        "SELECT * FROM (
            SELECT c.id, CASE WHEN e.dims = $8 THEN 1 - (e.embedding <=> $6::text::halfvec) END AS score
            FROM embeddings e JOIN chunks c ON c.id = e.chunk_id
            WHERE e.user_id = $1 AND e.model_id = $9 AND",
        within_reach!(),
        ") s WHERE score >= $10 ORDER BY score DESC, id LIMIT $7"
    )))
    .bind(reach.user_id)
    .bind(reach.profile_id)
    .bind(reach.global)
    .bind(&reach.sources)
    .bind(reach.except_chat)
    .bind(vector_text(vector))
    .bind(limit)
    .bind(vector.len() as i32)
    .bind(model_id)
    .bind(min_similarity)
    .fetch_all(conn)
    .await?)
}

// ---- What answers used ----

/// Records what an answer was given, and when each memory was last useful.
pub async fn add_uses(
    conn: &mut PgConnection,
    user_id: Uuid,
    message_id: Uuid,
    core: &[Uuid],
    memories: &[Uuid],
    messages: &[Uuid],
) -> Result<()> {
    // Joined, so that anything deleted in the meantime is skipped.
    sqlx::query(
        "INSERT INTO memory_uses (message_id, user_id, core_id, memory_id, source_message_id)
         SELECT $1, $2, id, NULL::uuid, NULL::uuid FROM core_memory WHERE id = ANY($3)
         UNION ALL SELECT $1, $2, NULL, id, NULL FROM memories WHERE id = ANY($4)
         UNION ALL SELECT $1, $2, NULL, NULL, id FROM messages WHERE id = ANY($5)
         ON CONFLICT DO NOTHING",
    )
    .bind(message_id)
    .bind(user_id)
    .bind(core)
    .bind(memories)
    .bind(messages)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE memories SET last_used_at = now() WHERE id = ANY($1)")
        .bind(memories)
        .execute(conn)
        .await?;
    Ok(())
}

#[derive(Debug, FromRow)]
pub struct Use {
    /// `soul`, `rules`, `fact`, `document`, or `chat`.
    pub kind: String,
    /// Of the core memory version, memory, or message.
    pub id: Uuid,
    pub chat_id: Option<Uuid>,
    pub title: String,
    pub body: String,
}

pub async fn uses(conn: &mut PgConnection, user_id: Uuid, message_id: Uuid) -> Result<Vec<Use>> {
    Ok(sqlx::query_as(
        "SELECT coalesce(k.kind, m.kind, 'chat') AS kind, coalesce(k.id, m.id, s.id) AS id, s.chat_id,
                coalesce(m.title, c.title, '') AS title, left(coalesce(k.body, m.body, s.body), 500) AS body
         FROM memory_uses u LEFT JOIN core_memory k ON k.id = u.core_id
         LEFT JOIN memories m ON m.id = u.memory_id
         LEFT JOIN messages s ON s.id = u.source_message_id LEFT JOIN chats c ON c.id = s.chat_id
         WHERE u.user_id = $1 AND u.message_id = $2 ORDER BY k.id IS NULL, m.id IS NULL, 2",
    )
    .bind(user_id)
    .bind(message_id)
    .fetch_all(conn)
    .await?)
}
