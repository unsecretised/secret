//! Managing other people's accounts.

use axum::extract::State;
use axum::http::StatusCode;
use secret_auth::StatusChange;
use secret_db::users::User;
use secret_types::{Permission, Role, UserStatus};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};
use crate::settings::page_limit;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_users))
        .routes(routes!(get_user, delete_user))
        .routes(routes!(approve_user))
        .routes(routes!(reject_user))
        .routes(routes!(suspend_user))
        .routes(routes!(reactivate_user))
        .routes(routes!(set_user_role))
        .routes(routes!(set_user_permission, reset_user_permission))
}

/// An account. Never includes anything the user has stored.
#[derive(Serialize, ToSchema)]
pub struct UserView {
    id: Uuid,
    handle: String,
    display_name: String,
    /// `admin` or `user`.
    role: &'static str,
    /// `pending`, `active`, `suspended`, or `rejected`.
    status: &'static str,
    permissions: Vec<&'static str>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<User> for UserView {
    fn from(user: User) -> Self {
        UserView {
            id: user.id,
            handle: user.handle,
            display_name: user.display_name,
            role: user.role.as_str(),
            status: user.status.as_str(),
            permissions: user.permissions.iter().map(Permission::as_str).collect(),
            created_at: user.created_at,
        }
    }
}

#[derive(Deserialize, IntoParams)]
pub struct UserQuery {
    /// Only users with this status, such as `pending`.
    status: Option<String>,
    /// `next_cursor` from the previous page.
    cursor: Option<Uuid>,
    /// From 1 to 200. Defaults to the `api.default_page_size` setting.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct UserList {
    items: Vec<UserView>,
    /// Null on the last page.
    next_cursor: Option<Uuid>,
}

/// Users, oldest first. Needs `users.manage`, like everything here.
#[utoipa::path(get, path = "/v1/users", tag = "users", params(UserQuery), responses(
    (status = 200, body = UserList), (status = 401, body = ErrorBody),
    (status = 403, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn list_users(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<UserQuery>,
) -> Result<Json<UserList>, ApiError> {
    let status = query
        .status
        .map(|s| {
            UserStatus::parse(&s).ok_or_else(|| {
                ApiError::invalid("status must be one of: pending, active, suspended, rejected")
            })
        })
        .transpose()?;
    let limit = page_limit(&state, &user, query.limit).await?;
    // One extra row shows whether another page exists.
    let mut users = state
        .auth
        .users(&user.actor, status, query.cursor, limit + 1)
        .await?;
    let more = users.len() > limit as usize;
    users.truncate(limit as usize);
    Ok(Json(UserList {
        next_cursor: users.last().filter(|_| more).map(|u| u.id),
        items: users.into_iter().map(Into::into).collect(),
    }))
}

/// One user.
#[utoipa::path(get, path = "/v1/users/{id}", tag = "users", params(("id" = Uuid, Path)), responses(
    (status = 200, body = UserView), (status = 401, body = ErrorBody),
    (status = 403, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_user(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<UserView>, ApiError> {
    Ok(Json(state.auth.user(&user.actor, id).await?.into()))
}

#[derive(Deserialize, IntoParams)]
pub struct ConfirmQuery {
    /// Must be true.
    #[serde(default)]
    confirm: bool,
}

/// Delete a user and everything they own. This cannot be undone.
#[utoipa::path(delete, path = "/v1/users/{id}", tag = "users", params(("id" = Uuid, Path), ConfirmQuery), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 409, body = ErrorBody)))]
async fn delete_user(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<ConfirmQuery>,
) -> Result<StatusCode, ApiError> {
    // Read now, as they are gone from the database afterwards.
    let commands = state.engine.command_ids(id).await?;
    state
        .auth
        .delete_user(&user.actor, id, query.confirm)
        .await?;
    state.engine.forget_user(id, &commands).await;
    Ok(StatusCode::NO_CONTENT)
}

macro_rules! status_route {
    ($name:ident, $path:literal, $change:ident, $doc:literal) => {
        #[doc = $doc]
        #[utoipa::path(post, path = $path, tag = "users", params(("id" = Uuid, Path)), responses(
            (status = 200, body = UserView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
            (status = 404, body = ErrorBody), (status = 409, body = ErrorBody)))]
        async fn $name(
            State(state): State<AppState>,
            user: CurrentUser,
            Path(id): Path<Uuid>,
        ) -> Result<Json<UserView>, ApiError> {
            let changed = state
                .auth
                .change_status(&user.actor, id, StatusChange::$change)
                .await?;
            if changed.status == UserStatus::Suspended {
                state.engine.halt_user(id).await?;
            }
            Ok(Json(changed.into()))
        }
    };
}
status_route!(
    approve_user,
    "/v1/users/{id}/approve",
    Approve,
    "Let a pending or rejected user in."
);
status_route!(
    reject_user,
    "/v1/users/{id}/reject",
    Reject,
    "Turn a pending user away."
);
status_route!(
    suspend_user,
    "/v1/users/{id}/suspend",
    Suspend,
    "Block a user and end their sessions at once."
);
status_route!(
    reactivate_user,
    "/v1/users/{id}/reactivate",
    Reactivate,
    "Let a suspended user back in."
);

#[derive(Deserialize, ToSchema)]
pub struct RoleBody {
    /// `admin` or `user`.
    role: String,
    /// Must be true.
    #[serde(default)]
    confirm: bool,
}

/// Change a user's role. Needs `permissions.manage`. Resets their permissions
/// to the new role's defaults.
#[utoipa::path(put, path = "/v1/users/{id}/role", tag = "users", params(("id" = Uuid, Path)), responses(
    (status = 200, body = UserView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn set_user_role(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<RoleBody>,
) -> Result<Json<UserView>, ApiError> {
    let role = Role::parse(&body.role)
        .ok_or_else(|| ApiError::invalid("role must be one of: admin, user"))?;
    let changed = state
        .auth
        .set_role(&user.actor, id, role, body.confirm)
        .await?;
    Ok(Json(changed.into()))
}

#[derive(Deserialize, ToSchema)]
pub struct PermissionBody {
    allowed: bool,
    /// Must be true.
    #[serde(default)]
    confirm: bool,
}

fn permission(name: &str) -> Result<Permission, ApiError> {
    Permission::parse(name).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("there is no permission named {name}"),
        )
    })
}

/// Grant or deny one permission. Needs `permissions.manage`.
#[utoipa::path(put, path = "/v1/users/{id}/permissions/{permission}", tag = "users",
    params(("id" = Uuid, Path), ("permission" = String, Path)), responses(
    (status = 200, body = UserView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn set_user_permission(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((id, name)): Path<(Uuid, String)>,
    Json(body): Json<PermissionBody>,
) -> Result<Json<UserView>, ApiError> {
    let changed = state
        .auth
        .set_permission(
            &user.actor,
            id,
            permission(&name)?,
            Some(body.allowed),
            body.confirm,
        )
        .await?;
    Ok(Json(changed.into()))
}

/// Return one permission to the role's default. Needs `permissions.manage`.
#[utoipa::path(delete, path = "/v1/users/{id}/permissions/{permission}", tag = "users",
    params(("id" = Uuid, Path), ("permission" = String, Path), ConfirmQuery), responses(
    (status = 200, body = UserView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 409, body = ErrorBody)))]
async fn reset_user_permission(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((id, name)): Path<(Uuid, String)>,
    Query(query): Query<ConfirmQuery>,
) -> Result<Json<UserView>, ApiError> {
    let changed = state
        .auth
        .set_permission(&user.actor, id, permission(&name)?, None, query.confirm)
        .await?;
    Ok(Json(changed.into()))
}
