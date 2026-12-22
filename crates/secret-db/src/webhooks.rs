//! What happens when something arrives from elsewhere.

use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Webhook {
    pub id: Uuid,
    pub user_id: Uuid,
    pub profile_id: Option<Uuid>,
    pub name: String,
    /// `address` or `email`.
    pub source: String,
    pub token_hash: Option<Vec<u8>>,
    /// `none`, `header`, `github`, or `standard`.
    pub verification: String,
    pub header: Option<String>,
    pub secret: Option<Vec<u8>>,
    pub code: Option<String>,
    pub text: Option<String>,
    pub model_id: Option<Uuid>,
    pub chat_id: Option<Uuid>,
    pub enabled: bool,
    pub permissions: Vec<String>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, FromRow)]
pub struct Delivery {
    pub id: Uuid,
    pub webhook_id: Uuid,
    pub user_id: Uuid,
    pub key: Option<String>,
    pub headers: Value,
    pub body: Vec<u8>,
    pub test: bool,
    /// `pending`, `running`, `done`, or `failed`.
    pub state: String,
    pub output: Option<String>,
    pub chat_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub received_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
}

pub async fn list(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Webhook>> {
    let query = sqlx::query_as("SELECT * FROM webhooks WHERE user_id = $1 ORDER BY id");
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// The one with this address, if its user may still use Secret.
pub async fn by_token(conn: &mut PgConnection, token_hash: &[u8]) -> Result<Option<Webhook>> {
    let query = sqlx::query_as(
        "SELECT w.* FROM webhooks w JOIN users u ON u.id = w.user_id
         WHERE w.token_hash = $1 AND w.enabled AND u.status = 'active'",
    );
    Ok(query.bind(token_hash).fetch_optional(conn).await?)
}

/// Those that want to know about a user's mail.
pub async fn for_email(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Webhook>> {
    let query = sqlx::query_as(
        "SELECT * FROM webhooks WHERE user_id = $1 AND source = 'email' AND enabled",
    );
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// Adds it, or replaces the one with this id.
pub async fn save(conn: &mut PgConnection, w: &Webhook) -> Result<Webhook> {
    Ok(sqlx::query_as(
        "INSERT INTO webhooks (id, user_id, profile_id, name, source, token_hash, verification, header, secret,
            code, text, model_id, chat_id, enabled, permissions)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (id) DO UPDATE SET profile_id = excluded.profile_id, name = excluded.name,
            source = excluded.source, token_hash = excluded.token_hash, verification = excluded.verification,
            header = excluded.header, secret = excluded.secret, code = excluded.code, text = excluded.text,
            model_id = excluded.model_id, chat_id = excluded.chat_id, enabled = excluded.enabled,
            permissions = excluded.permissions, updated_at = now()
         RETURNING *",
    )
    .bind(w.id)
    .bind(w.user_id)
    .bind(w.profile_id)
    .bind(&w.name)
    .bind(&w.source)
    .bind(&w.token_hash)
    .bind(&w.verification)
    .bind(&w.header)
    .bind(&w.secret)
    .bind(&w.code)
    .bind(&w.text)
    .bind(w.model_id)
    .bind(w.chat_id)
    .bind(w.enabled)
    .bind(&w.permissions)
    .fetch_one(conn)
    .await?)
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let query = sqlx::query("DELETE FROM webhooks WHERE user_id = $1 AND id = $2");
    let done = query.bind(user_id).bind(id).execute(conn).await?;
    Ok(done.rows_affected() > 0)
}

pub async fn last_minute(conn: &mut PgConnection, webhook_id: Uuid) -> Result<i64> {
    let query = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_deliveries
         WHERE webhook_id = $1 AND received_at > now() - interval '1 minute'",
    );
    Ok(query.bind(webhook_id).fetch_one(conn).await?)
}

pub async fn count_pending(conn: &mut PgConnection, webhook_id: Uuid) -> Result<i64> {
    let query = sqlx::query_scalar(
        "SELECT count(*) FROM webhook_deliveries WHERE webhook_id = $1 AND state = 'pending'",
    );
    Ok(query.bind(webhook_id).fetch_one(conn).await?)
}

/// False if one with this key is there already.
pub async fn add_delivery(conn: &mut PgConnection, d: &Delivery) -> Result<bool> {
    let done = sqlx::query(
        "INSERT INTO webhook_deliveries (id, webhook_id, user_id, key, headers, body, test, state)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending') ON CONFLICT (webhook_id, key) DO NOTHING",
    )
    .bind(d.id)
    .bind(d.webhook_id)
    .bind(d.user_id)
    .bind(&d.key)
    .bind(&d.headers)
    .bind(&d.body)
    .bind(d.test)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// The oldest of each webhook, as they are handled in turn.
pub async fn pending(conn: &mut PgConnection) -> Result<Vec<Uuid>> {
    let query = sqlx::query_scalar(
        "SELECT id FROM (SELECT DISTINCT ON (webhook_id) id, state FROM webhook_deliveries
            WHERE state IN ('pending', 'running') ORDER BY webhook_id, id) first
         WHERE state = 'pending' ORDER BY id LIMIT 1000",
    );
    Ok(query.fetch_all(conn).await?)
}

pub async fn delivery(conn: &mut PgConnection, id: Uuid) -> Result<Option<(Webhook, Delivery)>> {
    let query = sqlx::query_as("SELECT * FROM webhook_deliveries WHERE id = $1");
    let found: Option<Delivery> = query.bind(id).fetch_optional(&mut *conn).await?;
    let Some(delivery) = found else {
        return Ok(None);
    };
    let query = sqlx::query_as("SELECT * FROM webhooks WHERE id = $1");
    let webhook = query.bind(delivery.webhook_id).fetch_optional(conn).await?;
    Ok(webhook.map(|w| (w, delivery)))
}

/// Newest first, without what was sent.
pub async fn deliveries(
    conn: &mut PgConnection,
    user_id: Uuid,
    webhook_id: Uuid,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Delivery>> {
    let query = sqlx::query_as(
        "SELECT id, webhook_id, user_id, key, headers, ''::bytea AS body, test, state, output, chat_id,
            run_id, received_at, finished_at FROM webhook_deliveries
         WHERE user_id = $1 AND webhook_id = $2 AND ($3::uuid IS NULL OR id < $3) ORDER BY id DESC LIMIT $4",
    );
    let query = query.bind(user_id).bind(webhook_id).bind(before);
    Ok(query.bind(limit).fetch_all(conn).await?)
}

/// Moves a delivery on. The output is kept if there is no new one.
pub async fn set_state(
    conn: &mut PgConnection,
    id: Uuid,
    state: &str,
    output: Option<&str>,
    chat: Option<(Uuid, Option<Uuid>)>,
) -> Result<()> {
    sqlx::query(
        "UPDATE webhook_deliveries SET state = $2, output = coalesce($3, output), chat_id = $4, run_id = $5,
            finished_at = CASE WHEN $2 IN ('done', 'failed') THEN now() END WHERE id = $1",
    )
    .bind(id)
    .bind(state)
    .bind(output)
    .bind(chat.map(|c| c.0))
    .bind(chat.and_then(|c| c.1))
    .execute(conn)
    .await?;
    Ok(())
}

/// Code that a stopped server was running is not run again, since nobody
/// knows how far it got.
pub async fn interrupt(conn: &mut PgConnection) -> Result<()> {
    sqlx::query(
        "UPDATE webhook_deliveries SET state = 'failed', output = 'Secret was stopped while its code ran.',
            finished_at = now() WHERE state = 'running'",
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Keeps the newest of each webhook.
pub async fn clean_up(conn: &mut PgConnection, keep: i64) -> Result<()> {
    sqlx::query(
        "DELETE FROM webhook_deliveries WHERE state IN ('done', 'failed') AND id IN (SELECT id FROM
            (SELECT id, row_number() OVER (PARTITION BY webhook_id ORDER BY id DESC) AS n
             FROM webhook_deliveries) all_deliveries WHERE n > $1)",
    )
    .bind(keep)
    .execute(conn)
    .await?;
    Ok(())
}
