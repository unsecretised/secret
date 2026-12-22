//! Links that show a file or a chat to everyone who has them.

use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Share {
    pub id: Uuid,
    pub user_id: Uuid,
    pub token_hash: Vec<u8>,
    pub name: String,
    pub artifact_id: Option<Uuid>,
    pub artifact_version: Option<i32>,
    pub chat_id: Option<Uuid>,
    /// Of a chat: what is shown.
    pub content: Option<Value>,
    pub password: Option<Vec<u8>>,
    pub expires_at: Option<OffsetDateTime>,
    pub max_uses: Option<i32>,
    pub uses: i32,
    pub created_at: OffsetDateTime,
}

pub async fn insert(conn: &mut PgConnection, s: &Share) -> Result<()> {
    sqlx::query(
        "INSERT INTO shares (id, user_id, token_hash, name, artifact_id, artifact_version, chat_id, content,
            password, expires_at, max_uses)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(s.id)
    .bind(s.user_id)
    .bind(&s.token_hash)
    .bind(&s.name)
    .bind(s.artifact_id)
    .bind(s.artifact_version)
    .bind(s.chat_id)
    .bind(&s.content)
    .bind(&s.password)
    .bind(s.expires_at)
    .bind(s.max_uses)
    .execute(conn)
    .await?;
    Ok(())
}

/// Newest first, also those that no longer work.
pub async fn list(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Share>> {
    let query = sqlx::query_as("SELECT * FROM shares WHERE user_id = $1 ORDER BY id DESC");
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// If it still works. Needs `begin_system`.
pub async fn by_token(conn: &mut PgConnection, hash: &[u8]) -> Result<Option<Share>> {
    let query = sqlx::query_as(
        "SELECT * FROM shares WHERE token_hash = $1 AND (expires_at IS NULL OR expires_at > now())
            AND (max_uses IS NULL OR uses < max_uses)",
    );
    Ok(query.bind(hash).fetch_optional(conn).await?)
}

/// False if it was used up in the meantime.
pub async fn count_use(conn: &mut PgConnection, id: Uuid) -> Result<bool> {
    let query = sqlx::query(
        "UPDATE shares SET uses = uses + 1 WHERE id = $1 AND (max_uses IS NULL OR uses < max_uses)",
    );
    Ok(query.bind(id).execute(conn).await?.rows_affected() > 0)
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let query = sqlx::query("DELETE FROM shares WHERE user_id = $1 AND id = $2");
    let done = query.bind(user_id).bind(id).execute(conn).await?;
    Ok(done.rows_affected() > 0)
}
