//! Model endpoints, their models, and which model does which job.

use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Endpoint {
    pub id: Uuid,
    /// `None` if shared with everyone.
    pub user_id: Option<Uuid>,
    pub name: String,
    pub base_url: String,
    pub is_local: bool,
    pub allow_private: bool,
    pub max_concurrent: i32,
    /// Encrypted.
    pub api_key: Option<Vec<u8>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Model {
    pub id: Uuid,
    pub endpoint_id: Uuid,
    pub user_id: Option<Uuid>,
    pub name: String,
    pub context_length: Option<i32>,
    pub capabilities: Vec<String>,
    pub edited: bool,
    pub available: bool,
}

/// Inserts or replaces. Fails with a unique violation if the name is taken.
pub async fn save_endpoint(conn: &mut PgConnection, e: &Endpoint) -> Result<()> {
    sqlx::query(
        "INSERT INTO endpoints
            (id, user_id, name, base_url, is_local, allow_private, max_concurrent, api_key)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (id) DO UPDATE SET name = excluded.name, base_url = excluded.base_url,
            is_local = excluded.is_local, allow_private = excluded.allow_private,
            max_concurrent = excluded.max_concurrent, api_key = excluded.api_key",
    )
    .bind(e.id)
    .bind(e.user_id)
    .bind(&e.name)
    .bind(&e.base_url)
    .bind(e.is_local)
    .bind(e.allow_private)
    .bind(e.max_concurrent)
    .bind(&e.api_key)
    .execute(conn)
    .await?;
    Ok(())
}

/// Your own endpoints and the shared ones. Row-level security decides.
pub async fn endpoints(conn: &mut PgConnection) -> Result<Vec<Endpoint>> {
    Ok(sqlx::query_as("SELECT * FROM endpoints ORDER BY id")
        .fetch_all(conn)
        .await?)
}

pub async fn endpoint(conn: &mut PgConnection, id: Uuid) -> Result<Option<Endpoint>> {
    Ok(sqlx::query_as("SELECT * FROM endpoints WHERE id = $1")
        .bind(id)
        .fetch_optional(conn)
        .await?)
}

pub async fn delete_endpoint(conn: &mut PgConnection, id: Uuid) -> Result<bool> {
    let done = sqlx::query("DELETE FROM endpoints WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether any key is stored that the current master key must be able to open.
/// Needs `begin_system`.
pub async fn any_sealed(conn: &mut PgConnection) -> Result<bool> {
    // Every column that the vault has encrypted.
    let query = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM endpoints WHERE api_key IS NOT NULL)
             OR EXISTS (SELECT 1 FROM mcp_servers WHERE secrets IS NOT NULL OR sign_in IS NOT NULL)
             OR EXISTS (SELECT 1 FROM webhooks WHERE secret IS NOT NULL)
             OR EXISTS (SELECT 1 FROM services WHERE env IS NOT NULL)
             OR EXISTS (SELECT 1 FROM secrets)
             OR EXISTS (SELECT 1 FROM server_secrets)",
    );
    Ok(query.fetch_one(conn).await?)
}

/// Records what an endpoint offers now: (name, context length, capabilities).
/// Models that are gone are kept but marked unavailable.
pub async fn record_models(
    conn: &mut PgConnection,
    endpoint: &Endpoint,
    found: &[(String, Option<i32>, Vec<String>)],
) -> Result<()> {
    let names: Vec<&str> = found.iter().map(|(name, ..)| name.as_str()).collect();
    sqlx::query(
        "UPDATE models SET available = false WHERE endpoint_id = $1 AND NOT name = ANY($2)",
    )
    .bind(endpoint.id)
    .bind(names)
    .execute(&mut *conn)
    .await?;
    for (name, context_length, capabilities) in found {
        sqlx::query(
            "INSERT INTO models (id, endpoint_id, user_id, name, context_length, capabilities)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (endpoint_id, name) DO UPDATE SET available = true,
                context_length = CASE WHEN models.edited THEN models.context_length
                    ELSE coalesce(excluded.context_length, models.context_length) END,
                capabilities = CASE WHEN models.edited THEN models.capabilities
                    ELSE excluded.capabilities END",
        )
        .bind(Uuid::now_v7())
        .bind(endpoint.id)
        .bind(endpoint.user_id)
        .bind(name)
        .bind(context_length)
        .bind(capabilities)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

pub async fn models(conn: &mut PgConnection) -> Result<Vec<Model>> {
    Ok(
        sqlx::query_as("SELECT * FROM models ORDER BY endpoint_id, name")
            .fetch_all(conn)
            .await?,
    )
}

pub async fn model(conn: &mut PgConnection, id: Uuid) -> Result<Option<Model>> {
    Ok(sqlx::query_as("SELECT * FROM models WHERE id = $1")
        .bind(id)
        .fetch_optional(conn)
        .await?)
}

pub async fn edit_model(
    conn: &mut PgConnection,
    id: Uuid,
    context_length: Option<i32>,
    capabilities: &[String],
) -> Result<bool> {
    let done = sqlx::query(
        "UPDATE models SET context_length = $2, capabilities = $3, edited = true WHERE id = $1",
    )
    .bind(id)
    .bind(context_length)
    .bind(capabilities)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// The models assigned to `role` by `user_id`, or shared if `None`.
pub async fn role(conn: &mut PgConnection, user_id: Option<Uuid>, role: &str) -> Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT model_id FROM model_roles
         WHERE user_id IS NOT DISTINCT FROM $1 AND role = $2 ORDER BY position",
    )
    .bind(user_id)
    .bind(role)
    .fetch_all(conn)
    .await?)
}

pub async fn set_role(
    conn: &mut PgConnection,
    user_id: Option<Uuid>,
    role: &str,
    models: &[Uuid],
) -> Result<()> {
    sqlx::query("DELETE FROM model_roles WHERE user_id IS NOT DISTINCT FROM $1 AND role = $2")
        .bind(user_id)
        .bind(role)
        .execute(&mut *conn)
        .await?;
    for (position, model_id) in models.iter().enumerate() {
        sqlx::query(
            "INSERT INTO model_roles (user_id, role, position, model_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(user_id)
        .bind(role)
        .bind(position as i32)
        .bind(model_id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}
