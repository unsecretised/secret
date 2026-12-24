//! Secrets that code may use without the assistant seeing them.

use axum::extract::State;
use axum::http::StatusCode;
use secret_db::secrets::Secret;
use secret_tools::NewSecret;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::{CurrentUser, SignedIn};
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_secrets))
        .routes(routes!(save_secret, delete_secret))
}

/// The value is never shown.
#[derive(Serialize, ToSchema)]
pub struct SecretView {
    name: String,
    description: String,
    /// Using it does not need approval by itself.
    allow: bool,
    /// Offered only in this profile, or everywhere if null.
    profile_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

impl From<Secret> for SecretView {
    fn from(s: Secret) -> Self {
        SecretView {
            name: s.name,
            description: s.description,
            allow: s.allow,
            profile_id: s.profile_id,
            created_at: s.created_at,
            updated_at: s.updated_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct SecretList {
    items: Vec<SecretView>,
}

/// Your secrets, without their values.
#[utoipa::path(get, path = "/v1/secrets", tag = "secrets", responses(
    (status = 200, body = SecretList), (status = 401, body = ErrorBody)))]
async fn list_secrets(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<SecretList>, ApiError> {
    let all = state.engine.secrets(&user.actor).await?;
    Ok(Json(SecretList {
        items: all.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretBody {
    /// 8 to 10,000 characters. Kept encrypted. Leave out to keep the one
    /// there is.
    value: Option<String>,
    /// Told to the assistant, such as what it is for.
    #[serde(default)]
    description: String,
    /// Do not ask each time it is used. The rules for the tool still hold.
    #[serde(default)]
    allow: bool,
    /// Offer it only in this profile.
    profile_id: Option<Uuid>,
}

/// Add or replace a secret. Commands, Python, and custom tools can be given it
/// as the environment variable `name`, which has capital letters, digits, and
/// underscores. API tokens cannot do this, so that code cannot allow itself
/// more.
#[utoipa::path(put, path = "/v1/secrets/{name}", tag = "secrets", params(("name" = String, Path)), responses(
    (status = 200, body = SecretView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn save_secret(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(name): Path<String>,
    Json(body): Json<SecretBody>,
) -> Result<Json<SecretView>, ApiError> {
    let new = NewSecret {
        name,
        value: body.value,
        description: body.description,
        allow: body.allow,
        profile_id: body.profile_id,
    };
    let saved = state.engine.save_secret(&user.actor, new).await?;
    Ok(Json(saved.into()))
}

/// Remove a secret.
#[utoipa::path(delete, path = "/v1/secrets/{name}", tag = "secrets", params(("name" = String, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody)))]
async fn delete_secret(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_secret(&user.actor, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}
