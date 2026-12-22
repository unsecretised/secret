use secret_types::Actor;
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

/// Appends an audit entry in the caller's transaction, so an action and its
/// record are committed together.
pub async fn record(
    conn: &mut PgConnection,
    actor: &Actor,
    action: &str,
    target: &str,
    detail: Value,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO audit_log (id, actor_id, action, target, detail) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(actor.user_id)
    .bind(action)
    .bind(target)
    .bind(detail)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(Debug, FromRow)]
pub struct Entry {
    pub id: Uuid,
    pub seq: i64,
    pub actor_id: Option<Uuid>,
    pub action: String,
    pub target: String,
    pub detail: Value,
    pub created_at: OffsetDateTime,
}

/// Newest first. `action` may also be the part before the dot. Row-level
/// security shows others' entries only to those who configure the system.
pub async fn list(
    conn: &mut PgConnection,
    action: Option<&str>,
    actor_id: Option<Uuid>,
    before: Option<i64>,
    limit: i64,
) -> Result<Vec<Entry>> {
    Ok(sqlx::query_as(
        "SELECT * FROM audit_log
         WHERE ($1::text IS NULL OR action = $1 OR starts_with(action, $1 || '.'))
           AND ($2::uuid IS NULL OR actor_id = $2) AND ($3::bigint IS NULL OR seq < $3)
         ORDER BY seq DESC LIMIT $4",
    )
    .bind(action)
    .bind(actor_id)
    .bind(before)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}
