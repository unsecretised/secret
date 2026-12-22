//! Programs that Secret keeps running.

use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Service {
    pub id: Uuid,
    pub user_id: Uuid,
    pub profile_id: Option<Uuid>,
    pub name: String,
    pub command: String,
    pub directory: Option<String>,
    pub env: Option<Vec<u8>>,
    pub port: Option<i32>,
    pub health_path: Option<String>,
    /// `always`, `on_failure`, or `never`.
    pub restart: String,
    pub enabled: bool,
    pub permissions: Vec<String>,
    /// `stopped`, `running`, `waiting` (to be started again), or `failed`.
    pub state: String,
    pub error: Option<String>,
    pub restarts: i32,
    pub command_id: Option<Uuid>,
    pub created_at: OffsetDateTime,
    /// When someone last changed, started, or stopped it.
    pub updated_at: OffsetDateTime,
}

pub async fn list(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Service>> {
    let query = sqlx::query_as("SELECT * FROM services WHERE user_id = $1 ORDER BY id");
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// Everyone's that should be running.
pub async fn enabled(conn: &mut PgConnection) -> Result<Vec<Service>> {
    let query = sqlx::query_as("SELECT * FROM services WHERE enabled ORDER BY id");
    Ok(query.fetch_all(conn).await?)
}

pub async fn ports(conn: &mut PgConnection) -> Result<Vec<i32>> {
    let query = sqlx::query_scalar("SELECT port FROM services WHERE port IS NOT NULL");
    Ok(query.fetch_all(conn).await?)
}

/// Adds it, or replaces the one with this id.
pub async fn save(conn: &mut PgConnection, s: &Service) -> Result<Service> {
    Ok(sqlx::query_as(
        "INSERT INTO services (id, user_id, profile_id, name, command, directory, env, port, health_path,
            restart, enabled, permissions)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
         ON CONFLICT (id) DO UPDATE SET profile_id = excluded.profile_id, name = excluded.name,
            command = excluded.command, directory = excluded.directory, env = excluded.env,
            port = excluded.port, health_path = excluded.health_path, restart = excluded.restart,
            enabled = excluded.enabled, permissions = excluded.permissions, restarts = 0, error = NULL,
            updated_at = clock_timestamp()
         RETURNING *",
    )
    .bind(s.id)
    .bind(s.user_id)
    .bind(s.profile_id)
    .bind(&s.name)
    .bind(&s.command)
    .bind(&s.directory)
    .bind(&s.env)
    .bind(s.port)
    .bind(&s.health_path)
    .bind(&s.restart)
    .bind(s.enabled)
    .bind(&s.permissions)
    .fetch_one(conn)
    .await?)
}

/// Starts it, again if it is running, or stops it.
pub async fn enable(conn: &mut PgConnection, id: Uuid, enabled: bool) -> Result<()> {
    sqlx::query(
        "UPDATE services SET enabled = $2, restarts = 0, error = NULL, updated_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(id)
    .bind(enabled)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn set_state(
    conn: &mut PgConnection,
    id: Uuid,
    state: &str,
    error: Option<&str>,
    restarts: i32,
    command_id: Option<Uuid>,
) -> Result<()> {
    sqlx::query(
        "UPDATE services SET state = $2, error = $3, restarts = $4, command_id = coalesce($5, command_id)
         WHERE id = $1",
    )
    .bind(id)
    .bind(state)
    .bind(error)
    .bind(restarts)
    .bind(command_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Settles what an earlier server left.
pub async fn forget_states(conn: &mut PgConnection) -> Result<()> {
    let query = "UPDATE services SET state = 'stopped' WHERE state IN ('running', 'waiting')";
    sqlx::query(query).execute(conn).await?;
    Ok(())
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let query = sqlx::query("DELETE FROM services WHERE user_id = $1 AND id = $2");
    let done = query.bind(user_id).bind(id).execute(conn).await?;
    Ok(done.rows_affected() > 0)
}
