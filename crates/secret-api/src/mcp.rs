//! MCP servers: tools, resources, and prompts from elsewhere.

use std::collections::BTreeMap;

use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use secret_db::mcp::McpServer;
use secret_mcp::Part;
use secret_tools::NewMcpServer;
use secret_tools::mcp::known_tools;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;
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
        .routes(routes!(list_mcp_servers))
        .routes(routes!(get_mcp_server, save_mcp_server, delete_mcp_server))
        .routes(routes!(check_mcp_server))
        .routes(routes!(begin_mcp_sign_in, mcp_sign_out))
        .routes(routes!(finish_mcp_sign_in))
        .routes(routes!(list_mcp_resources))
        .routes(routes!(read_mcp_resource))
        .routes(routes!(list_mcp_prompts, get_mcp_prompt))
}

#[derive(Serialize, ToSchema)]
pub struct McpToolView {
    /// What it is called in chats, and in `/v1/tool-policies`, where single
    /// tools can be allowed or blocked.
    name: String,
    /// What the server calls it.
    tool: String,
    description: String,
}

#[derive(Serialize, ToSchema)]
pub struct McpServerView {
    name: String,
    enabled: bool,
    /// Started on the host for administrators, and in the sandbox for others.
    command: Option<String>,
    url: Option<String>,
    /// Names of its environment variables or headers. Values are never shown.
    secret_names: Vec<String>,
    /// Its tools may be used without asking.
    allow: bool,
    /// Offered only in this profile, or everywhere if null.
    profile_id: Option<Uuid>,
    signed_in: bool,
    /// What it had when last connected.
    tools: Vec<McpToolView>,
    /// Why it could not be connected the last time.
    error: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    checked_at: Option<OffsetDateTime>,
}

fn view(state: &AppState, server: McpServer) -> McpServerView {
    let tools = known_tools(&server).into_iter().map(|t| McpToolView {
        name: t.spec.name,
        tool: t.tool,
        description: t.spec.description,
    });
    McpServerView {
        tools: tools.collect(),
        secret_names: state.engine.tools().mcp().secret_names(&server),
        name: server.name,
        enabled: server.enabled,
        command: server.command,
        url: server.url,
        allow: server.policy == "allow",
        profile_id: server.profile_id,
        signed_in: server.sign_in.is_some(),
        error: server.error,
        checked_at: server.checked_at,
    }
}

#[derive(Serialize, ToSchema)]
pub struct McpServerList {
    items: Vec<McpServerView>,
}

/// Your MCP servers.
#[utoipa::path(get, path = "/v1/mcp-servers", tag = "mcp", responses(
    (status = 200, body = McpServerList), (status = 401, body = ErrorBody)))]
async fn list_mcp_servers(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<McpServerList>, ApiError> {
    let all = state.engine.mcp_servers(&user.actor).await?;
    let items = all.into_iter().map(|s| view(&state, s)).collect();
    Ok(Json(McpServerList { items }))
}

/// One MCP server.
#[utoipa::path(get, path = "/v1/mcp-servers/{name}", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 200, body = McpServerView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_mcp_server(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<Json<McpServerView>, ApiError> {
    let server = state.engine.mcp_server(&user.actor, &name).await?;
    Ok(Json(view(&state, server)))
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct McpServerBody {
    /// Starts a local server that speaks over its input and output. Give this
    /// or `url`.
    command: Option<String>,
    /// The address of a remote server with streamable HTTP.
    url: Option<String>,
    /// Environment variables for a command, or headers for an address, such
    /// as API keys. Kept encrypted. Leave out to keep those there are.
    secrets: Option<BTreeMap<String, String>>,
    #[serde(default = "yes")]
    enabled: bool,
    /// Use its tools without asking. A tool's own policy goes first.
    #[serde(default)]
    allow: bool,
    /// Offer it only in this profile.
    profile_id: Option<Uuid>,
}

/// Add or replace an MCP server. The name has up to 24 lowercase letters,
/// digits, and hyphens. Check it afterwards to learn what tools it has.
#[utoipa::path(put, path = "/v1/mcp-servers/{name}", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 200, body = McpServerView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn save_mcp_server(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
    Json(body): Json<McpServerBody>,
) -> Result<Json<McpServerView>, ApiError> {
    let new = NewMcpServer {
        name,
        command: body.command,
        url: body.url,
        secrets: body.secrets,
        enabled: body.enabled,
        profile_id: body.profile_id,
        allow: body.allow,
    };
    let saved = state.engine.save_mcp_server(&user.actor, new).await?;
    Ok(Json(view(&state, saved)))
}

/// Remove an MCP server.
#[utoipa::path(delete, path = "/v1/mcp-servers/{name}", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_mcp_server(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_mcp_server(&user.actor, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Connect to a server now, and read its tools again. If that fails, `error`
/// says why.
#[utoipa::path(post, path = "/v1/mcp-servers/{name}/check", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 200, body = McpServerView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn check_mcp_server(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<Json<McpServerView>, ApiError> {
    let server = state.engine.check_mcp_server(&user.actor, &name).await?;
    Ok(Json(view(&state, server)))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SignInBody {
    /// Only for servers where apps have to be registered by hand.
    client_id: Option<String>,
    client_secret: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct SignInPage {
    /// Open this in a browser. It ends at `/oauth/callback` on this server.
    url: String,
}

/// Start signing in to a server with OAuth. It must be finished within 10
/// minutes.
#[utoipa::path(post, path = "/v1/mcp-servers/{name}/sign-in", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 200, body = SignInPage), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn begin_mcp_sign_in(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
    Json(body): Json<SignInBody>,
) -> Result<Json<SignInPage>, ApiError> {
    let client = body.client_id.map(|id| (id, body.client_secret));
    let begun = state.engine.begin_mcp_sign_in(&user.actor, &name, client);
    Ok(Json(SignInPage { url: begun.await? }))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FinishSignInBody {
    /// The whole address that the browser was sent to.
    callback_url: String,
}

/// Finish signing in to a server.
#[utoipa::path(post, path = "/v1/mcp-servers/{name}/sign-in/finish", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 200, body = McpServerView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn finish_mcp_sign_in(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
    Json(body): Json<FinishSignInBody>,
) -> Result<Json<McpServerView>, ApiError> {
    let finish = state
        .engine
        .finish_mcp_sign_in(&user.actor, &name, &body.callback_url);
    Ok(Json(view(&state, finish.await?)))
}

/// Forget the sign-in to a server.
#[utoipa::path(delete, path = "/v1/mcp-servers/{name}/sign-in", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn mcp_sign_out(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.engine.mcp_sign_out(&user.actor, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct McpResourceView {
    uri: String,
    name: String,
    description: Option<String>,
    media_type: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct McpResourceList {
    items: Vec<McpResourceView>,
}

/// What a server has to read.
#[utoipa::path(get, path = "/v1/mcp-servers/{name}/resources", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 200, body = McpResourceList), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn list_mcp_resources(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<Json<McpResourceList>, ApiError> {
    let all = state.engine.mcp_resources(&user.actor, &name).await?;
    let items = all.into_iter().map(|r| McpResourceView {
        uri: r.uri,
        name: r.name,
        description: r.description,
        media_type: r.media_type,
    });
    Ok(Json(McpResourceList {
        items: items.collect(),
    }))
}

/// Text, or a file in base64.
#[derive(Serialize, ToSchema)]
pub struct McpPartView {
    text: Option<String>,
    data: Option<String>,
    media_type: Option<String>,
}

impl From<Part> for McpPartView {
    fn from(part: Part) -> Self {
        match part {
            Part::Text(text) => McpPartView {
                text: Some(text),
                data: None,
                media_type: None,
            },
            Part::File { data, media_type } => McpPartView {
                text: None,
                data: Some(BASE64_STANDARD.encode(data)),
                media_type: Some(media_type),
            },
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct McpContents {
    parts: Vec<McpPartView>,
}

#[derive(Deserialize, IntoParams)]
pub struct ResourceQuery {
    uri: String,
}

/// Read a resource.
#[utoipa::path(get, path = "/v1/mcp-servers/{name}/resource", tag = "mcp", params(("name" = String, Path), ResourceQuery), responses(
    (status = 200, body = McpContents), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn read_mcp_resource(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
    Query(query): Query<ResourceQuery>,
) -> Result<Json<McpContents>, ApiError> {
    let read = state
        .engine
        .read_mcp_resource(&user.actor, &name, &query.uri);
    let parts = read.await?.into_iter().map(Into::into).collect();
    Ok(Json(McpContents { parts }))
}

#[derive(Serialize, ToSchema)]
pub struct McpPromptArgumentView {
    name: String,
    description: Option<String>,
    required: bool,
}

#[derive(Serialize, ToSchema)]
pub struct McpPromptView {
    name: String,
    description: Option<String>,
    arguments: Vec<McpPromptArgumentView>,
}

#[derive(Serialize, ToSchema)]
pub struct McpPromptList {
    items: Vec<McpPromptView>,
}

/// The prompts a server offers.
#[utoipa::path(get, path = "/v1/mcp-servers/{name}/prompts", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 200, body = McpPromptList), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn list_mcp_prompts(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<Json<McpPromptList>, ApiError> {
    let all = state.engine.mcp_prompts(&user.actor, &name).await?;
    let items = all.into_iter().map(|p| {
        let arguments = p.arguments.into_iter().map(|a| McpPromptArgumentView {
            name: a.name,
            description: a.description,
            required: a.required,
        });
        McpPromptView {
            name: p.name,
            description: p.description,
            arguments: arguments.collect(),
        }
    });
    Ok(Json(McpPromptList {
        items: items.collect(),
    }))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct McpPromptBody {
    name: String,
    #[serde(default)]
    #[schema(value_type = Object)]
    arguments: Map<String, Value>,
}

#[derive(Serialize, ToSchema)]
pub struct McpMessageView {
    role: String,
    content: McpPartView,
}

#[derive(Serialize, ToSchema)]
pub struct McpMessages {
    messages: Vec<McpMessageView>,
}

/// Fill in a prompt, to send it as a message.
#[utoipa::path(post, path = "/v1/mcp-servers/{name}/prompts", tag = "mcp", params(("name" = String, Path)), responses(
    (status = 200, body = McpMessages), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn get_mcp_prompt(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
    Json(body): Json<McpPromptBody>,
) -> Result<Json<McpMessages>, ApiError> {
    let filled = state
        .engine
        .mcp_prompt(&user.actor, &name, &body.name, body.arguments);
    let messages = filled
        .await?
        .into_iter()
        .map(|(role, part)| McpMessageView {
            role,
            content: part.into(),
        });
    Ok(Json(McpMessages {
        messages: messages.collect(),
    }))
}
