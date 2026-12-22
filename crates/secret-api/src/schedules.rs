//! Messages that are sent at certain times.

use axum::extract::State;
use axum::http::StatusCode;
use secret_db::schedules::{Schedule, ScheduleRun};
use secret_tools::{NewSchedule, When};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::chats::StartedView;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};
use crate::settings::page_limit;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_schedules, create_schedule))
        .routes(routes!(get_schedule, replace_schedule, delete_schedule))
        .routes(routes!(run_schedule))
        .routes(routes!(list_schedule_runs))
}

#[derive(Serialize, ToSchema)]
pub struct ScheduleView {
    id: Uuid,
    name: String,
    cron: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    at: Option<OffsetDateTime>,
    time_zone: String,
    text: String,
    answer: bool,
    profile_id: Option<Uuid>,
    model_id: Option<Uuid>,
    chat_id: Option<Uuid>,
    /// `run` or `skip`.
    missed: String,
    /// `skip`, `wait`, or `allow`.
    overlap: String,
    enabled: bool,
    /// Up to five times when it is due next. Empty if it is disabled or over.
    #[schema(value_type = Vec<String>)]
    next: Vec<Time>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

#[derive(Serialize)]
struct Time(#[serde(with = "time::serde::rfc3339")] OffsetDateTime);

fn view(state: &AppState, s: Schedule) -> ScheduleView {
    let next = state.engine.next_times(&s, 5);
    ScheduleView {
        next: next.into_iter().map(Time).collect(),
        id: s.id,
        name: s.name,
        cron: s.cron,
        at: s.at,
        time_zone: s.time_zone,
        text: s.text,
        answer: s.answer,
        profile_id: s.profile_id,
        model_id: s.model_id,
        chat_id: s.chat_id,
        missed: s.missed,
        overlap: s.overlap,
        enabled: s.enabled,
        created_at: s.created_at,
        updated_at: s.updated_at,
    }
}

#[derive(Serialize, ToSchema)]
pub struct ScheduleList {
    items: Vec<ScheduleView>,
}

fn yes() -> bool {
    true
}

fn run() -> String {
    "run".into()
}

fn skip() -> String {
    "skip".into()
}

#[derive(Deserialize, ToSchema)]
pub struct ScheduleBody {
    name: String,
    /// Minute, hour, day of month, month, and weekday, such as
    /// `0 9 * * MON-FRI`. Give this or `at`.
    cron: Option<String>,
    /// Only once, at this time.
    #[serde(default, with = "time::serde::rfc3339::option")]
    at: Option<OffsetDateTime>,
    /// For `cron`, such as `Europe/Berlin`. Defaults to your
    /// `general.time_zone`.
    time_zone: Option<String>,
    /// What to say, as if you had written it then.
    text: String,
    /// Whether the assistant answers. Without it, the message is only a
    /// reminder.
    #[serde(default = "yes")]
    answer: bool,
    profile_id: Option<Uuid>,
    model_id: Option<Uuid>,
    /// Go on in this chat, instead of starting a new one each time.
    chat_id: Option<Uuid>,
    /// If Secret was not running at the time: `run` once as soon as it is, or
    /// `skip`.
    #[serde(default = "run")]
    missed: String,
    /// If the answer before is not finished: `skip`, `wait` for it, or `allow`
    /// both, which needs a new chat each time.
    #[serde(default = "skip")]
    overlap: String,
    #[serde(default = "yes")]
    enabled: bool,
}

async fn save(
    state: &AppState,
    user: &CurrentUser,
    id: Option<Uuid>,
    body: ScheduleBody,
) -> Result<ScheduleView, ApiError> {
    let invalid = |text: &str| {
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        ApiError::new(status, "invalid_request", text)
    };
    let when = match (body.cron, body.at) {
        (Some(cron), None) => When::Cron(cron),
        (None, Some(at)) => When::Once(at),
        _ => return Err(invalid("give either cron or at")),
    };
    if !["run", "skip"].contains(&body.missed.as_str()) {
        return Err(invalid("missed must be run or skip"));
    }
    let time_zone = match body.time_zone {
        Some(name) => name,
        None => state.engine.time_zone(&user.actor, body.profile_id).await?,
    };
    let new = NewSchedule {
        id,
        name: body.name,
        when,
        time_zone,
        text: body.text,
        answer: body.answer,
        profile_id: body.profile_id,
        model_id: body.model_id,
        chat_id: body.chat_id,
        run_missed: body.missed == "run",
        overlap: body.overlap,
        enabled: body.enabled,
    };
    let saved = state.engine.save_schedule(&user.actor, new).await?;
    Ok(view(state, saved))
}

/// Your schedules, oldest first.
#[utoipa::path(get, path = "/v1/schedules", tag = "schedules", responses(
    (status = 200, body = ScheduleList), (status = 401, body = ErrorBody)))]
async fn list_schedules(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<ScheduleList>, ApiError> {
    let all = state.engine.schedules(&user.actor).await?;
    let items = all.into_iter().map(|s| view(&state, s)).collect();
    Ok(Json(ScheduleList { items }))
}

/// Send a message to a chat at certain times. It acts with the rights you have
/// now, or fewer if you lose some.
#[utoipa::path(post, path = "/v1/schedules", tag = "schedules", responses(
    (status = 201, body = ScheduleView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn create_schedule(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<ScheduleBody>,
) -> Result<(StatusCode, Json<ScheduleView>), ApiError> {
    let saved = save(&state, &user, None, body).await?;
    Ok((StatusCode::CREATED, Json(saved)))
}

/// One schedule.
#[utoipa::path(get, path = "/v1/schedules/{id}", tag = "schedules", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ScheduleView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_schedule(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<ScheduleView>, ApiError> {
    let found = state.engine.schedule(&user.actor, id).await?;
    Ok(Json(view(&state, found)))
}

/// Replace a schedule. Its history stays.
#[utoipa::path(put, path = "/v1/schedules/{id}", tag = "schedules", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ScheduleView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn replace_schedule(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<ScheduleBody>,
) -> Result<Json<ScheduleView>, ApiError> {
    Ok(Json(save(&state, &user, Some(id), body).await?))
}

/// Delete a schedule. Chats it started stay.
#[utoipa::path(delete, path = "/v1/schedules/{id}", tag = "schedules", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_schedule(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_schedule(&user.actor, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Run a schedule now, also if it is disabled. Its times do not change.
#[utoipa::path(post, path = "/v1/schedules/{id}/run", tag = "schedules", params(("id" = Uuid, Path)), responses(
    (status = 201, body = StartedView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody)))]
async fn run_schedule(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<StartedView>), ApiError> {
    let sent = state.engine.run_schedule(&user.actor, id).await?;
    Ok(crate::chats::started(sent))
}

#[derive(Deserialize, IntoParams)]
pub struct RunsQuery {
    /// From 1 to 200. Defaults to 50. The last 100 are kept.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct ScheduleRunView {
    #[serde(with = "time::serde::rfc3339")]
    due_at: OffsetDateTime,
    /// `started`, `skipped`, or `failed`. How a started answer went is in the
    /// run.
    state: String,
    /// Why it did not start.
    reason: Option<String>,
    /// Someone asked for it.
    manual: bool,
    chat_id: Option<Uuid>,
    run_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<ScheduleRun> for ScheduleRunView {
    fn from(r: ScheduleRun) -> Self {
        ScheduleRunView {
            due_at: r.due_at,
            state: r.state,
            reason: r.reason,
            manual: r.manual,
            chat_id: r.chat_id,
            run_id: r.run_id,
            created_at: r.created_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ScheduleRunList {
    items: Vec<ScheduleRunView>,
}

/// What came of a schedule's times, newest first.
#[utoipa::path(get, path = "/v1/schedules/{id}/runs", tag = "schedules", params(("id" = Uuid, Path), RunsQuery), responses(
    (status = 200, body = ScheduleRunList), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn list_schedule_runs(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<RunsQuery>,
) -> Result<Json<ScheduleRunList>, ApiError> {
    let limit = page_limit(&state, &user, query.limit).await?;
    let runs = state.engine.schedule_runs(&user.actor, id, limit).await?;
    let items = runs.into_iter().map(Into::into).collect();
    Ok(Json(ScheduleRunList { items }))
}
