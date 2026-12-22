//! Following and stopping answers, and the queue.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use secret_db::runs::Run;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_run))
        .routes(routes!(follow_run))
        .routes(routes!(stop_run))
        .routes(routes!(get_queue))
}

/// The writing of one answer.
#[derive(Serialize, ToSchema)]
pub struct RunView {
    id: Uuid,
    chat_id: Uuid,
    message_id: Uuid,
    /// `queued`, `running`, `waiting` (for your approval or answer), `complete`, `stopped`, `failed`, or `interrupted`.
    state: String,
}

impl From<Run> for RunView {
    fn from(run: Run) -> Self {
        RunView {
            id: run.id,
            chat_id: run.chat_id,
            message_id: run.message_id,
            state: run.state,
        }
    }
}

/// One run.
#[utoipa::path(get, path = "/v1/runs/{id}", tag = "runs", params(("id" = Uuid, Path)), responses(
    (status = 200, body = RunView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_run(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<RunView>, ApiError> {
    Ok(Json(state.engine.run(&user.actor, id).await?.into()))
}

/// Stop an answer, or cancel it if it is queued. What was written is kept.
/// Does nothing if it has already ended.
#[utoipa::path(post, path = "/v1/runs/{id}/stop", tag = "runs", params(("id" = Uuid, Path)), responses(
    (status = 200, body = RunView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn stop_run(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<RunView>, ApiError> {
    Ok(Json(state.engine.stop(&user.actor, id).await?.into()))
}

#[derive(Deserialize, IntoParams)]
pub struct FollowQuery {
    /// Skip events up to this number. The `Last-Event-ID` header does the
    /// same and wins.
    #[serde(default)]
    after: i32,
}

/// Follow an answer as server-sent events. Disconnecting does not stop it.
/// Each event has a number as its `id`; to resume, send the last one you got
/// as `Last-Event-ID`.
///
/// Events, each with JSON data:
/// - `queue`: `position` among those waiting for the same machine or endpoint
/// - `start`: `model`, `endpoint`, `model_id`
/// - `summarising`: older messages are being summarised to make room
/// - `memory`: `items` found in memory for this message
/// - `thinking` and `text`: more `text` to append
/// - `tool_start`: `id`, `name`, and `arguments` as JSON text; the assistant uses a tool
/// - `tool_output`: `id`, `ok`, and the `text` it was given back
/// - `retry`: `error`; a model failed before saying anything, so the next is tried
/// - `done`: `status`, `error`, `message_id`, and token counts and times. Always last.
///
/// Ignore events you do not know; more will be added.
#[utoipa::path(get, path = "/v1/runs/{id}/events", tag = "runs",
    params(("id" = Uuid, Path), FollowQuery, ("Last-Event-ID" = Option<i32>, Header)), responses(
    (status = 200, content_type = "text/event-stream", body = String),
    (status = 204, description = "It has ended and you have every event"),
    (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 410, body = ErrorBody, description = "It ended over an hour ago; read the chat instead"),
    (status = 422, body = ErrorBody)))]
async fn follow_run(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<FollowQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let after = match headers.get("last-event-id") {
        None => query.after,
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| ApiError::invalid("Last-Event-ID must be a number"))?,
    };
    let Some(events) = state.engine.events(&user.actor, id, after).await? else {
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let stream = futures_util::stream::unfold(events, |mut events| async move {
        match events.next().await {
            Ok(event) => {
                let event = event?;
                let data = event.data.to_string();
                let sent = Event::default()
                    .id(event.seq.to_string())
                    .event(event.kind)
                    .data(data);
                Some((Ok::<_, Infallible>(sent), events))
            }
            Err(error) => {
                // The client reconnects and resumes.
                tracing::error!(%error, "could not read events");
                None
            }
        }
    });
    let keep_alive = KeepAlive::new().interval(Duration::from_secs(15));
    Ok(Sse::new(stream).keep_alive(keep_alive).into_response())
}

#[derive(Serialize, ToSchema)]
pub struct QueuedRun {
    run_id: Uuid,
    chat_id: Uuid,
    /// Place among those waiting for the same machine or endpoint, from 1.
    position: usize,
}

/// Percent in use, from 0 to 100. Null where it cannot be read.
#[derive(Serialize, ToSchema)]
pub struct LoadView {
    gpu: Option<f64>,
    memory: Option<f64>,
    cpu: Option<f64>,
}

#[derive(Serialize, ToSchema)]
pub struct QueueView {
    /// Your own waiting chats, next first.
    waiting: Vec<QueuedRun>,
    /// Everyone's.
    total_waiting: usize,
    total_running: usize,
    /// The machine's load now. Decisions use an average of the last seconds.
    load: LoadView,
}

/// What is waiting, and how busy the machine is.
#[utoipa::path(get, path = "/v1/queue", tag = "runs", responses(
    (status = 200, body = QueueView), (status = 401, body = ErrorBody)))]
async fn get_queue(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<QueueView>, ApiError> {
    let queue = state.engine.queue(&user.actor).await?;
    let round = |n: Option<f64>| n.map(|n| (n * 10.0).round() / 10.0);
    Ok(Json(QueueView {
        waiting: queue
            .waiting
            .into_iter()
            .map(|i| QueuedRun {
                run_id: i.run_id,
                chat_id: i.chat_id,
                position: i.position,
            })
            .collect(),
        total_waiting: queue.total_waiting,
        total_running: queue.total_running,
        load: LoadView {
            gpu: round(queue.load.gpu),
            memory: round(queue.load.memory),
            cpu: round(queue.load.cpu),
        },
    }))
}
