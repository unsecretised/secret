//! Storage for setting values and their history. Validation and permissions
//! live in `secret-settings`; row-level security here is the second layer.

use secret_types::Scope;
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

/// One place a setting can be stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub scope: Scope,
    /// The user, profile, or chat. Nil for system scope.
    pub scope_id: Uuid,
    /// Owner of the row. `None` for system scope.
    pub user_id: Option<Uuid>,
}

impl Target {
    pub const SYSTEM: Target = Target {
        scope: Scope::System,
        scope_id: Uuid::nil(),
        user_id: None,
    };

    pub fn user(id: Uuid) -> Self {
        Target {
            scope: Scope::User,
            scope_id: id,
            user_id: Some(id),
        }
    }

    pub fn profile(id: Uuid, owner: Uuid) -> Self {
        Target {
            scope: Scope::Profile,
            scope_id: id,
            user_id: Some(owner),
        }
    }

    pub fn chat(id: Uuid, owner: Uuid) -> Self {
        Target {
            scope: Scope::Chat,
            scope_id: id,
            user_id: Some(owner),
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct Change {
    pub id: Uuid,
    pub seq: i64,
    pub key: String,
    pub scope: String,
    pub scope_id: Uuid,
    pub user_id: Option<Uuid>,
    pub old_value: Option<Value>,
    pub new_value: Option<Value>,
    pub actor_id: Option<Uuid>,
    pub undo_of: Option<Uuid>,
    pub created_at: OffsetDateTime,
}

/// Serialises writers of one setting until the transaction ends.
pub async fn lock(conn: &mut PgConnection, key: &str, target: &Target) -> Result<()> {
    let name = format!(
        "setting:{key}:{}:{}",
        target.scope.as_str(),
        target.scope_id
    );
    crate::lock(conn, &name).await
}

pub async fn get(conn: &mut PgConnection, key: &str, target: &Target) -> Result<Option<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT value FROM settings WHERE key = $1 AND scope = $2 AND scope_id = $3",
    )
    .bind(key)
    .bind(target.scope.as_str())
    .bind(target.scope_id)
    .fetch_optional(conn)
    .await?)
}

/// Every stored value at any of `scope_ids`, as (key, scope, value).
pub async fn all_for(
    conn: &mut PgConnection,
    scope_ids: &[Uuid],
) -> Result<Vec<(String, String, Value)>> {
    Ok(
        sqlx::query_as("SELECT key, scope, value FROM settings WHERE scope_id = ANY($1)")
            .bind(scope_ids)
            .fetch_all(conn)
            .await?,
    )
}

/// Stores `new` (or removes the row if `None`) and appends to the history.
pub async fn write(
    conn: &mut PgConnection,
    key: &str,
    target: &Target,
    old: Option<&Value>,
    new: Option<&Value>,
    actor_id: Option<Uuid>,
    undo_of: Option<Uuid>,
) -> Result<Uuid> {
    let scope = target.scope.as_str();
    match new {
        Some(value) => {
            sqlx::query(
                "INSERT INTO settings (key, scope, scope_id, user_id, value)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (key, scope, scope_id)
                 DO UPDATE SET value = excluded.value, updated_at = now()",
            )
            .bind(key)
            .bind(scope)
            .bind(target.scope_id)
            .bind(target.user_id)
            .bind(value)
            .execute(&mut *conn)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM settings WHERE key = $1 AND scope = $2 AND scope_id = $3")
                .bind(key)
                .bind(scope)
                .bind(target.scope_id)
                .execute(&mut *conn)
                .await?;
        }
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO setting_changes
            (id, key, scope, scope_id, user_id, old_value, new_value, actor_id, undo_of)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(key)
    .bind(scope)
    .bind(target.scope_id)
    .bind(target.user_id)
    .bind(old)
    .bind(new)
    .bind(actor_id)
    .bind(undo_of)
    .execute(conn)
    .await?;
    Ok(id)
}

pub async fn change(conn: &mut PgConnection, id: Uuid) -> Result<Option<Change>> {
    Ok(
        sqlx::query_as("SELECT * FROM setting_changes WHERE id = $1")
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

pub async fn latest_change(
    conn: &mut PgConnection,
    key: &str,
    target: &Target,
) -> Result<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM setting_changes
         WHERE key = $1 AND scope = $2 AND scope_id = $3 ORDER BY seq DESC LIMIT 1",
    )
    .bind(key)
    .bind(target.scope.as_str())
    .bind(target.scope_id)
    .fetch_optional(conn)
    .await?)
}

/// Newest first, starting below `before` if given.
pub async fn changes(
    conn: &mut PgConnection,
    before: Option<i64>,
    limit: i64,
) -> Result<Vec<Change>> {
    Ok(sqlx::query_as(
        "SELECT * FROM setting_changes WHERE seq < coalesce($1, 9223372036854775807)
         ORDER BY seq DESC LIMIT $2",
    )
    .bind(before)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}
