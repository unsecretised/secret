//! Messages that are sent at certain times.

use sqlx::{FromRow, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Schedule {
    pub id: Uuid,
    pub user_id: Uuid,
    pub profile_id: Option<Uuid>,
    pub name: String,
    pub cron: Option<String>,
    pub at: Option<OffsetDateTime>,
    pub time_zone: String,
    pub text: String,
    pub answer: bool,
    pub model_id: Option<Uuid>,
    pub chat_id: Option<Uuid>,
    /// `run` or `skip`.
    pub missed: String,
    /// `skip`, `wait`, or `allow`.
    pub overlap: String,
    pub enabled: bool,
    pub permissions: Vec<String>,
    pub next_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, FromRow)]
pub struct ScheduleRun {
    pub id: Uuid,
    pub schedule_id: Uuid,
    pub user_id: Uuid,
    pub due_at: OffsetDateTime,
    /// `started`, `skipped`, or `failed`.
    pub state: String,
    pub manual: bool,
    pub reason: Option<String>,
    pub chat_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub created_at: OffsetDateTime,
}

pub async fn list(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Schedule>> {
    let query = sqlx::query_as("SELECT * FROM schedules WHERE user_id = $1 ORDER BY id");
    Ok(query.bind(user_id).fetch_all(conn).await?)
}

/// Adds it, or replaces the one with this id.
pub async fn save(conn: &mut PgConnection, s: &Schedule) -> Result<Schedule> {
    Ok(sqlx::query_as(
        "INSERT INTO schedules (id, user_id, profile_id, name, cron, at, time_zone, text, answer, model_id,
            chat_id, missed, overlap, enabled, permissions, next_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
         ON CONFLICT (id) DO UPDATE SET profile_id = excluded.profile_id, name = excluded.name,
            cron = excluded.cron, at = excluded.at, time_zone = excluded.time_zone, text = excluded.text,
            answer = excluded.answer, model_id = excluded.model_id, chat_id = excluded.chat_id,
            missed = excluded.missed, overlap = excluded.overlap, enabled = excluded.enabled,
            permissions = excluded.permissions, next_at = excluded.next_at, updated_at = now()
         RETURNING *",
    )
    .bind(s.id)
    .bind(s.user_id)
    .bind(s.profile_id)
    .bind(&s.name)
    .bind(&s.cron)
    .bind(s.at)
    .bind(&s.time_zone)
    .bind(&s.text)
    .bind(s.answer)
    .bind(s.model_id)
    .bind(s.chat_id)
    .bind(&s.missed)
    .bind(&s.overlap)
    .bind(s.enabled)
    .bind(&s.permissions)
    .bind(s.next_at)
    .fetch_one(conn)
    .await?)
}

pub async fn delete(conn: &mut PgConnection, user_id: Uuid, id: Uuid) -> Result<bool> {
    let query = sqlx::query("DELETE FROM schedules WHERE user_id = $1 AND id = $2");
    let done = query.bind(user_id).bind(id).execute(conn).await?;
    Ok(done.rows_affected() > 0)
}

/// Those whose time has come, longest waiting first.
pub async fn due(conn: &mut PgConnection, now: OffsetDateTime) -> Result<Vec<Schedule>> {
    let query = sqlx::query_as(
        "SELECT * FROM schedules WHERE enabled AND next_at <= $1 ORDER BY next_at LIMIT 100",
    );
    Ok(query.bind(now).fetch_all(conn).await?)
}

pub async fn next_due(conn: &mut PgConnection) -> Result<Option<OffsetDateTime>> {
    let query = sqlx::query_scalar("SELECT min(next_at) FROM schedules WHERE enabled");
    Ok(query.fetch_one(conn).await?)
}

/// Moves on from `due`, unless it was changed meanwhile.
pub async fn advance(
    conn: &mut PgConnection,
    id: Uuid,
    due: OffsetDateTime,
    next: Option<OffsetDateTime>,
) -> Result<()> {
    sqlx::query(
        "UPDATE schedules SET next_at = $3, enabled = enabled AND $3 IS NOT NULL
         WHERE id = $1 AND next_at = $2",
    )
    .bind(id)
    .bind(due)
    .bind(next)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn add_run(conn: &mut PgConnection, r: &ScheduleRun) -> Result<()> {
    sqlx::query(
        "INSERT INTO schedule_runs (id, schedule_id, user_id, due_at, state, manual, reason, chat_id, run_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(r.id)
    .bind(r.schedule_id)
    .bind(r.user_id)
    .bind(r.due_at)
    .bind(&r.state)
    .bind(r.manual)
    .bind(&r.reason)
    .bind(r.chat_id)
    .bind(r.run_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Newest first.
pub async fn runs(
    conn: &mut PgConnection,
    user_id: Uuid,
    schedule_id: Uuid,
    limit: i64,
) -> Result<Vec<ScheduleRun>> {
    let query = sqlx::query_as(
        "SELECT * FROM schedule_runs WHERE user_id = $1 AND schedule_id = $2 ORDER BY id DESC LIMIT $3",
    );
    let query = query.bind(user_id).bind(schedule_id).bind(limit);
    Ok(query.fetch_all(conn).await?)
}

/// Whether an answer it started is still being written or waits for the user.
pub async fn is_busy(conn: &mut PgConnection, schedule_id: Uuid) -> Result<bool> {
    let query = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM schedule_runs s JOIN runs r ON r.id = s.run_id
         WHERE s.schedule_id = $1 AND r.state IN ('queued', 'running', 'waiting'))",
    );
    Ok(query.bind(schedule_id).fetch_one(conn).await?)
}

/// Keeps the newest of each schedule.
pub async fn clean_up(conn: &mut PgConnection, keep: i64) -> Result<()> {
    sqlx::query(
        "DELETE FROM schedule_runs WHERE id IN (SELECT id FROM (SELECT id, row_number()
            OVER (PARTITION BY schedule_id ORDER BY id DESC) AS n FROM schedule_runs) all_runs WHERE n > $1)",
    )
    .bind(keep)
    .execute(conn)
    .await?;
    Ok(())
}
