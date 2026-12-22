//! Runs: the global queue, and the events each run streams.

use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone, FromRow)]
pub struct Run {
    pub id: Uuid,
    pub chat_id: Uuid,
    pub user_id: Uuid,
    pub message_id: Uuid,
    pub state: String,
    pub trigger: String,
    pub candidates: Vec<Uuid>,
    pub attempt: i32,
    pub endpoint_id: Option<Uuid>,
    pub is_local: Option<bool>,
    /// What the one who started it was allowed to do. `None` for everything
    /// the user may.
    pub permissions: Option<Vec<String>>,
}

/// A queued run and where its current candidate model lives.
#[derive(Debug, Clone, FromRow)]
pub struct Queued {
    pub id: Uuid,
    pub user_id: Uuid,
    pub chat_id: Uuid,
    pub message_id: Uuid,
    /// `None` if the model or its endpoint has been deleted.
    pub endpoint_id: Option<Uuid>,
    pub is_local: Option<bool>,
    pub max_concurrent: Option<i32>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Running {
    pub id: Uuid,
    pub endpoint_id: Option<Uuid>,
    pub is_local: bool,
    pub seconds: f64,
}

#[derive(Debug, Clone, FromRow)]
pub struct Event {
    pub seq: i32,
    pub kind: String,
    pub data: Value,
}

pub struct NewRun<'a> {
    pub id: Uuid,
    pub chat_id: Uuid,
    pub user_id: Uuid,
    pub message_id: Uuid,
    /// `user`, `cron`, `webhook`, or `background`.
    pub trigger: &'a str,
    pub candidates: &'a [Uuid],
    pub permissions: &'a [String],
}

/// Adds a run to the queue. Fails with a unique violation if the chat already
/// has one.
pub async fn insert(conn: &mut PgConnection, run: NewRun<'_>) -> Result<()> {
    sqlx::query(
        "INSERT INTO runs (id, chat_id, user_id, message_id, state, trigger, candidates, permissions)
         VALUES ($1, $2, $3, $4, 'queued', $5, $6, $7)",
    )
    .bind(run.id)
    .bind(run.chat_id)
    .bind(run.user_id)
    .bind(run.message_id)
    .bind(run.trigger)
    .bind(run.candidates)
    .bind(run.permissions)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn get(conn: &mut PgConnection, id: Uuid) -> Result<Option<Run>> {
    Ok(sqlx::query_as("SELECT * FROM runs WHERE id = $1")
        .bind(id)
        .fetch_optional(conn)
        .await?)
}

/// Like [`get`], but makes other changes to the run wait.
pub async fn get_for_update(conn: &mut PgConnection, id: Uuid) -> Result<Option<Run>> {
    Ok(
        sqlx::query_as("SELECT * FROM runs WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

/// The run of a chat that has not ended.
pub async fn active(conn: &mut PgConnection, chat_id: Uuid) -> Result<Option<Run>> {
    Ok(sqlx::query_as(
        "SELECT * FROM runs WHERE chat_id = $1 AND state IN ('queued', 'running', 'waiting')",
    )
    .bind(chat_id)
    .fetch_optional(conn)
    .await?)
}

/// The queue in the order it will be served. Runs that nobody is waiting for
/// count as having arrived `automatic_delay` seconds later than they did, so
/// people go first but nothing waits forever.
pub async fn queued(conn: &mut PgConnection, automatic_delay: i64) -> Result<Vec<Queued>> {
    Ok(sqlx::query_as(
        "SELECT r.id, r.user_id, r.chat_id, r.message_id, e.id AS endpoint_id, e.is_local, e.max_concurrent
         FROM runs r
         LEFT JOIN models m ON m.id = r.candidates[r.attempt + 1]
              AND (m.user_id IS NULL OR m.user_id = r.user_id)
         LEFT JOIN endpoints e ON e.id = m.endpoint_id
         WHERE r.state = 'queued'
         ORDER BY r.queued_at + CASE WHEN r.trigger = 'user' THEN interval '0'
                                     ELSE make_interval(secs => $1::double precision) END, r.id",
    )
    .bind(automatic_delay)
    .fetch_all(conn)
    .await?)
}

pub async fn running(conn: &mut PgConnection) -> Result<Vec<Running>> {
    Ok(sqlx::query_as(
        "SELECT id, endpoint_id, coalesce(is_local, false) AS is_local,
                extract(epoch FROM clock_timestamp() - started_at)::double precision AS seconds
         FROM runs WHERE state = 'running'",
    )
    .fetch_all(conn)
    .await?)
}

/// Queued to running. False if it was cancelled in the meantime.
pub async fn start(
    conn: &mut PgConnection,
    id: Uuid,
    endpoint_id: Uuid,
    is_local: bool,
) -> Result<bool> {
    let done = sqlx::query(
        "UPDATE runs SET state = 'running', endpoint_id = $2, is_local = $3, started_at = clock_timestamp()
         WHERE id = $1 AND state = 'queued'",
    )
    .bind(id)
    .bind(endpoint_id)
    .bind(is_local)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Back to the queue, in its old place, to try the next model.
pub async fn requeue(conn: &mut PgConnection, id: Uuid, attempt: i32) -> Result<bool> {
    let done = sqlx::query(
        "UPDATE runs SET state = 'queued', attempt = $2, endpoint_id = NULL, is_local = NULL,
            started_at = NULL WHERE id = $1 AND state IN ('queued', 'running')",
    )
    .bind(id)
    .bind(attempt)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Running to waiting for the user, which frees its place.
pub async fn wait(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    sqlx::query(
        "UPDATE runs SET state = 'waiting', endpoint_id = NULL, is_local = NULL, started_at = NULL
         WHERE id = $1 AND state = 'running'",
    )
    .bind(id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Waiting to queued. Keeps the time it was first queued, so it goes ahead of
/// what came later.
pub async fn resume(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    sqlx::query("UPDATE runs SET state = 'queued' WHERE id = $1 AND state = 'waiting'")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Runs that wait for their user. Needs `begin_system`.
pub async fn waiting(conn: &mut PgConnection) -> Result<Vec<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM runs WHERE state = 'waiting'")
            .fetch_all(conn)
            .await?,
    )
}

/// Everything a user has that has not ended.
pub async fn active_of(conn: &mut PgConnection, user_id: Uuid) -> Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM runs WHERE user_id = $1 AND state IN ('queued', 'running', 'waiting')",
    )
    .bind(user_id)
    .fetch_all(conn)
    .await?)
}

/// How many runs of a chat have started on their own since a person last
/// said something, or something else from outside started it.
pub async fn automatic_turns(conn: &mut PgConnection, chat_id: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM runs WHERE chat_id = $1 AND trigger = 'background' AND id >
            coalesce((SELECT max(id::text)::uuid FROM runs WHERE chat_id = $1 AND trigger <> 'background'),
                     '00000000-0000-0000-0000-000000000000')",
    )
    .bind(chat_id)
    .fetch_one(conn)
    .await?)
}

/// Ends a run. False if it had already ended.
pub async fn finish(conn: &mut PgConnection, id: Uuid, state: &str) -> Result<bool> {
    let done = sqlx::query(
        "UPDATE runs SET state = $2, finished_at = now()
         WHERE id = $1 AND state IN ('queued', 'running', 'waiting')",
    )
    .bind(id)
    .bind(state)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Runs that were in progress when the server last stopped.
pub async fn left_running(conn: &mut PgConnection) -> Result<Vec<Run>> {
    Ok(sqlx::query_as("SELECT * FROM runs WHERE state = 'running'")
        .fetch_all(conn)
        .await?)
}

/// Appends an event and returns its number, or `None` if the run was deleted.
/// Locks the run, so two writers cannot take the same number.
pub async fn append_event(
    conn: &mut PgConnection,
    run_id: Uuid,
    kind: &str,
    data: &Value,
) -> Result<Option<i32>> {
    sqlx::query("SELECT 1 FROM runs WHERE id = $1 FOR UPDATE")
        .bind(run_id)
        .execute(&mut *conn)
        .await?;
    Ok(sqlx::query_scalar(
        "INSERT INTO run_events (run_id, seq, user_id, kind, data)
         SELECT $1, coalesce((SELECT max(seq) FROM run_events WHERE run_id = $1), 0) + 1, user_id, $2, $3
         FROM runs WHERE id = $1 RETURNING seq",
    )
    .bind(run_id)
    .bind(kind)
    .bind(data)
    .fetch_optional(conn)
    .await?)
}

pub async fn events(conn: &mut PgConnection, run_id: Uuid, after: i32) -> Result<Vec<Event>> {
    Ok(sqlx::query_as(
        "SELECT seq, kind, data FROM run_events WHERE run_id = $1 AND seq > $2 ORDER BY seq",
    )
    .bind(run_id)
    .bind(after)
    .fetch_all(conn)
    .await?)
}

/// Removes events of runs that ended over an hour ago, and old idempotency
/// keys. Needs `begin_system`.
pub async fn clean_up(conn: &mut PgConnection) -> Result<()> {
    sqlx::query(
        "DELETE FROM run_events e USING runs r
         WHERE r.id = e.run_id AND r.finished_at < now() - interval '1 hour'",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM idempotency_keys WHERE created_at < now() - interval '1 day'")
        .execute(conn)
        .await?;
    Ok(())
}
