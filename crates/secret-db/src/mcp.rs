//! MCP servers that users connect.

use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct McpServer {
    pub id: Uuid,
    pub user_id: Uuid,
    /// Only for this profile, if set.
    pub profile_id: Option<Uuid>,
    pub name: String,
    pub enabled: bool,
    /// Either this, for one that runs here, or `url`.
    pub command: Option<String>,
    pub url: Option<String>,
    /// Encrypted: environment variables or headers, as JSON.
    pub secrets: Option<Vec<u8>>,
    /// Encrypted.
    pub sign_in: Option<Vec<u8>>,
    /// `allow` or `ask`, for tools without a rule of their own.
    pub policy: String,
    /// What it had when last connected.
    pub tools: Value,
    pub error: Option<String>,
    pub checked_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

pub async fn list(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<McpServer>> {
    let query = sqlx::query_as("SELECT * FROM mcp_servers WHERE user_id = $1 ORDER BY name");
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// Adds a server, or replaces the one with this id.
pub async fn save(conn: &mut PgConnection, s: &McpServer) -> Result<McpServer> {
    let query = sqlx::query_as(
        "INSERT INTO mcp_servers (id, user_id, profile_id, name, enabled, command, url, secrets, sign_in, policy, tools)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT (id) DO UPDATE SET profile_id = excluded.profile_id, enabled = excluded.enabled,
            command = excluded.command, url = excluded.url, secrets = excluded.secrets,
            sign_in = excluded.sign_in, policy = excluded.policy, tools = excluded.tools,
            error = NULL, updated_at = now()
         RETURNING *",
    );
    let query = query
        .bind(s.id)
        .bind(s.user_id)
        .bind(s.profile_id)
        .bind(&s.name)
        .bind(s.enabled)
        .bind(&s.command)
        .bind(&s.url)
        .bind(&s.secrets)
        .bind(&s.sign_in)
        .bind(&s.policy)
        .bind(&s.tools);
    Ok(query.fetch_one(conn).await?)
}

pub async fn delete(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    let query = sqlx::query("DELETE FROM mcp_servers WHERE id = $1");
    query.bind(id).execute(conn).await?;
    Ok(())
}

/// What came of connecting. Without `tools`, those known stay.
pub async fn checked(
    conn: &mut PgConnection,
    id: Uuid,
    tools: Option<&Value>,
    error: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "UPDATE mcp_servers SET tools = coalesce($2, tools), error = $3, checked_at = now() WHERE id = $1",
    )
    .bind(id)
    .bind(tools)
    .bind(error)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn sign_in(conn: &mut PgConnection, id: Uuid) -> Result<Option<Vec<u8>>> {
    let query = sqlx::query_scalar("SELECT sign_in FROM mcp_servers WHERE id = $1");
    let found: Option<Option<Vec<u8>>> = query.bind(id).fetch_optional(conn).await?;
    Ok(found.flatten())
}

pub async fn set_sign_in(conn: &mut PgConnection, id: Uuid, sealed: Option<&[u8]>) -> Result<()> {
    let query = sqlx::query("UPDATE mcp_servers SET sign_in = $2 WHERE id = $1");
    query.bind(id).bind(sealed).execute(conn).await?;
    Ok(())
}

/// The tools a chat has found by searching.
pub async fn loaded_tools(conn: &mut PgConnection, chat_id: Uuid) -> Result<Vec<String>> {
    let query = sqlx::query_scalar("SELECT loaded_tools FROM chats WHERE id = $1");
    let found: Option<Vec<String>> = query.bind(chat_id).fetch_optional(conn).await?;
    Ok(found.unwrap_or_default())
}

pub async fn load_tools(conn: &mut PgConnection, chat_id: Uuid, names: &[String]) -> Result<()> {
    let query = sqlx::query("UPDATE chats SET loaded_tools = $2 WHERE id = $1");
    query.bind(chat_id).bind(names).execute(conn).await?;
    Ok(())
}
