//! Commands, approvals, and the rules for using tools.

use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Result, notifications};

// ---- Commands ----

#[derive(Debug, Clone, FromRow)]
pub struct Command {
    pub id: Uuid,
    pub user_id: Uuid,
    pub chat_id: Option<Uuid>,
    pub tool: String,
    pub command: String,
    /// `host` or `sandbox`.
    pub place: String,
    pub background: bool,
    /// `running`, `ended`, `stopped`, `timed_out`, `failed`, or `interrupted`.
    pub state: String,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub error: Option<String>,
    pub output_bytes: i64,
    pub output_cut: bool,
    pub permissions: Vec<String>,
    pub started_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
}

pub async fn add_command(conn: &mut PgConnection, c: &Command) -> Result<()> {
    sqlx::query(
        "INSERT INTO commands (id, user_id, chat_id, tool, command, place, background, state, delivered, permissions)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'running', NOT $7, $8)",
    )
    .bind(c.id)
    .bind(c.user_id)
    .bind(c.chat_id)
    .bind(&c.tool)
    .bind(&c.command)
    .bind(&c.place)
    .bind(c.background)
    .bind(&c.permissions)
    .execute(conn)
    .await?;
    Ok(())
}

/// Saves how a command ended.
pub async fn end_command(conn: &mut PgConnection, c: &Command) -> Result<()> {
    sqlx::query(
        "UPDATE commands SET state = $2, exit_code = $3, signal = $4, error = $5, output_bytes = $6,
            output_cut = $7, finished_at = now() WHERE id = $1 AND state = 'running'",
    )
    .bind(c.id)
    .bind(&c.state)
    .bind(c.exit_code)
    .bind(c.signal)
    .bind(&c.error)
    .bind(c.output_bytes)
    .bind(c.output_cut)
    .execute(&mut *conn)
    .await?;
    // Someone who stopped it knows, and services are not jobs.
    let told = ["ended", "failed", "timed_out"].contains(&c.state.as_str());
    if c.background && c.chat_id.is_some() && told {
        let how = match (c.state.as_str(), c.exit_code) {
            ("ended", Some(0)) => "Finished",
            ("timed_out", _) => "Stopped after its time limit",
            _ => "Failed",
        };
        let command: String = c.command.chars().take(300).collect();
        let new = notifications::New {
            user_id: c.user_id,
            key: &format!("command:{}", c.id),
            event: "job_finished",
            title: None,
            body: &format!("{how}: {command}"),
            chat_id: c.chat_id,
            run_id: None,
        };
        notifications::add(conn, &new).await?;
    }
    Ok(())
}

pub async fn command(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Option<Command>> {
    Ok(
        sqlx::query_as("SELECT * FROM commands WHERE user_id = $1 AND id = $2")
            .bind(user_id)
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

/// Newest first.
pub async fn commands(
    conn: &mut PgConnection,
    user_id: Uuid,
    chat_id: Option<Uuid>,
    running: Option<bool>,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Command>> {
    Ok(sqlx::query_as(
        "SELECT * FROM commands WHERE user_id = $1 AND ($2::uuid IS NULL OR chat_id = $2)
            AND ($3::boolean IS NULL OR (state = 'running') = $3) AND ($4::uuid IS NULL OR id < $4)
         ORDER BY id DESC LIMIT $5",
    )
    .bind(user_id)
    .bind(chat_id)
    .bind(running)
    .bind(before)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// Marks what was running when the server last stopped. Needs `begin_system`.
pub async fn interrupt_commands(conn: &mut PgConnection) -> Result<u64> {
    let done = sqlx::query(
        "UPDATE commands SET state = 'interrupted', finished_at = now() WHERE state = 'running'",
    )
    .execute(conn)
    .await?;
    Ok(done.rows_affected())
}

/// Finished background commands whose chat is free to hear about it. Needs
/// `begin_system`.
pub async fn undelivered(conn: &mut PgConnection) -> Result<Vec<Command>> {
    Ok(sqlx::query_as(
        "SELECT * FROM commands c WHERE NOT delivered AND state <> 'running' AND chat_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.chat_id = c.chat_id
                            AND r.state IN ('queued', 'running', 'waiting'))
         ORDER BY chat_id, finished_at",
    )
    .fetch_all(conn)
    .await?)
}

pub async fn set_delivered(conn: &mut PgConnection, ids: &[Uuid]) -> Result<()> {
    sqlx::query("UPDATE commands SET delivered = true WHERE id = ANY($1)")
        .bind(ids)
        .execute(conn)
        .await?;
    Ok(())
}

/// Forgets commands that ended over `days` ago, and returns them so that
/// their output can be removed. Needs `begin_system`.
pub async fn forget_commands(conn: &mut PgConnection, days: i64) -> Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "DELETE FROM commands WHERE finished_at < now() - make_interval(days => $1::int) RETURNING id",
    )
    .bind(days)
    .fetch_all(conn)
    .await?)
}

// ---- Approvals ----

#[derive(Debug, Clone, FromRow)]
pub struct Approval {
    pub id: Uuid,
    pub user_id: Uuid,
    pub chat_id: Uuid,
    pub run_id: Uuid,
    pub call_id: String,
    pub tool: String,
    pub arguments: String,
    pub reason: String,
    /// `pending`, `approved`, `denied`, or `cancelled`.
    pub state: String,
    pub note: Option<String>,
    pub created_at: OffsetDateTime,
    pub decided_at: Option<OffsetDateTime>,
}

pub async fn add_approval(conn: &mut PgConnection, a: &Approval) -> Result<()> {
    sqlx::query(
        "INSERT INTO approvals (id, user_id, chat_id, run_id, call_id, tool, arguments, reason)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(a.id)
    .bind(a.user_id)
    .bind(a.chat_id)
    .bind(a.run_id)
    .bind(&a.call_id)
    .bind(&a.tool)
    .bind(&a.arguments)
    .bind(&a.reason)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn approval(
    conn: &mut PgConnection,
    user_id: Uuid,
    id: Uuid,
) -> Result<Option<Approval>> {
    Ok(
        sqlx::query_as("SELECT * FROM approvals WHERE user_id = $1 AND id = $2")
            .bind(user_id)
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

pub async fn run_approvals(conn: &mut PgConnection, run_id: Uuid) -> Result<Vec<Approval>> {
    Ok(
        sqlx::query_as("SELECT * FROM approvals WHERE run_id = $1 ORDER BY id")
            .bind(run_id)
            .fetch_all(conn)
            .await?,
    )
}

/// Oldest first.
pub async fn pending_approvals(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Approval>> {
    Ok(sqlx::query_as(
        "SELECT * FROM approvals WHERE user_id = $1 AND state = 'pending' ORDER BY id LIMIT 200",
    )
    .bind(user_id)
    .fetch_all(conn)
    .await?)
}

/// False if it was already decided.
pub async fn decide(
    conn: &mut PgConnection,
    id: Uuid,
    state: &str,
    note: Option<&str>,
) -> Result<bool> {
    let done = sqlx::query(
        "UPDATE approvals SET state = $2, note = $3, decided_at = now() WHERE id = $1 AND state = 'pending'",
    )
    .bind(id)
    .bind(state)
    .bind(note)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn cancel_approvals(conn: &mut PgConnection, run_id: Uuid) -> Result<()> {
    sqlx::query(
        "UPDATE approvals SET state = 'cancelled', decided_at = now() WHERE run_id = $1 AND state = 'pending'",
    )
    .bind(run_id)
    .execute(conn)
    .await?;
    Ok(())
}

// ---- Policies ----

#[derive(Debug, Clone, FromRow)]
pub struct ToolPolicy {
    pub profile_id: Option<Uuid>,
    pub chat_id: Option<Uuid>,
    pub tool: String,
    /// `allow`, `ask`, or `deny`.
    pub policy: String,
}

/// The user's own, and those of this profile and chat, if given.
pub async fn policies(
    conn: &mut PgConnection,
    user_id: Uuid,
    profile_id: Option<Uuid>,
    chat_id: Option<Uuid>,
) -> Result<Vec<ToolPolicy>> {
    Ok(sqlx::query_as(
        "SELECT profile_id, chat_id, tool, policy FROM tool_policies
         WHERE user_id = $1 AND (profile_id IS NULL OR profile_id = $2) AND (chat_id IS NULL OR chat_id = $3)
         ORDER BY tool",
    )
    .bind(user_id)
    .bind(profile_id)
    .bind(chat_id)
    .fetch_all(conn)
    .await?)
}

/// `None` returns to the default.
pub async fn set_policy(
    conn: &mut PgConnection,
    user_id: Uuid,
    profile_id: Option<Uuid>,
    chat_id: Option<Uuid>,
    tool: &str,
    policy: Option<&str>,
) -> Result<()> {
    let query = match policy {
        Some(_) => {
            "INSERT INTO tool_policies (user_id, profile_id, chat_id, tool, policy) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (user_id, profile_id, chat_id, tool) DO UPDATE SET policy = excluded.policy"
        }
        None => {
            "DELETE FROM tool_policies WHERE user_id = $1 AND profile_id IS NOT DISTINCT FROM $2
                AND chat_id IS NOT DISTINCT FROM $3 AND tool = $4 AND $5::text IS NULL"
        }
    };
    sqlx::query(query)
        .bind(user_id)
        .bind(profile_id)
        .bind(chat_id)
        .bind(tool)
        .bind(policy)
        .execute(conn)
        .await?;
    Ok(())
}

// ---- Custom tools ----

#[derive(Debug, Clone, FromRow)]
pub struct CustomTool {
    pub id: Uuid,
    pub user_id: Uuid,
    pub profile_id: Option<Uuid>,
    pub name: String,
    pub enabled: bool,
    pub version: i32,
    pub description: String,
    pub parameters: Value,
    pub code: String,
    /// Names of those it is given.
    pub secrets: Vec<String>,
    /// Of this version: `user` or `agent`.
    pub author: String,
    pub created_at: OffsetDateTime,
}

macro_rules! select_tools {
    ($clause:literal) => {
        concat!(
            "SELECT t.id, t.user_id, t.profile_id, t.name, t.enabled, v.version, v.description,
                    v.parameters, v.code, v.secrets, v.author, v.created_at
             FROM custom_tools t JOIN custom_tool_versions v ON v.tool_id = t.id WHERE t.user_id = $1 AND ",
            $clause
        )
    };
}

pub async fn custom_tools(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<CustomTool>> {
    Ok(
        sqlx::query_as(select_tools!("v.version = t.version ORDER BY t.name"))
            .bind(user_id)
            .fetch_all(conn)
            .await?,
    )
}

pub async fn custom_tool(
    conn: &mut PgConnection,
    user_id: Uuid,
    name: &str,
) -> Result<Option<CustomTool>> {
    Ok(
        sqlx::query_as(select_tools!("v.version = t.version AND t.name = $2"))
            .bind(user_id)
            .bind(name)
            .fetch_optional(conn)
            .await?,
    )
}

/// Newest first.
pub async fn custom_tool_versions(
    conn: &mut PgConnection,
    user_id: Uuid,
    name: &str,
) -> Result<Vec<CustomTool>> {
    Ok(
        sqlx::query_as(select_tools!("t.name = $2 ORDER BY v.version DESC"))
            .bind(user_id)
            .bind(name)
            .fetch_all(conn)
            .await?,
    )
}

/// Adds a tool, or a new version of the one with this name. Any rule that
/// allowed the old version is dropped, because it was given for other code.
pub async fn save_custom_tool(conn: &mut PgConnection, t: &CustomTool) -> Result<i32> {
    let (id, version): (Uuid, i32) = sqlx::query_as(
        "INSERT INTO custom_tools (id, user_id, profile_id, name) VALUES ($1, $2, $3, $4)
         ON CONFLICT (user_id, name) DO UPDATE SET enabled = true, version =
            (SELECT max(version) + 1 FROM custom_tool_versions WHERE tool_id = custom_tools.id)
         RETURNING id, version",
    )
    .bind(t.id)
    .bind(t.user_id)
    .bind(t.profile_id)
    .bind(&t.name)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO custom_tool_versions (tool_id, version, user_id, description, parameters, code, author, secrets)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(version)
    .bind(t.user_id)
    .bind(&t.description)
    .bind(&t.parameters)
    .bind(&t.code)
    .bind(&t.author)
    .bind(&t.secrets)
    .execute(&mut *conn)
    .await?;
    drop_allowances(conn, t.user_id, &t.name).await?;
    Ok(version)
}

async fn drop_allowances(conn: &mut PgConnection, user_id: Uuid, name: &str) -> Result<()> {
    sqlx::query("DELETE FROM tool_policies WHERE user_id = $1 AND tool = $2 AND policy = 'allow'")
        .bind(user_id)
        .bind(name)
        .execute(conn)
        .await?;
    Ok(())
}

/// Turns a tool on or off, or goes to another of its versions. False if there
/// is no such tool or version.
pub async fn change_custom_tool(
    conn: &mut PgConnection,
    user_id: Uuid,
    name: &str,
    enabled: Option<bool>,
    version: Option<i32>,
) -> Result<bool> {
    let done = sqlx::query(
        "UPDATE custom_tools t SET enabled = coalesce($3, enabled), version = coalesce($4, version)
         WHERE user_id = $1 AND name = $2 AND ($4::int IS NULL OR EXISTS
            (SELECT 1 FROM custom_tool_versions v WHERE v.tool_id = t.id AND v.version = $4))",
    )
    .bind(user_id)
    .bind(name)
    .bind(enabled)
    .bind(version)
    .execute(&mut *conn)
    .await?;
    if version.is_some() {
        drop_allowances(conn, user_id, name).await?;
    }
    Ok(done.rows_affected() > 0)
}

pub async fn delete_custom_tool(
    conn: &mut PgConnection,
    user_id: Uuid,
    name: &str,
) -> Result<bool> {
    drop_allowances(conn, user_id, name).await?;
    let done = sqlx::query("DELETE FROM custom_tools WHERE user_id = $1 AND name = $2")
        .bind(user_id)
        .bind(name)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}
