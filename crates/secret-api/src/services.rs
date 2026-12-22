//! Programs that Secret keeps running.

use std::collections::BTreeMap;

use axum::extract::State;
use axum::http::StatusCode;
use secret_db::services::Service;
use secret_tools::services::NewService;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::{CurrentUser, SignedIn};
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_services, create_service))
        .routes(routes!(get_service, replace_service, delete_service))
        .routes(routes!(start_service))
        .routes(routes!(stop_service))
        .routes(routes!(read_service_log))
}

#[derive(Serialize, ToSchema)]
pub struct ServiceView {
    id: Uuid,
    name: String,
    command: String,
    directory: Option<String>,
    /// Names of its environment variables. Values are never shown.
    env_names: Vec<String>,
    /// On 127.0.0.1, where it runs. It is given to it as `PORT`.
    port: Option<i32>,
    health_path: Option<String>,
    restart: String,
    /// It should be running, also after Secret restarts.
    enabled: bool,
    profile_id: Option<Uuid>,
    /// `stopped`, `running`, `waiting` (to be started again), or `failed`.
    state: String,
    /// Why it last ended.
    error: Option<String>,
    /// How often it was started again by itself.
    restarts: i32,
    /// The command it runs as, or ran as last.
    command_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

fn view(state: &AppState, s: Service) -> ServiceView {
    ServiceView {
        env_names: state.engine.service_env(&s),
        id: s.id,
        name: s.name,
        command: s.command,
        directory: s.directory,
        port: s.port,
        health_path: s.health_path,
        restart: s.restart,
        enabled: s.enabled,
        profile_id: s.profile_id,
        state: s.state,
        error: s.error,
        restarts: s.restarts,
        command_id: s.command_id,
        created_at: s.created_at,
        updated_at: s.updated_at,
    }
}

#[derive(Serialize, ToSchema)]
pub struct ServiceList {
    items: Vec<ServiceView>,
}

fn always() -> String {
    "always".into()
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
pub struct ServiceBody {
    /// Lowercase letters, digits, and hyphens.
    name: String,
    /// For the shell, where your commands run. It must stay in the foreground.
    command: String,
    directory: Option<String>,
    /// Environment variables, such as passwords. Kept encrypted. Leave out to
    /// keep those there are.
    env: Option<BTreeMap<String, String>>,
    /// Give it a port of its own, as `PORT`.
    #[serde(default)]
    needs_port: bool,
    /// A path that answers well (2xx) while it works. After three bad answers
    /// in a row, it is started again.
    health_path: Option<String>,
    /// When it ends: start it again `always`, `on_failure`, or `never`. The
    /// wait in between grows up to five minutes.
    #[serde(default = "always")]
    restart: String,
    #[serde(default = "yes")]
    enabled: bool,
    profile_id: Option<Uuid>,
}

fn new(id: Option<Uuid>, body: ServiceBody) -> NewService {
    NewService {
        id,
        name: body.name,
        command: body.command,
        directory: body.directory,
        env: body.env,
        needs_port: body.needs_port,
        health_path: body.health_path,
        restart: body.restart,
        enabled: body.enabled,
        profile_id: body.profile_id,
    }
}

/// Your services, oldest first.
#[utoipa::path(get, path = "/v1/services", tag = "services", responses(
    (status = 200, body = ServiceList), (status = 401, body = ErrorBody)))]
async fn list_services(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<ServiceList>, ApiError> {
    let all = state.engine.services(&user.actor).await?;
    let items = all.into_iter().map(|s| view(&state, s)).collect();
    Ok(Json(ServiceList { items }))
}

/// Keep a program running: on this machine for those who may run commands
/// there, or else in your sandbox.
#[utoipa::path(post, path = "/v1/services", tag = "services", responses(
    (status = 201, body = ServiceView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn create_service(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Json(body): Json<ServiceBody>,
) -> Result<(StatusCode, Json<ServiceView>), ApiError> {
    let saved = state.engine.save_service(&user.actor, new(None, body));
    let saved = saved.await?;
    Ok((StatusCode::CREATED, Json(view(&state, saved))))
}

/// One service.
#[utoipa::path(get, path = "/v1/services/{id}", tag = "services", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ServiceView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_service(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<ServiceView>, ApiError> {
    let found = state.engine.service(&user.actor, id).await?;
    Ok(Json(view(&state, found)))
}

/// Replace a service, and start it again if it is enabled. It keeps its port.
#[utoipa::path(put, path = "/v1/services/{id}", tag = "services", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ServiceView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn replace_service(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<Uuid>,
    Json(body): Json<ServiceBody>,
) -> Result<Json<ServiceView>, ApiError> {
    let saved = state.engine.save_service(&user.actor, new(Some(id), body));
    let saved = saved.await?;
    Ok(Json(view(&state, saved)))
}

async fn manage(
    state: &AppState,
    user: &CurrentUser,
    id: Uuid,
    action: &str,
) -> Result<StatusCode, ApiError> {
    let done = state.engine.manage_service(&user.actor, id, action);
    done.await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Stop a service and delete it. Files it wrote stay.
#[utoipa::path(delete, path = "/v1/services/{id}", tag = "services", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_service(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    manage(&state, &user, id, "delete").await
}

/// Start a service, or start it again if it is running.
#[utoipa::path(post, path = "/v1/services/{id}/start", tag = "services", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn start_service(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    manage(&state, &user, id, "start").await
}

/// Stop a service. It stays stopped until it is started.
#[utoipa::path(post, path = "/v1/services/{id}/stop", tag = "services", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn stop_service(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    manage(&state, &user, id, "stop").await
}

#[derive(Deserialize, IntoParams)]
pub struct LogQuery {
    /// From 1 to 1048576. Defaults to 65536.
    bytes: Option<u64>,
}

#[derive(Serialize, ToSchema)]
pub struct ServiceLog {
    text: String,
}

/// The end of what a service has printed since it last started.
#[utoipa::path(get, path = "/v1/services/{id}/log", tag = "services", params(("id" = Uuid, Path), LogQuery), responses(
    (status = 200, body = ServiceLog), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn read_service_log(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<LogQuery>,
) -> Result<Json<ServiceLog>, ApiError> {
    let bytes = query.bytes.unwrap_or(1 << 16).clamp(1, 1 << 20);
    let text = state.engine.service_log(&user.actor, id, bytes).await?;
    Ok(Json(ServiceLog { text }))
}
