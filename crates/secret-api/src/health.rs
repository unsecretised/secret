use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use secret_types::Permission;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::AppState;
use crate::auth::{AuthMode, CurrentUser};
use crate::error::{ApiError, ErrorBody};

const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(ready))
        .routes(routes!(ready_alias))
        .routes(routes!(live))
        .routes(routes!(status))
}

/// Public, so it says nothing beyond whether Secret works.
#[derive(Serialize, ToSchema)]
pub struct Health {
    /// `ok` or `unavailable`.
    status: &'static str,
}

/// The process is running.
#[utoipa::path(get, path = "/health/live", tag = "health", security(()), responses((status = 200, body = Health)))]
pub async fn live() -> Json<Health> {
    Json(Health { status: "ok" })
}

/// Secret can serve requests: the database works and its schema is current.
#[utoipa::path(get, path = "/health", tag = "health", security(()), responses(
    (status = 200, body = Health), (status = 503, body = Health)))]
pub async fn ready(State(state): State<AppState>) -> (StatusCode, Json<Health>) {
    let check = tokio::time::timeout(CHECK_TIMEOUT, secret_db::pending_migrations(&state.db));
    match check.await {
        Ok(Ok(0)) => (StatusCode::OK, Json(Health { status: "ok" })),
        failure => {
            tracing::warn!(?failure, "readiness check failed");
            let body = Health {
                status: "unavailable",
            };
            (StatusCode::SERVICE_UNAVAILABLE, Json(body))
        }
    }
}

/// The same as `/health`.
#[utoipa::path(get, path = "/health/ready", tag = "health", security(()), responses(
    (status = 200, body = Health), (status = 503, body = Health)))]
pub async fn ready_alias(state: State<AppState>) -> (StatusCode, Json<Health>) {
    ready(state).await
}

#[derive(Serialize, ToSchema)]
pub struct Status {
    version: &'static str,
    uptime_seconds: u64,
    development_mode: bool,
    postgres_version: String,
    database_latency_ms: f64,
    pending_migrations: usize,
}

/// Server details. Needs `system.configure`.
#[utoipa::path(get, path = "/v1/status", operation_id = "get_status", tag = "health", responses(
    (status = 200, body = Status), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
pub async fn status(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<Status>, ApiError> {
    user.require(Permission::SystemConfigure)?;
    let start = Instant::now();
    secret_db::ping(&state.db).await?;
    let latency = start.elapsed();
    Ok(Json(Status {
        version: env!("CARGO_PKG_VERSION"),
        uptime_seconds: state.started.elapsed().as_secs(),
        development_mode: matches!(state.mode, AuthMode::Development { .. }),
        postgres_version: secret_db::server_info(&state.db).await?.version,
        database_latency_ms: latency.as_secs_f64() * 1000.0,
        pending_migrations: secret_db::pending_migrations(&state.db).await?,
    }))
}
