//! What is known about users' files. Their contents are on disk.

use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Artifact {
    pub id: Uuid,
    pub user_id: Uuid,
    pub profile_id: Option<Uuid>,
    /// Where it was made.
    pub chat_id: Option<Uuid>,
    pub name: String,
    pub media_type: String,
    /// The latest. Starts at 1.
    pub version: i32,
    /// Of the latest version.
    pub size_bytes: i64,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, FromRow)]
pub struct Version {
    pub version: i32,
    pub size_bytes: i64,
    pub sha256: String,
    /// `user` or `assistant`.
    pub author: String,
    pub created_at: OffsetDateTime,
}

pub struct NewVersion {
    pub size_bytes: i64,
    pub sha256: String,
    pub author: String,
}

/// Adds an artifact with no contents. Follow it with [`add_version`].
pub async fn insert(
    conn: &mut PgConnection,
    id: Uuid,
    user_id: Uuid,
    profile_id: Option<Uuid>,
    chat_id: Option<Uuid>,
    name: &str,
    media_type: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO artifacts (id, user_id, profile_id, chat_id, name, media_type)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(user_id)
    .bind(profile_id)
    .bind(chat_id)
    .bind(name)
    .bind(media_type)
    .execute(conn)
    .await?;
    Ok(())
}

/// `None` if there is no such artifact.
pub async fn add_version(
    conn: &mut PgConnection,
    user_id: Uuid,
    id: Uuid,
    new: &NewVersion,
) -> Result<Option<Artifact>> {
    let artifact: Option<Artifact> = sqlx::query_as(
        "UPDATE artifacts SET version = version + 1, size_bytes = $3, updated_at = now()
         WHERE user_id = $1 AND id = $2 RETURNING *",
    )
    .bind(user_id)
    .bind(id)
    .bind(new.size_bytes)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(artifact) = artifact else {
        return Ok(None);
    };
    sqlx::query(
        "INSERT INTO artifact_versions (artifact_id, version, user_id, size_bytes, sha256, author)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(artifact.version)
    .bind(user_id)
    .bind(new.size_bytes)
    .bind(&new.sha256)
    .bind(&new.author)
    .execute(conn)
    .await?;
    Ok(Some(artifact))
}

/// Newest first. `view` is a profile, and whether to add those of none.
pub async fn list(
    conn: &mut PgConnection,
    user_id: Uuid,
    view: Option<(Option<Uuid>, bool)>,
    search: Option<&str>,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Artifact>> {
    let (profile_id, global) = view.unwrap_or((None, false));
    let query = sqlx::query_as(
        "SELECT * FROM artifacts WHERE user_id = $1
            AND (NOT $2 OR profile_id IS NOT DISTINCT FROM $3 OR ($4 AND profile_id IS NULL))
            AND ($5::text IS NULL OR strpos(lower(name), lower($5)) > 0)
            AND ($6::uuid IS NULL OR id < $6)
         ORDER BY id DESC LIMIT $7",
    );
    let query = query
        .bind(user_id)
        .bind(view.is_some())
        .bind(profile_id)
        .bind(global)
        .bind(search)
        .bind(before)
        .bind(limit);
    Ok(query.fetch_all(conn).await?)
}

pub async fn get(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Option<Artifact>> {
    let query = sqlx::query_as("SELECT * FROM artifacts WHERE user_id = $1 AND id = $2");
    Ok(query.bind(user_id).bind(id).fetch_optional(conn).await?)
}

/// Newest first.
pub async fn versions(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Vec<Version>> {
    let query = sqlx::query_as(
        "SELECT version, size_bytes, sha256, author, created_at FROM artifact_versions
         WHERE user_id = $1 AND artifact_id = $2 ORDER BY version DESC",
    );
    Ok(query.bind(user_id).bind(id).fetch_all(conn).await?)
}

pub async fn rename(
    conn: &mut PgConnection,
    user_id: Uuid,
    id: Uuid,
    name: &str,
    media_type: &str,
) -> Result<Option<Artifact>> {
    let query = sqlx::query_as(
        "UPDATE artifacts SET name = $3, media_type = $4, updated_at = now()
         WHERE user_id = $1 AND id = $2 RETURNING *",
    );
    let query = query.bind(user_id).bind(id).bind(name).bind(media_type);
    Ok(query.fetch_optional(conn).await?)
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<()> {
    sqlx::query("DELETE FROM artifacts WHERE user_id = $1 AND id = $2")
        .bind(user_id)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// All versions together.
pub async fn bytes_used(conn: &mut PgConnection, user_id: Uuid) -> Result<i64> {
    let query = sqlx::query_scalar(
        "SELECT coalesce(sum(size_bytes), 0)::bigint FROM artifact_versions WHERE user_id = $1",
    );
    Ok(query.bind(user_id).fetch_one(conn).await?)
}
