//! Questions that runs wait for.

use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Question {
    pub id: Uuid,
    pub user_id: Uuid,
    pub chat_id: Uuid,
    pub run_id: Uuid,
    pub call_id: String,
    pub questions: Value,
    pub answers: Option<Value>,
    /// `pending`, `answered`, `dismissed`, or `cancelled`.
    pub state: String,
    pub created_at: OffsetDateTime,
    pub answered_at: Option<OffsetDateTime>,
}

pub async fn insert(conn: &mut PgConnection, q: &Question) -> Result<()> {
    sqlx::query(
        "INSERT INTO questions (id, user_id, chat_id, run_id, call_id, questions)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(q.id)
    .bind(q.user_id)
    .bind(q.chat_id)
    .bind(q.run_id)
    .bind(&q.call_id)
    .bind(&q.questions)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<Option<Question>> {
    let query = sqlx::query_as("SELECT * FROM questions WHERE user_id = $1 AND id = $2");
    Ok(query.bind(user_id).bind(id).fetch_optional(conn).await?)
}

pub async fn of_run(conn: &mut PgConnection, run_id: Uuid) -> Result<Vec<Question>> {
    let query = sqlx::query_as("SELECT * FROM questions WHERE run_id = $1 ORDER BY id");
    Ok(query.bind(run_id).fetch_all(conn).await?)
}

/// Oldest first.
pub async fn pending(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Question>> {
    let query = sqlx::query_as(
        "SELECT * FROM questions WHERE user_id = $1 AND state = 'pending' ORDER BY id LIMIT 200",
    );
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// Without answers, it is dismissed. False if that was already settled.
pub async fn settle(conn: &mut PgConnection, id: Uuid, answers: Option<&Value>) -> Result<bool> {
    let done = sqlx::query(
        "UPDATE questions SET answers = $2, answered_at = now(),
            state = CASE WHEN $2::jsonb IS NULL THEN 'dismissed' ELSE 'answered' END
         WHERE id = $1 AND state = 'pending'",
    )
    .bind(id)
    .bind(answers)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn cancel(conn: &mut PgConnection, run_id: Uuid) -> Result<()> {
    sqlx::query(
        "UPDATE questions SET state = 'cancelled', answered_at = now()
         WHERE run_id = $1 AND state = 'pending'",
    )
    .bind(run_id)
    .execute(conn)
    .await?;
    Ok(())
}
