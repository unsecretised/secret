//! Instruction packs that the assistant loads when it needs them.

use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Skill {
    pub user_id: Uuid,
    /// Only for this profile, if set.
    pub profile_id: Option<Uuid>,
    pub name: String,
    pub description: String,
    pub body: String,
    pub enabled: bool,
    /// Who wrote the current text: `user` or `agent`.
    pub author: String,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

pub async fn list(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Skill>> {
    let query = sqlx::query_as("SELECT * FROM skills WHERE user_id = $1 ORDER BY name");
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

pub async fn get(conn: &mut PgConnection, user_id: Uuid, name: &str) -> Result<Option<Skill>> {
    let query = sqlx::query_as("SELECT * FROM skills WHERE user_id = $1 AND name = $2");
    Ok(query.bind(user_id).bind(name).fetch_optional(conn).await?)
}

/// Adds a skill, or replaces the one with this name.
pub async fn save(conn: &mut PgConnection, s: &Skill) -> Result<Skill> {
    let query = sqlx::query_as(
        "INSERT INTO skills (user_id, profile_id, name, description, body, enabled, author)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (user_id, name) DO UPDATE SET profile_id = excluded.profile_id,
            description = excluded.description, body = excluded.body, enabled = excluded.enabled,
            author = excluded.author, updated_at = now()
         RETURNING *",
    );
    let query = query
        .bind(s.user_id)
        .bind(s.profile_id)
        .bind(&s.name)
        .bind(&s.description)
        .bind(&s.body)
        .bind(s.enabled)
        .bind(&s.author);
    Ok(query.fetch_one(conn).await?)
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, name: &str) -> Result<bool> {
    let done = sqlx::query("DELETE FROM skills WHERE user_id = $1 AND name = $2")
        .bind(user_id)
        .bind(name)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}
