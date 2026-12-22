//! Things a user is told about, and the devices they are told on.

use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Device {
    pub id: Uuid,
    pub user_id: Uuid,
    pub token: String,
    /// It takes notifications from Apple's sandbox.
    pub sandbox: bool,
    pub name: String,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, FromRow)]
pub struct Notification {
    pub id: Uuid,
    pub user_id: Uuid,
    pub event: String,
    pub title: String,
    pub body: String,
    pub chat_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    /// `pending`, `sent`, `unsent` (nobody wanted it), or `failed`.
    pub state: String,
    pub error: Option<String>,
    /// The devices that got it.
    pub sent_to: Vec<Uuid>,
    pub attempts: i32,
    pub created_at: OffsetDateTime,
}

pub struct New<'a> {
    pub user_id: Uuid,
    /// The same one again changes nothing.
    pub key: &'a str,
    pub event: &'a str,
    /// `None` for the title of its chat.
    pub title: Option<&'a str>,
    pub body: &'a str,
    pub chat_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
}

/// To be called along with what it is about, so that neither is lost.
pub async fn add(conn: &mut PgConnection, n: &New<'_>) -> Result<()> {
    sqlx::query(
        "INSERT INTO notifications (id, user_id, key, event, title, body, chat_id, run_id)
         VALUES ($1, $2, $3, $4, coalesce($5, (SELECT title FROM chats WHERE id = $7), ''), $6, $7, $8)
         ON CONFLICT (user_id, key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(n.user_id)
    .bind(n.key)
    .bind(n.event)
    .bind(n.title)
    .bind(n.body)
    .bind(n.chat_id)
    .bind(n.run_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Tells admins about new people who wait to be let in. Needs `begin_system`.
pub async fn add_sign_ups(conn: &mut PgConnection) -> Result<()> {
    sqlx::query(
        "INSERT INTO notifications (id, user_id, key, event, title, body)
         SELECT gen_random_uuid(), a.id, 'sign_up:' || p.id, 'sign_up', 'New sign-up',
                p.display_name || ' (' || p.handle || ') waits to be let in.'
         FROM users p, users a
         WHERE p.status = 'pending' AND p.created_at > now() - interval '1 day'
           AND a.status = 'active' AND a.role = 'admin'
         ON CONFLICT (user_id, key) DO NOTHING",
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Once a day at most for each event.
pub async fn add_for_admins(
    conn: &mut PgConnection,
    event: &str,
    title: &str,
    body: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO notifications (id, user_id, key, event, title, body)
         SELECT gen_random_uuid(), id, $1 || ':' || current_date, $1, $2, $3
         FROM users WHERE status = 'active' AND role = 'admin'
         ON CONFLICT (user_id, key) DO NOTHING",
    )
    .bind(event)
    .bind(title)
    .bind(body)
    .execute(conn)
    .await?;
    Ok(())
}

/// Oldest first.
pub async fn due(conn: &mut PgConnection) -> Result<Vec<Notification>> {
    let query = sqlx::query_as(
        "SELECT * FROM notifications WHERE state = 'pending' AND next_at <= now() ORDER BY next_at LIMIT 100",
    );
    Ok(query.fetch_all(conn).await?)
}

pub async fn set_state(conn: &mut PgConnection, n: &Notification, wait_seconds: i64) -> Result<()> {
    sqlx::query(
        "UPDATE notifications SET state = $2, error = $3, sent_to = $4, attempts = $5,
            next_at = now() + make_interval(secs => $6) WHERE id = $1",
    )
    .bind(n.id)
    .bind(&n.state)
    .bind(&n.error)
    .bind(&n.sent_to)
    .bind(n.attempts)
    .bind(wait_seconds as f64)
    .execute(conn)
    .await?;
    Ok(())
}

/// Newest first.
pub async fn list(
    conn: &mut PgConnection,
    user_id: Uuid,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Notification>> {
    Ok(sqlx::query_as(
        "SELECT * FROM notifications n WHERE user_id = $1 AND ($2::uuid IS NULL OR (created_at, id) <
            (SELECT created_at, id FROM notifications WHERE user_id = $1 AND id = $2))
         ORDER BY created_at DESC, id DESC LIMIT $3",
    )
    .bind(user_id)
    .bind(before)
    .bind(limit)
    .fetch_all(conn)
    .await?)
}

/// How many of this kind there were in the last hour.
pub async fn last_hour(conn: &mut PgConnection, user_id: Uuid, event: &str) -> Result<i64> {
    let query = sqlx::query_scalar(
        "SELECT count(*) FROM notifications WHERE user_id = $1 AND event = $2
            AND created_at > now() - interval '1 hour'",
    );
    Ok(query.bind(user_id).bind(event).fetch_one(conn).await?)
}

pub async fn clean_up(conn: &mut PgConnection) -> Result<()> {
    sqlx::query("DELETE FROM notifications WHERE created_at < now() - interval '30 days'")
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn devices(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Device>> {
    let query = sqlx::query_as("SELECT * FROM devices WHERE user_id = $1 ORDER BY id");
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// Adds a device, or updates the one with this token. If someone else used
/// the app there before, it is no longer theirs. Needs `begin_system`.
pub async fn save_device(
    conn: &mut PgConnection,
    user_id: Uuid,
    session_id: Option<Uuid>,
    token: &str,
    sandbox: bool,
    name: &str,
) -> Result<Device> {
    Ok(sqlx::query_as(
        "INSERT INTO devices (id, user_id, session_id, token, sandbox, name) VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (token) DO UPDATE SET
            id = CASE WHEN devices.user_id = excluded.user_id THEN devices.id ELSE excluded.id END,
            user_id = excluded.user_id, session_id = excluded.session_id, sandbox = excluded.sandbox,
            name = excluded.name, updated_at = now()
         RETURNING *",
    )
    .bind(Uuid::now_v7())
    .bind(user_id)
    .bind(session_id)
    .bind(token)
    .bind(sandbox)
    .bind(name)
    .fetch_one(conn)
    .await?)
}

pub async fn delete_device(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let query = sqlx::query("DELETE FROM devices WHERE user_id = $1 AND id = $2");
    let done = query.bind(user_id).bind(id).execute(conn).await?;
    Ok(done.rows_affected() > 0)
}

/// A secret of the whole server, encrypted. These need `begin_system`.
pub async fn server_secret(
    conn: &mut PgConnection,
    name: &str,
) -> Result<Option<(Vec<u8>, OffsetDateTime)>> {
    let query = sqlx::query_as("SELECT sealed, updated_at FROM server_secrets WHERE name = $1");
    Ok(query.bind(name).fetch_optional(conn).await?)
}

pub async fn set_server_secret(
    conn: &mut PgConnection,
    name: &str,
    sealed: Option<&[u8]>,
) -> Result<()> {
    let query = match sealed {
        Some(_) => {
            "INSERT INTO server_secrets (name, sealed) VALUES ($1, $2)
             ON CONFLICT (name) DO UPDATE SET sealed = excluded.sealed, updated_at = now()"
        }
        None => "DELETE FROM server_secrets WHERE name = $1 AND $2::bytea IS NULL",
    };
    sqlx::query(query)
        .bind(name)
        .bind(sealed)
        .execute(conn)
        .await?;
    Ok(())
}

/// What is sent along for the app.
pub fn data(n: &Notification) -> Value {
    serde_json::json!({
        "notification_id": n.id, "event": n.event, "chat_id": n.chat_id, "run_id": n.run_id,
    })
}
