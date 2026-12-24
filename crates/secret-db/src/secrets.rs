//! Values that users keep for code to use.

use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Clone, FromRow)]
pub struct Secret {
    pub id: Uuid,
    pub user_id: Uuid,
    /// Only for this profile, if set.
    pub profile_id: Option<Uuid>,
    pub name: String,
    pub description: String,
    /// Encrypted.
    pub value: Vec<u8>,
    /// May be used without asking.
    pub allow: bool,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

pub async fn list(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Secret>> {
    let query = sqlx::query_as("SELECT * FROM secrets WHERE user_id = $1 ORDER BY name");
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// Adds a secret, or replaces the one with this id.
pub async fn save(conn: &mut PgConnection, s: &Secret) -> Result<Secret> {
    let query = sqlx::query_as(
        "INSERT INTO secrets (id, user_id, profile_id, name, description, value, allow)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (id) DO UPDATE SET profile_id = excluded.profile_id,
            description = excluded.description, value = excluded.value, allow = excluded.allow,
            updated_at = now()
         RETURNING *",
    );
    let query = query
        .bind(s.id)
        .bind(s.user_id)
        .bind(s.profile_id)
        .bind(&s.name)
        .bind(&s.description)
        .bind(&s.value)
        .bind(s.allow);
    Ok(query.fetch_one(conn).await?)
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, name: &str) -> Result<bool> {
    let query = sqlx::query("DELETE FROM secrets WHERE user_id = $1 AND name = $2");
    let done = query.bind(user_id).bind(name).execute(conn).await?;
    Ok(done.rows_affected() > 0)
}
