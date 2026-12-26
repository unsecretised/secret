//! Accounts elsewhere, and programs of others on this machine.

use axum::extract::State;
use axum::http::StatusCode;
use secret_core::Integration;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::AppState;
use crate::auth::{CurrentUser, SignedIn};
use crate::error::{ApiError, ErrorBody};
use crate::extract::Json;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_integrations))
        .routes(routes!(connect_github, disconnect_github))
        .routes(routes!(begin_tangled_sign_in))
        .routes(routes!(finish_tangled_sign_in))
        .routes(routes!(disconnect_tangled))
}

#[derive(Serialize, ToSchema)]
pub struct IntegrationView {
    /// `github`, `tangled`, `claude_code`, `calendar`, `reminders`,
    /// `cloudflare_tunnel`, or `push`.
    name: String,
    /// It is set up on Secret's machine, and you may use it.
    available: bool,
    /// Whether you have connected an account. `null` if there is none to
    /// connect.
    connected: Option<bool>,
    /// What is missing, or how it is used.
    detail: String,
}

#[derive(Serialize, ToSchema)]
pub struct IntegrationList {
    items: Vec<IntegrationView>,
}

/// What Secret can work with. Checks each program again.
#[utoipa::path(get, path = "/v1/integrations", tag = "integrations", responses(
    (status = 200, body = IntegrationList), (status = 401, body = ErrorBody)))]
async fn list_integrations(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<IntegrationList>, ApiError> {
    let view = |i: Integration| IntegrationView {
        name: i.name.into(),
        available: i.available,
        connected: i.connected,
        detail: i.detail,
    };
    let all = state.engine.integrations(&user.actor).await?;
    let items = all.into_iter().map(view).collect();
    Ok(Json(IntegrationList { items }))
}

#[derive(Deserialize, ToSchema)]
pub struct GithubBody {
    /// A personal access token. Stored encrypted and never shown again. What
    /// it may do is what the assistant can do.
    token: String,
}

#[derive(Serialize, ToSchema)]
pub struct GithubView {
    /// Why it does not work, if it does not.
    error: Option<String>,
    /// How many tools the assistant got.
    tools: usize,
}

/// Connect GitHub, or replace the token. Makes an MCP server named `github`,
/// whose tools ask before they are used. Change that under `/v1/mcp/servers`.
#[utoipa::path(put, path = "/v1/integrations/github", tag = "integrations", responses(
    (status = 200, body = GithubView), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn connect_github(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Json(body): Json<GithubBody>,
) -> Result<Json<GithubView>, ApiError> {
    let server = state
        .engine
        .connect_github(&user.actor, &body.token)
        .await?;
    Ok(Json(GithubView {
        tools: server.tools.as_array().map_or(0, Vec::len),
        error: server.error,
    }))
}

/// Forget the token. To end it everywhere, delete it at GitHub too.
#[utoipa::path(delete, path = "/v1/integrations/github", tag = "integrations", responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn disconnect_github(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<StatusCode, ApiError> {
    state.engine.disconnect_github(&user.actor).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct TangledBody {
    /// Such as `alice.tngl.sh`.
    handle: String,
}

#[derive(Serialize, ToSchema)]
pub struct TangledSignIn {
    /// Open this in a browser. It ends at an address on `127.0.0.1` that does
    /// not load. Send that to `/v1/integrations/tangled/sign-in/finish` within
    /// ten minutes.
    url: String,
}

/// Begin to connect a Tangled account.
#[utoipa::path(post, path = "/v1/integrations/tangled/sign-in", tag = "integrations", responses(
    (status = 200, body = TangledSignIn), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn begin_tangled_sign_in(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Json(body): Json<TangledBody>,
) -> Result<Json<TangledSignIn>, ApiError> {
    let begun = state
        .engine
        .begin_tangled_sign_in(&user.actor, &body.handle);
    Ok(Json(TangledSignIn { url: begun.await? }))
}

#[derive(Deserialize, ToSchema)]
pub struct TangledReturn {
    /// Where the browser ended, like `http://127.0.0.1:12345/?code=…`.
    address: String,
}

/// Connect the account, in place of any other.
#[utoipa::path(post, path = "/v1/integrations/tangled/sign-in/finish", tag = "integrations", responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn finish_tangled_sign_in(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Json(body): Json<TangledReturn>,
) -> Result<StatusCode, ApiError> {
    let done = state
        .engine
        .finish_tangled_sign_in(&user.actor, &body.address);
    done.await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sign out of Tangled.
#[utoipa::path(delete, path = "/v1/integrations/tangled", tag = "integrations", responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn disconnect_tangled(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<StatusCode, ApiError> {
    state.engine.disconnect_tangled(&user.actor).await?;
    Ok(StatusCode::NO_CONTENT)
}
