//! Sign-in records: passkeys, sessions, API tokens, and one-time codes.
//! Every function that takes a `user_id` filters by it, on top of row-level
//! security.

use secret_types::PermissionSet;
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Passkey {
    pub id: Uuid,
    pub name: String,
    pub domain: String,
    pub credential_id: Vec<u8>,
    pub credential: Value,
    pub created_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
}

/// Fails with a unique violation if the credential is already registered.
pub async fn insert_passkey(
    conn: &mut PgConnection,
    user_id: Uuid,
    name: &str,
    domain: &str,
    credential_id: &[u8],
    credential: &Value,
) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO passkeys (id, user_id, name, domain, credential_id, credential)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(user_id)
    .bind(name)
    .bind(domain)
    .bind(credential_id)
    .bind(credential)
    .execute(conn)
    .await?;
    Ok(id)
}

pub async fn passkeys(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Passkey>> {
    Ok(
        sqlx::query_as("SELECT * FROM passkeys WHERE user_id = $1 ORDER BY id")
            .bind(user_id)
            .fetch_all(conn)
            .await?,
    )
}

/// Locks the row, so that two sign-ins cannot both use the same counter value.
pub async fn passkey_for_sign_in(
    conn: &mut PgConnection,
    user_id: Uuid,
    credential_id: &[u8],
    domain: &str,
) -> Result<Option<Passkey>> {
    Ok(sqlx::query_as(
        "SELECT * FROM passkeys WHERE user_id = $1 AND credential_id = $2 AND domain = $3 FOR UPDATE",
    )
    .bind(user_id)
    .bind(credential_id)
    .bind(domain)
    .fetch_optional(conn)
    .await?)
}

pub async fn passkey_used(conn: &mut PgConnection, id: Uuid, credential: &Value) -> Result<()> {
    sqlx::query("UPDATE passkeys SET credential = $2, last_used_at = now() WHERE id = $1")
        .bind(id)
        .bind(credential)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn rename_passkey(
    conn: &mut PgConnection,
    user_id: Uuid,
    id: Uuid,
    name: &str,
) -> Result<bool> {
    let done = sqlx::query("UPDATE passkeys SET name = $3 WHERE user_id = $1 AND id = $2")
        .bind(user_id)
        .bind(id)
        .bind(name)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn delete_passkey(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let done = sqlx::query("DELETE FROM passkeys WHERE user_id = $1 AND id = $2")
        .bind(user_id)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Passkeys of all users that work on `domain`, and that do not.
/// Needs `begin_auth`.
pub async fn count_passkeys(conn: &mut PgConnection, domain: &str) -> Result<(i64, i64)> {
    Ok(sqlx::query_as(
        "SELECT count(*) FILTER (WHERE domain = $1), count(*) FILTER (WHERE domain <> $1) FROM passkeys",
    )
    .bind(domain)
    .fetch_one(conn)
    .await?)
}

#[derive(Debug, Clone, FromRow)]
pub struct Session {
    pub id: Uuid,
    pub client: String,
    pub created_at: OffsetDateTime,
    pub last_used_at: OffsetDateTime,
}

pub async fn insert_session(
    conn: &mut PgConnection,
    user_id: Uuid,
    token_hash: &[u8],
    client: &str,
) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO sessions (id, user_id, token_hash, client) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(user_id)
        .bind(token_hash)
        .bind(client)
        .execute(conn)
        .await?;
    Ok(id)
}

/// Finds an unexpired session and records its use, at most once a minute.
/// Returns (session, user).
pub async fn use_session(
    conn: &mut PgConnection,
    token_hash: &[u8],
    idle_days: i64,
) -> Result<Option<(Uuid, Uuid)>> {
    let found: Option<(Uuid, Uuid, bool)> = sqlx::query_as(
        "SELECT id, user_id, last_used_at < now() - interval '1 minute' FROM sessions
         WHERE token_hash = $1 AND last_used_at > now() - make_interval(days => $2::int)",
    )
    .bind(token_hash)
    .bind(idle_days)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((id, user_id, stale)) = found else {
        return Ok(None);
    };
    if stale {
        sqlx::query("UPDATE sessions SET last_used_at = now() WHERE id = $1")
            .bind(id)
            .execute(conn)
            .await?;
    }
    Ok(Some((id, user_id)))
}

pub async fn sessions(
    conn: &mut PgConnection,
    user_id: Uuid,
    idle_days: i64,
) -> Result<Vec<Session>> {
    Ok(sqlx::query_as(
        "SELECT id, client, created_at, last_used_at FROM sessions
         WHERE user_id = $1 AND last_used_at > now() - make_interval(days => $2::int)
         ORDER BY last_used_at DESC, id DESC",
    )
    .bind(user_id)
    .bind(idle_days)
    .fetch_all(conn)
    .await?)
}

pub async fn delete_session(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let done = sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND id = $2")
        .bind(user_id)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn delete_sessions(conn: &mut PgConnection, user_id: Uuid) -> Result<()> {
    sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(user_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Removes every user's expired sessions. Needs `begin_auth`.
pub async fn delete_expired_sessions(conn: &mut PgConnection, idle_days: i64) -> Result<()> {
    sqlx::query(
        "DELETE FROM sessions WHERE last_used_at <= now() - make_interval(days => $1::int)",
    )
    .bind(idle_days)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, FromRow)]
pub struct ApiToken {
    pub id: Uuid,
    pub name: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
    pub last_used_at: Option<OffsetDateTime>,
}

pub async fn insert_api_token(
    conn: &mut PgConnection,
    user_id: Uuid,
    name: &str,
    token_hash: &[u8],
    scopes: PermissionSet,
    expires_at: Option<OffsetDateTime>,
) -> Result<Uuid> {
    let id = Uuid::now_v7();
    let scopes: Vec<&str> = scopes.iter().map(|p| p.as_str()).collect();
    sqlx::query(
        "INSERT INTO api_tokens (id, user_id, name, token_hash, scopes, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(user_id)
    .bind(name)
    .bind(token_hash)
    .bind(scopes)
    .bind(expires_at)
    .execute(conn)
    .await?;
    Ok(id)
}

/// Finds an unexpired token and records its use, at most once a minute.
/// Returns (token, user, scopes).
pub async fn use_api_token(
    conn: &mut PgConnection,
    token_hash: &[u8],
) -> Result<Option<(Uuid, Uuid, Vec<String>)>> {
    let found: Option<(Uuid, Uuid, Vec<String>)> = sqlx::query_as(
        "SELECT id, user_id, scopes FROM api_tokens
         WHERE token_hash = $1 AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(token_hash)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some((id, ..)) = &found {
        sqlx::query(
            "UPDATE api_tokens SET last_used_at = now() WHERE id = $1
             AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')",
        )
        .bind(id)
        .execute(conn)
        .await?;
    }
    Ok(found)
}

pub async fn api_tokens(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<ApiToken>> {
    Ok(sqlx::query_as(
        "SELECT id, name, scopes, expires_at, created_at, last_used_at FROM api_tokens
         WHERE user_id = $1 ORDER BY id",
    )
    .bind(user_id)
    .fetch_all(conn)
    .await?)
}

pub async fn delete_api_token(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let done = sqlx::query("DELETE FROM api_tokens WHERE user_id = $1 AND id = $2")
        .bind(user_id)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn add_recovery_code(
    conn: &mut PgConnection,
    user_id: Uuid,
    code_hash: &[u8],
) -> Result<()> {
    sqlx::query("INSERT INTO recovery_codes (id, user_id, code_hash) VALUES ($1, $2, $3)")
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(code_hash)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn delete_recovery_codes(conn: &mut PgConnection, user_id: Uuid) -> Result<()> {
    sqlx::query("DELETE FROM recovery_codes WHERE user_id = $1")
        .bind(user_id)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn count_recovery_codes(conn: &mut PgConnection, user_id: Uuid) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT count(*) FROM recovery_codes WHERE user_id = $1")
            .bind(user_id)
            .fetch_one(conn)
            .await?,
    )
}

pub async fn recovery_code_exists(
    conn: &mut PgConnection,
    user_id: Uuid,
    code_hash: &[u8],
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM recovery_codes WHERE user_id = $1 AND code_hash = $2)",
    )
    .bind(user_id)
    .bind(code_hash)
    .fetch_one(conn)
    .await?)
}

/// Uses up a code. False if it does not exist, including if just used.
pub async fn take_recovery_code(
    conn: &mut PgConnection,
    user_id: Uuid,
    code_hash: &[u8],
) -> Result<bool> {
    let done = sqlx::query("DELETE FROM recovery_codes WHERE user_id = $1 AND code_hash = $2")
        .bind(user_id)
        .bind(code_hash)
        .execute(conn)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Replaces any earlier setup code.
pub async fn set_setup_code(conn: &mut PgConnection, code_hash: &[u8], hours: i32) -> Result<()> {
    sqlx::query(
        "INSERT INTO setup_code (code_hash, expires_at) VALUES ($1, now() + make_interval(hours => $2))
         ON CONFLICT (only_row) DO UPDATE
         SET code_hash = excluded.code_hash, expires_at = excluded.expires_at",
    )
    .bind(code_hash)
    .bind(hours)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn setup_code_matches(conn: &mut PgConnection, code_hash: &[u8]) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM setup_code WHERE code_hash = $1 AND expires_at > now())",
    )
    .bind(code_hash)
    .fetch_one(conn)
    .await?)
}

pub async fn delete_setup_code(conn: &mut PgConnection) -> Result<()> {
    sqlx::query("DELETE FROM setup_code").execute(conn).await?;
    Ok(())
}
