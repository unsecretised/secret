//! Profiles, and the memory that is always in the prompt.

use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Profile {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub description: String,
    pub model_id: Option<Uuid>,
    pub uses_global_memory: bool,
    pub tools: Option<Vec<String>>,
    pub skills: Option<Vec<String>>,
    pub mcp_servers: Option<Vec<String>>,
    pub created_at: OffsetDateTime,
}

/// Inserts or replaces. Fails with a unique violation if the name is taken.
pub async fn save(conn: &mut PgConnection, p: &Profile) -> Result<()> {
    sqlx::query(
        "INSERT INTO profiles (id, user_id, name, description, model_id, uses_global_memory, tools, skills, mcp_servers)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (id) DO UPDATE SET name = excluded.name, description = excluded.description,
            model_id = excluded.model_id, uses_global_memory = excluded.uses_global_memory,
            tools = excluded.tools, skills = excluded.skills, mcp_servers = excluded.mcp_servers",
    )
    .bind(p.id)
    .bind(p.user_id)
    .bind(&p.name)
    .bind(&p.description)
    .bind(p.model_id)
    .bind(p.uses_global_memory)
    .bind(&p.tools)
    .bind(&p.skills)
    .bind(&p.mcp_servers)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn list(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Profile>> {
    Ok(
        sqlx::query_as("SELECT * FROM profiles WHERE user_id = $1 ORDER BY id")
            .bind(user_id)
            .fetch_all(conn)
            .await?,
    )
}

pub async fn get(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Option<Profile>> {
    Ok(
        sqlx::query_as("SELECT * FROM profiles WHERE user_id = $1 AND id = $2")
            .bind(user_id)
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

/// The profile's chats.
pub async fn chats(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Vec<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM chats WHERE user_id = $1 AND profile_id = $2")
            .bind(user_id)
            .bind(id)
            .fetch_all(conn)
            .await?,
    )
}

/// Deletes a profile with its memory and settings. Fails if it has chats.
pub async fn delete(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    sqlx::query("DELETE FROM settings WHERE user_id = $1 AND scope = 'profile' AND scope_id = $2")
        .bind(user_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    let done = sqlx::query("DELETE FROM profiles WHERE user_id = $1 AND id = $2")
        .bind(user_id)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Values stored for this profile itself.
pub async fn settings(
    conn: &mut PgConnection,
    user_id: Uuid,
    id: Uuid,
) -> Result<Vec<(String, serde_json::Value)>> {
    Ok(sqlx::query_as(
        "SELECT key, value FROM settings
         WHERE user_id = $1 AND scope = 'profile' AND scope_id = $2 ORDER BY key",
    )
    .bind(user_id)
    .bind(id)
    .fetch_all(conn)
    .await?)
}

/// One version of a core memory document.
#[derive(Debug, Clone, FromRow)]
pub struct Core {
    pub id: Uuid,
    pub user_id: Uuid,
    pub profile_id: Option<Uuid>,
    /// `soul` or `rules`.
    pub kind: String,
    pub body: String,
    /// `user` or `agent`.
    pub author: String,
    pub created_at: OffsetDateTime,
}

pub async fn add_core(
    conn: &mut PgConnection,
    user_id: Uuid,
    profile_id: Option<Uuid>,
    kind: &str,
    body: &str,
    author: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO core_memory (id, user_id, profile_id, kind, body, author)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(user_id)
    .bind(profile_id)
    .bind(kind)
    .bind(body)
    .bind(author)
    .execute(conn)
    .await?;
    Ok(())
}

/// The current version of each document, for exactly this profile or for none.
pub async fn core(
    conn: &mut PgConnection,
    user_id: Uuid,
    profile_id: Option<Uuid>,
) -> Result<Vec<Core>> {
    Ok(sqlx::query_as(
        "SELECT DISTINCT ON (kind) * FROM core_memory
         WHERE user_id = $1 AND profile_id IS NOT DISTINCT FROM $2 ORDER BY kind, id DESC",
    )
    .bind(user_id)
    .bind(profile_id)
    .fetch_all(conn)
    .await?)
}

/// Versions, newest first, older than `before` if given.
pub async fn core_history(
    conn: &mut PgConnection,
    user_id: Uuid,
    profile_id: Option<Uuid>,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Core>> {
    Ok(sqlx::query_as(
        "SELECT * FROM core_memory
         WHERE user_id = $1 AND profile_id IS NOT DISTINCT FROM $2 AND ($3::uuid IS NULL OR id < $3)
         ORDER BY id DESC LIMIT $4",
    )
    .bind(user_id)
    .bind(profile_id)
    .bind(before)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}
