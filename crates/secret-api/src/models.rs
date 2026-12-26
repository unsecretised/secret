//! Model endpoints, their models, and which model does which job.

use axum::extract::State;
use axum::http::StatusCode;
use secret_db::models::{Endpoint, Model};
use secret_models::{EndpointChanges, NewEndpoint, Role};
use secret_types::Permission;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_endpoints, add_endpoint))
        .routes(routes!(get_endpoint, change_endpoint, delete_endpoint))
        .routes(routes!(test_endpoint))
        .routes(routes!(list_models))
        .routes(routes!(edit_model))
        .routes(routes!(list_model_roles))
        .routes(routes!(set_model_role))
}

/// Tells `null` (remove it) from a missing field (leave it).
pub fn nullable<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

/// A server that follows the OpenAI API.
#[derive(Serialize, ToSchema)]
pub struct EndpointView {
    id: Uuid,
    name: String,
    /// Null for shared endpoints, unless you may configure the system.
    base_url: Option<String>,
    /// Whether a key is stored. The key itself is never returned.
    has_api_key: bool,
    /// Available to everyone.
    shared: bool,
    /// Runs on Secret's own machine, so the machine's load decides how many
    /// chats run at once.
    is_local: bool,
    /// For endpoints that are not local: how many chats run at once.
    max_concurrent: i32,
}

fn endpoint_view(user: &CurrentUser, e: Endpoint) -> EndpointView {
    let shared = e.user_id.is_none();
    let hide = shared && !user.actor.can(Permission::SystemConfigure);
    EndpointView {
        id: e.id,
        name: e.name,
        base_url: (!hide).then_some(e.base_url),
        has_api_key: e.api_key.is_some(),
        shared,
        is_local: e.is_local,
        max_concurrent: e.max_concurrent,
    }
}

#[derive(Serialize, ToSchema)]
pub struct EndpointList {
    items: Vec<EndpointView>,
}

/// Your endpoints and the shared ones.
#[utoipa::path(get, path = "/v1/endpoints", tag = "models", responses(
    (status = 200, body = EndpointList), (status = 401, body = ErrorBody)))]
async fn list_endpoints(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<EndpointList>, ApiError> {
    let all = state.engine.models().endpoints(&user.actor).await?;
    let items = all.into_iter().map(|e| endpoint_view(&user, e)).collect();
    Ok(Json(EndpointList { items }))
}

fn default_limit() -> i32 {
    4
}

#[derive(Deserialize, ToSchema)]
pub struct NewEndpointBody {
    name: String,
    /// Up to and including the version, like `https://api.example.com/v1`.
    /// Must be a public https address, unless you may configure the system.
    base_url: String,
    /// Can be added later.
    api_key: Option<String>,
    /// Offer it to everyone. Needs `system.configure`.
    #[serde(default)]
    shared: bool,
    /// It runs on Secret's own machine. Needs `system.configure`.
    #[serde(default)]
    is_local: bool,
    #[serde(default = "default_limit")]
    max_concurrent: i32,
}

/// Add an endpoint. Test it next, to find its models.
#[utoipa::path(post, path = "/v1/endpoints", tag = "models", responses(
    (status = 201, body = EndpointView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn add_endpoint(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<NewEndpointBody>,
) -> Result<(StatusCode, Json<EndpointView>), ApiError> {
    let new = NewEndpoint {
        name: body.name,
        base_url: body.base_url,
        api_key: body.api_key,
        shared: body.shared,
        is_local: body.is_local,
        max_concurrent: body.max_concurrent,
    };
    let added = state.engine.models().add_endpoint(&user.actor, new).await?;
    Ok((StatusCode::CREATED, Json(endpoint_view(&user, added))))
}

/// One endpoint.
#[utoipa::path(get, path = "/v1/endpoints/{id}", tag = "models", params(("id" = Uuid, Path)), responses(
    (status = 200, body = EndpointView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_endpoint(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<EndpointView>, ApiError> {
    let endpoint = state.engine.models().endpoint(&user.actor, id).await?;
    Ok(Json(endpoint_view(&user, endpoint)))
}

#[derive(Deserialize, ToSchema)]
pub struct EndpointChangesBody {
    name: Option<String>,
    /// Moving to another host needs `api_key` again, or null.
    base_url: Option<String>,
    /// Null removes the stored key.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    api_key: Option<Option<String>>,
    is_local: Option<bool>,
    max_concurrent: Option<i32>,
}

/// Change an endpoint. Fields left out stay as they are.
#[utoipa::path(patch, path = "/v1/endpoints/{id}", tag = "models", params(("id" = Uuid, Path)), responses(
    (status = 200, body = EndpointView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn change_endpoint(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<EndpointChangesBody>,
) -> Result<Json<EndpointView>, ApiError> {
    let changes = EndpointChanges {
        name: body.name,
        base_url: body.base_url,
        api_key: body.api_key,
        is_local: body.is_local,
        max_concurrent: body.max_concurrent,
    };
    let models = state.engine.models();
    let changed = models.change_endpoint(&user.actor, id, changes).await?;
    Ok(Json(endpoint_view(&user, changed)))
}

/// Remove an endpoint, its models, and their roles. Chats keep their messages.
#[utoipa::path(delete, path = "/v1/endpoints/{id}", tag = "models", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody)))]
async fn delete_endpoint(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state
        .engine
        .models()
        .delete_endpoint(&user.actor, id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct TestResult {
    /// How long the server took to answer.
    milliseconds: u64,
    models: usize,
}

/// Connect to an endpoint and record the models it offers. Models that are
/// gone are kept, marked unavailable.
#[utoipa::path(post, path = "/v1/endpoints/{id}/test", tag = "models", params(("id" = Uuid, Path)), responses(
    (status = 200, body = TestResult), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 502, body = ErrorBody, description = "The model server did not answer properly")))]
async fn test_endpoint(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<TestResult>, ApiError> {
    let report = state.engine.models().test_endpoint(&user.actor, id).await?;
    Ok(Json(TestResult {
        milliseconds: report.milliseconds,
        models: report.models,
    }))
}

#[derive(Serialize, ToSchema)]
pub struct ModelView {
    id: Uuid,
    endpoint_id: Uuid,
    name: String,
    /// In tokens. Null if unknown; `chat.default_context_length` is assumed.
    context_length: Option<i32>,
    /// Any of `tools`, `vision`, `reasoning`, `embeddings`, `reranking`,
    /// `transcription`, and `speech`. Servers do not report these, so check them.
    capabilities: Vec<String>,
    /// False if the endpoint no longer lists it.
    available: bool,
}

impl From<Model> for ModelView {
    fn from(m: Model) -> Self {
        ModelView {
            id: m.id,
            endpoint_id: m.endpoint_id,
            name: m.name,
            context_length: m.context_length,
            capabilities: m.capabilities,
            available: m.available,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ModelList {
    items: Vec<ModelView>,
}

/// Every model you can use.
#[utoipa::path(get, path = "/v1/models", tag = "models", responses(
    (status = 200, body = ModelList), (status = 401, body = ErrorBody)))]
async fn list_models(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<ModelList>, ApiError> {
    let all = state.engine.models().models(&user.actor).await?;
    let items = all.into_iter().map(Into::into).collect();
    Ok(Json(ModelList { items }))
}

#[derive(Deserialize, ToSchema)]
pub struct ModelBody {
    /// Null if unknown.
    context_length: Option<i32>,
    capabilities: Vec<String>,
}

/// Correct what is known about a model. Later tests will not overwrite it.
#[utoipa::path(put, path = "/v1/models/{id}", tag = "models", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ModelView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn edit_model(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<ModelBody>,
) -> Result<Json<ModelView>, ApiError> {
    let models = state.engine.models();
    let model = models
        .edit_model(&user.actor, id, body.context_length, &body.capabilities)
        .await?;
    Ok(Json(model.into()))
}

#[derive(Serialize, ToSchema)]
pub struct RoleView {
    /// `chat`, `utility` (titles and summaries), `embeddings`, `reranking`,
    /// `transcription` (of what you say), or `speech` (reading aloud).
    role: &'static str,
    /// Your own choice, best first. If empty, `shared` applies.
    own: Vec<Uuid>,
    shared: Vec<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct RoleList {
    items: Vec<RoleView>,
}

/// Which models do which job.
#[utoipa::path(get, path = "/v1/model-roles", tag = "models", responses(
    (status = 200, body = RoleList), (status = 401, body = ErrorBody)))]
async fn list_model_roles(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<RoleList>, ApiError> {
    let models = state.engine.models();
    let mut items = Vec::new();
    for role in Role::ALL {
        items.push(RoleView {
            role: role.as_str(),
            own: models.role(&user.actor, role, false).await?,
            shared: models.role(&user.actor, role, true).await?,
        });
    }
    Ok(Json(RoleList { items }))
}

#[derive(Deserialize, ToSchema)]
pub struct RoleModelsBody {
    /// Best first. The next one is tried if a model fails before it has said
    /// anything. Empty clears the assignment.
    models: Vec<Uuid>,
    /// Set the assignment for everyone. Needs `system.configure`.
    #[serde(default)]
    shared: bool,
}

/// Assign models to a job.
#[utoipa::path(put, path = "/v1/model-roles/{role}", tag = "models", params(("role" = String, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn set_model_role(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(role): Path<String>,
    Json(body): Json<RoleModelsBody>,
) -> Result<StatusCode, ApiError> {
    let role = Role::parse(&role).ok_or_else(|| {
        let message = format!("there is no role named {role}");
        ApiError::new(StatusCode::NOT_FOUND, "not_found", message)
    })?;
    let models = state.engine.models();
    models
        .set_role(&user.actor, role, &body.models, body.shared)
        .await?;
    // It may be the model that memory is indexed with.
    state.engine.memory_changed();
    Ok(StatusCode::NO_CONTENT)
}
