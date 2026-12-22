//! Mail that was sent to users.

use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Email {
    pub id: Uuid,
    pub user_id: Uuid,
    /// As written in the message, which anyone can fake.
    pub sender: String,
    pub recipients: String,
    pub subject: String,
    pub sent_at: Option<OffsetDateTime>,
    pub received_at: OffsetDateTime,
    pub size_bytes: i64,
    pub attachments: i32,
}

/// Everything but the contents, which can be large.
const COLUMNS: &str =
    "id, user_id, sender, recipients, subject, sent_at, received_at, size_bytes, attachments";

pub struct NewEmail<'a> {
    pub email: &'a Email,
    /// The text, for searching.
    pub body: &'a str,
    pub sha256: &'a [u8],
    pub raw: &'a [u8],
}

/// Replaces the address, so that the old one stops working.
pub async fn set_address(conn: &mut PgConnection, user_id: Uuid, token_hash: &[u8]) -> Result<()> {
    sqlx::query(
        "INSERT INTO email_addresses (user_id, token_hash) VALUES ($1, $2)
         ON CONFLICT (user_id) DO UPDATE SET token_hash = excluded.token_hash, created_at = now()",
    )
    .bind(user_id)
    .bind(token_hash)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn address(conn: &mut PgConnection, user_id: Uuid) -> Result<Option<OffsetDateTime>> {
    let query = sqlx::query_scalar("SELECT created_at FROM email_addresses WHERE user_id = $1");
    Ok(query.bind(user_id).fetch_optional(conn).await?)
}

pub async fn delete_address(conn: &mut PgConnection, user_id: Uuid) -> Result<()> {
    let query = sqlx::query("DELETE FROM email_addresses WHERE user_id = $1");
    query.bind(user_id).execute(conn).await?;
    Ok(())
}

/// Whose address it is, if they may still use Secret.
pub async fn owner(conn: &mut PgConnection, token_hash: &[u8]) -> Result<Option<Uuid>> {
    let query = sqlx::query_scalar(
        "SELECT u.id FROM email_addresses a JOIN users u ON u.id = a.user_id
         WHERE a.token_hash = $1 AND u.status = 'active'",
    );
    Ok(query.bind(token_hash).fetch_optional(conn).await?)
}

pub async fn bytes_used(conn: &mut PgConnection, user_id: Uuid) -> Result<i64> {
    let query = sqlx::query_scalar(
        "SELECT coalesce(sum(size_bytes), 0)::bigint FROM emails WHERE user_id = $1",
    );
    Ok(query.bind(user_id).fetch_one(conn).await?)
}

pub async fn exists(conn: &mut PgConnection, user_id: Uuid, sha256: &[u8]) -> Result<bool> {
    let query = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM emails WHERE user_id = $1 AND sha256 = $2)",
    );
    Ok(query.bind(user_id).bind(sha256).fetch_one(conn).await?)
}

pub async fn add(conn: &mut PgConnection, new: &NewEmail<'_>) -> Result<()> {
    let e = new.email;
    sqlx::query(
        "INSERT INTO emails (id, user_id, sender, recipients, subject, sent_at, received_at, size_bytes,
            attachments, body, sha256, raw)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(e.id)
    .bind(e.user_id)
    .bind(&e.sender)
    .bind(&e.recipients)
    .bind(&e.subject)
    .bind(e.sent_at)
    .bind(e.received_at)
    .bind(e.size_bytes)
    .bind(e.attachments)
    .bind(new.body)
    .bind(new.sha256)
    .bind(new.raw)
    .execute(conn)
    .await?;
    Ok(())
}

/// Newest first.
pub async fn list(
    conn: &mut PgConnection,
    user_id: Uuid,
    search: Option<&str>,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Email>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM emails WHERE user_id = $1 AND ($2::uuid IS NULL OR id < $2)
            AND ($3::text IS NULL OR strpos(lower(sender || ' ' || subject || ' ' || body), lower($3)) > 0)
         ORDER BY id DESC LIMIT $4"
    );
    let query = sqlx::query_as(sqlx::AssertSqlSafe(sql));
    let query = query.bind(user_id).bind(before).bind(search).bind(limit);
    Ok(query.fetch_all(conn).await?)
}

pub async fn get(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Option<Email>> {
    let sql = format!("SELECT {COLUMNS} FROM emails WHERE user_id = $1 AND id = $2");
    let query = sqlx::query_as(sqlx::AssertSqlSafe(sql));
    Ok(query.bind(user_id).bind(id).fetch_optional(conn).await?)
}

/// The message exactly as it arrived.
pub async fn raw(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Option<Vec<u8>>> {
    let query = sqlx::query_scalar("SELECT raw FROM emails WHERE user_id = $1 AND id = $2");
    Ok(query.bind(user_id).bind(id).fetch_optional(conn).await?)
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let query = sqlx::query("DELETE FROM emails WHERE user_id = $1 AND id = $2");
    let done = query.bind(user_id).bind(id).execute(conn).await?;
    Ok(done.rows_affected() > 0)
}
