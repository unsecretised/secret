//! Push notifications, and the devices that get them.

use axum::extract::State;
use axum::http::StatusCode;
use secret_auth::Credential;
use secret_core::PushStatus;
use secret_db::notifications::{Device, Notification};
use secret_types::Permission;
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
use crate::settings::page_limit;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_devices, save_device))
        .routes(routes!(delete_device))
        .routes(routes!(test_device))
        .routes(routes!(list_notifications))
        .routes(routes!(get_push_status))
        .routes(routes!(set_push_key, delete_push_key))
}

#[derive(Serialize, ToSchema)]
pub struct DeviceView {
    id: Uuid,
    name: String,
    /// `production` or `sandbox`.
    environment: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

impl From<Device> for DeviceView {
    fn from(d: Device) -> Self {
        DeviceView {
            id: d.id,
            name: d.name,
            environment: if d.sandbox { "sandbox" } else { "production" }.into(),
            created_at: d.created_at,
            updated_at: d.updated_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct DeviceList {
    items: Vec<DeviceView>,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
enum Environment {
    Production,
    Sandbox,
}

#[derive(Deserialize, ToSchema)]
pub struct DeviceBody {
    /// The device token that iOS or macOS gave the app, in hexadecimal.
    token: String,
    name: String,
    /// `sandbox` if the app was installed by Xcode, otherwise `production`,
    /// also for TestFlight.
    environment: Environment,
}

/// Your devices that get notifications.
#[utoipa::path(get, path = "/v1/devices", tag = "notifications", responses(
    (status = 200, body = DeviceList), (status = 401, body = ErrorBody)))]
async fn list_devices(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<DeviceList>, ApiError> {
    let all = state.engine.devices(&user.actor).await?;
    let items = all.into_iter().map(Into::into).collect();
    Ok(Json(DeviceList { items }))
}

/// Get notifications on this device. Call this whenever the app starts: the
/// same token again updates the device. It is removed when you sign out there.
#[utoipa::path(post, path = "/v1/devices", tag = "notifications", responses(
    (status = 200, body = DeviceView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn save_device(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Json(body): Json<DeviceBody>,
) -> Result<Json<DeviceView>, ApiError> {
    let session = match user.identity.credential {
        Credential::Session(id) => Some(id),
        _ => None,
    };
    let sandbox = matches!(body.environment, Environment::Sandbox);
    let engine = &state.engine;
    let saved = engine.save_device(&user.actor, session, &body.token, sandbox, &body.name);
    Ok(Json(saved.await?.into()))
}

/// Send nothing to this device any more.
#[utoipa::path(delete, path = "/v1/devices/{id}", tag = "notifications", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_device(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_device(&user.actor, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Send a notification to this device now, and say what Apple answered.
#[utoipa::path(post, path = "/v1/devices/{id}/test", tag = "notifications", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody), (status = 502, body = ErrorBody)))]
async fn test_device(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.engine.test_device(&user.actor, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct NotificationView {
    id: Uuid,
    /// `response_finished`, `waiting`, `job_finished`, `schedule_finished`,
    /// `webhook_finished`, `sign_up`, or `assistant`.
    event: String,
    /// With its content, also if the notification itself hid it.
    title: String,
    body: String,
    chat_id: Option<Uuid>,
    run_id: Option<Uuid>,
    /// `pending`, `sent`, `unsent` (turned off, no device, or not set up), or
    /// `failed`.
    state: String,
    error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<Notification> for NotificationView {
    fn from(n: Notification) -> Self {
        NotificationView {
            id: n.id,
            event: n.event,
            title: n.title,
            body: n.body,
            chat_id: n.chat_id,
            run_id: n.run_id,
            state: n.state,
            error: n.error,
            created_at: n.created_at,
        }
    }
}

#[derive(Deserialize, IntoParams)]
pub struct NotificationsQuery {
    /// `next_cursor` of the page before.
    cursor: Option<Uuid>,
    /// From 1 to 200. Defaults to 50.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct NotificationPage {
    items: Vec<NotificationView>,
    next_cursor: Option<Uuid>,
}

/// What you were told, or would have been, in the last 30 days. Newest first.
#[utoipa::path(get, path = "/v1/notifications", tag = "notifications", params(NotificationsQuery), responses(
    (status = 200, body = NotificationPage), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn list_notifications(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<NotificationsQuery>,
) -> Result<Json<NotificationPage>, ApiError> {
    let limit = page_limit(&state, &user, query.limit).await?;
    let engine = &state.engine;
    let found = engine.notifications(&user.actor, query.cursor, limit + 1);
    let mut items = found.await?;
    let more = items.len() as i64 > limit;
    items.truncate(limit as usize);
    Ok(Json(NotificationPage {
        next_cursor: items.last().filter(|_| more).map(|n| n.id),
        items: items.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Serialize, ToSchema)]
pub struct PushView {
    ready: bool,
    /// What is still to be set, such as `apns.topic`.
    missing: Vec<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    key_saved_at: Option<OffsetDateTime>,
}

impl From<PushStatus> for PushView {
    fn from(s: PushStatus) -> Self {
        PushView {
            ready: s.missing.is_empty(),
            missing: s.missing.into_iter().map(Into::into).collect(),
            key_saved_at: s.key_saved_at,
        }
    }
}

/// Whether this server can send notifications.
#[utoipa::path(get, path = "/v1/push", tag = "notifications", responses(
    (status = 200, body = PushView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn get_push_status(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<PushView>, ApiError> {
    user.require(Permission::SystemConfigure)?;
    Ok(Json(state.engine.push_status().await?.into()))
}

#[derive(Deserialize, ToSchema)]
pub struct PushKeyBody {
    /// The contents of the `.p8` file from Apple. Kept encrypted, and never
    /// shown again.
    key: String,
}

/// Set or replace the key that signs notifications. Its ID, your team's ID,
/// and the app's bundle ID are the settings `apns.*`.
#[utoipa::path(put, path = "/v1/push/key", tag = "notifications", responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn set_push_key(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Json(body): Json<PushKeyBody>,
) -> Result<StatusCode, ApiError> {
    user.require(Permission::SystemConfigure)?;
    let set = state.engine.set_push_key(&user.actor, Some(&body.key));
    set.await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove the key. No more notifications are sent.
#[utoipa::path(delete, path = "/v1/push/key", tag = "notifications", responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn delete_push_key(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<StatusCode, ApiError> {
    user.require(Permission::SystemConfigure)?;
    state.engine.set_push_key(&user.actor, None).await?;
    Ok(StatusCode::NO_CONTENT)
}
