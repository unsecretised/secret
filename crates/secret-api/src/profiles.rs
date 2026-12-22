//! Profiles: the assistant set up for one job.

use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use secret_db::profiles::Profile;
use secret_memory::{Imported, NewProfile, ProfileChanges};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};
use crate::memory::MAX_UPLOAD;
use crate::models::nullable;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_profiles, add_profile))
        .routes(routes!(get_profile, change_profile, delete_profile))
        .routes(routes!(duplicate_profile))
        .routes(routes!(export_profile))
        .routes(routes!(import_profile))
        .routes(routes!(list_tools))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
}

#[derive(Serialize, ToSchema)]
pub struct ProfileView {
    id: Uuid,
    name: String,
    /// Told to the assistant.
    description: String,
    /// Null uses the model assigned to the chat role.
    model_id: Option<Uuid>,
    /// Its chats also see memory that belongs to no profile.
    uses_global_memory: bool,
    /// The only tools it may use. Null allows all.
    tools: Option<Vec<String>>,
    /// The only skills it may use, by name. Null allows all.
    skills: Option<Vec<String>>,
    /// The only MCP servers it may use, by name. Null allows all, or if it has
    /// a list of tools, only those added for this profile.
    mcp_servers: Option<Vec<String>>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<Profile> for ProfileView {
    fn from(p: Profile) -> Self {
        ProfileView {
            id: p.id,
            name: p.name,
            description: p.description,
            model_id: p.model_id,
            uses_global_memory: p.uses_global_memory,
            tools: p.tools,
            skills: p.skills,
            mcp_servers: p.mcp_servers,
            created_at: p.created_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ProfileList {
    items: Vec<ProfileView>,
}

/// Your profiles. Their settings are under `/v1/settings`, with
/// `scope=profile`, and their personality and rules under `/v1/core-memory`.
#[utoipa::path(get, path = "/v1/profiles", tag = "profiles", responses(
    (status = 200, body = ProfileList), (status = 401, body = ErrorBody)))]
async fn list_profiles(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<ProfileList>, ApiError> {
    let all = state.engine.memory().profiles(&user.actor).await?;
    let items = all.into_iter().map(Into::into).collect();
    Ok(Json(ProfileList { items }))
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewProfileBody {
    name: String,
    /// What it is for. Told to the assistant.
    #[serde(default)]
    description: String,
    model_id: Option<Uuid>,
    /// Defaults to true.
    #[serde(default = "yes")]
    uses_global_memory: bool,
    /// The only tools it may use. Leave out to allow all.
    tools: Option<Vec<String>>,
    /// The only skills it may use, by name. Leave out to allow all.
    skills: Option<Vec<String>>,
    /// The only MCP servers it may use, by name. Leave out to allow all.
    mcp_servers: Option<Vec<String>>,
}

/// Create a profile.
#[utoipa::path(post, path = "/v1/profiles", tag = "profiles", responses(
    (status = 201, body = ProfileView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn add_profile(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<NewProfileBody>,
) -> Result<(StatusCode, Json<ProfileView>), ApiError> {
    let new = NewProfile {
        name: body.name,
        description: body.description,
        model_id: body.model_id,
        uses_global_memory: body.uses_global_memory,
        tools: body.tools,
        skills: body.skills,
        mcp_servers: body.mcp_servers,
    };
    let added = state.engine.memory().add_profile(&user.actor, new).await?;
    Ok((StatusCode::CREATED, Json(added.into())))
}

/// One profile.
#[utoipa::path(get, path = "/v1/profiles/{id}", tag = "profiles", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ProfileView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_profile(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<ProfileView>, ApiError> {
    let profile = state.engine.memory().profile(&user.actor, id).await?;
    Ok(Json(profile.into()))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProfileChangesBody {
    name: Option<String>,
    description: Option<String>,
    /// Null returns to the model assigned to the chat role.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Uuid>)]
    model_id: Option<Option<Uuid>>,
    uses_global_memory: Option<bool>,
    /// Null allows every tool.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Vec<String>>)]
    tools: Option<Option<Vec<String>>>,
    /// Null allows every skill.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Vec<String>>)]
    skills: Option<Option<Vec<String>>>,
    /// Null allows every MCP server.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<Vec<String>>)]
    mcp_servers: Option<Option<Vec<String>>>,
}

/// Change a profile. Applies from the next message of its chats. Fields left
/// out stay as they are.
#[utoipa::path(patch, path = "/v1/profiles/{id}", tag = "profiles", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ProfileView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn change_profile(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<ProfileChangesBody>,
) -> Result<Json<ProfileView>, ApiError> {
    let changes = ProfileChanges {
        name: body.name,
        description: body.description,
        model_id: body.model_id,
        uses_global_memory: body.uses_global_memory,
        tools: body.tools,
        skills: body.skills,
        mcp_servers: body.mcp_servers,
    };
    let memory = state.engine.memory();
    let changed = memory.change_profile(&user.actor, id, changes).await?;
    Ok(Json(changed.into()))
}

#[derive(Deserialize, IntoParams)]
pub struct DeleteProfileQuery {
    /// Also delete its chats. Required if it has any.
    #[serde(default)]
    delete_chats: bool,
}

/// Delete a profile for good, with its memory, documents, and settings.
#[utoipa::path(delete, path = "/v1/profiles/{id}", tag = "profiles",
    params(("id" = Uuid, Path), DeleteProfileQuery), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody, description = "It has chats")))]
async fn delete_profile(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<DeleteProfileQuery>,
) -> Result<StatusCode, ApiError> {
    let engine = &state.engine;
    engine
        .delete_profile(&user.actor, id, query.delete_chats)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct ImportedView {
    profile: ProfileView,
    /// What could not be carried over.
    warnings: Vec<String>,
}

fn imported(state: &AppState, new: Imported) -> (StatusCode, Json<ImportedView>) {
    state.engine.memory_changed();
    let view = ImportedView {
        profile: new.profile.into(),
        warnings: new.warnings,
    };
    (StatusCode::CREATED, Json(view))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DuplicateBody {
    name: String,
    /// Also copy facts and documents. Chats are never copied.
    #[serde(default)]
    include_memories: bool,
}

/// Copy a profile, with its settings, personality, and rules.
#[utoipa::path(post, path = "/v1/profiles/{id}/duplicate", tag = "profiles", params(("id" = Uuid, Path)), responses(
    (status = 201, body = ImportedView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn duplicate_profile(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<DuplicateBody>,
) -> Result<(StatusCode, Json<ImportedView>), ApiError> {
    let memory = state.engine.memory();
    let copy = memory
        .duplicate_profile(&user.actor, id, body.name, body.include_memories)
        .await?;
    Ok(imported(&state, copy))
}

#[derive(Deserialize, IntoParams)]
pub struct ExportProfileQuery {
    /// Also include facts and documents.
    #[serde(default)]
    include_memories: bool,
}

/// A profile as a file that can be imported elsewhere. Never has
/// credentials: its model is only named.
#[utoipa::path(get, path = "/v1/profiles/{id}/export", tag = "profiles",
    params(("id" = Uuid, Path), ExportProfileQuery), responses(
    (status = 200, body = Value), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn export_profile(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<ExportProfileQuery>,
) -> Result<Json<Value>, ApiError> {
    let memory = state.engine.memory();
    let file = memory
        .export_profile(&user.actor, id, query.include_memories)
        .await?;
    Ok(Json(file))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportBody {
    /// What the export endpoint returned.
    profile: Value,
    /// Use this name instead of the one in the file.
    name: Option<String>,
}

/// Create a profile from an exported one. Creates nothing if any part of it
/// is refused.
#[utoipa::path(post, path = "/v1/profiles/import", tag = "profiles", responses(
    (status = 201, body = ImportedView), (status = 401, body = ErrorBody), (status = 409, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn import_profile(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<ImportBody>,
) -> Result<(StatusCode, Json<ImportedView>), ApiError> {
    let memory = state.engine.memory();
    let new = memory
        .import_profile(&user.actor, body.profile, body.name)
        .await?;
    Ok(imported(&state, new))
}

#[derive(Serialize, ToSchema)]
pub struct ToolView {
    name: String,
    description: String,
}

#[derive(Serialize, ToSchema)]
pub struct ToolList {
    items: Vec<ToolView>,
}

/// Everything the assistant can do, for choosing a profile's `tools`.
#[utoipa::path(get, path = "/v1/tools", tag = "profiles", responses(
    (status = 200, body = ToolList), (status = 401, body = ErrorBody)))]
async fn list_tools(
    State(state): State<AppState>,
    _user: CurrentUser,
) -> Result<Json<ToolList>, ApiError> {
    let tools = state.engine.tools().built_in();
    let items = tools
        .map(|t| ToolView {
            name: t.name,
            description: t.description,
        })
        .collect();
    Ok(Json(ToolList { items }))
}
