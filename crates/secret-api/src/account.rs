//! Signing up, signing in, and managing your own account.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use secret_auth::{Credential, PublicKeyCredential, RegisterPublicKeyCredential, SignIn};
use secret_types::{Permission, PermissionSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::{CurrentUser, SignedIn};
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path};
use crate::users::UserView;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(info))
        .routes(routes!(start_sign_up))
        .routes(routes!(finish_sign_up))
        .routes(routes!(start_sign_in))
        .routes(routes!(finish_sign_in))
        .routes(routes!(start_recovery))
        .routes(routes!(finish_recovery))
        .routes(routes!(sign_out))
        .routes(routes!(me))
        .routes(routes!(list_passkeys))
        .routes(routes!(start_add_passkey))
        .routes(routes!(finish_add_passkey))
        .routes(routes!(rename_passkey, delete_passkey))
        .routes(routes!(list_sessions))
        .routes(routes!(end_session))
        .routes(routes!(replace_recovery_codes))
        .routes(routes!(list_api_tokens, create_api_token))
        .routes(routes!(delete_api_token))
}

fn client(headers: &HeaderMap) -> &str {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

fn to_json(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("WebAuthn options are serialisable")
}

#[derive(Serialize, ToSchema)]
pub struct AuthInfo {
    /// Nobody has signed up yet, so the first account needs the setup code.
    setup_needed: bool,
    sign_ups_open: bool,
}

/// What a sign-in screen needs to know before anyone signs in.
#[utoipa::path(get, path = "/v1/auth/info", operation_id = "get_auth_info", tag = "sign-in",
    security(()), responses((status = 200, body = AuthInfo)))]
async fn info(State(state): State<AppState>) -> Result<Json<AuthInfo>, ApiError> {
    Ok(Json(AuthInfo {
        setup_needed: state.auth.needs_setup().await?,
        sign_ups_open: state.auth.sign_ups_open().await?,
    }))
}

/// The first half of using a passkey. Give `options` to the platform's passkey
/// API, then send its answer with `ceremony_id` to the matching `finish`
/// endpoint within 5 minutes.
#[derive(Serialize, ToSchema)]
pub struct Challenge {
    ceremony_id: Uuid,
    /// Standard WebAuthn options, under a `publicKey` field.
    #[schema(value_type = Object)]
    options: Value,
}

#[derive(Deserialize, ToSchema)]
pub struct RegistrationAnswer {
    ceremony_id: Uuid,
    /// A WebAuthn registration response in its standard JSON form.
    #[schema(value_type = Object)]
    credential: RegisterPublicKeyCredential,
}

#[derive(Deserialize, ToSchema)]
pub struct SignInAnswer {
    ceremony_id: Uuid,
    /// A WebAuthn authentication response in its standard JSON form.
    #[schema(value_type = Object)]
    credential: PublicKeyCredential,
}

#[derive(Deserialize, ToSchema)]
pub struct SignUpRequest {
    /// 1 to 32 letters, digits, dots, dashes, or underscores. Case is ignored.
    handle: String,
    /// Defaults to the handle.
    display_name: Option<String>,
    /// Required for the first account.
    setup_code: Option<String>,
}

/// Start creating an account.
#[utoipa::path(post, path = "/v1/auth/sign-up/start", tag = "sign-in", security(()), responses(
    (status = 200, body = Challenge), (status = 403, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn start_sign_up(
    State(state): State<AppState>,
    Json(body): Json<SignUpRequest>,
) -> Result<Json<Challenge>, ApiError> {
    let (ceremony_id, options) = state
        .auth
        .start_sign_up(
            &body.handle,
            body.display_name.as_deref(),
            body.setup_code.as_deref(),
        )
        .await?;
    let options = to_json(options);
    Ok(Json(Challenge {
        ceremony_id,
        options,
    }))
}

#[derive(Serialize, ToSchema)]
pub struct SignUpResult {
    user: UserView,
    /// Null if an admin must approve the account first.
    session_token: Option<String>,
    /// Each lets you in once if you lose your passkeys. Shown only now.
    recovery_codes: Vec<String>,
}

/// Finish creating an account.
#[utoipa::path(post, path = "/v1/auth/sign-up/finish", tag = "sign-in", security(()), responses(
    (status = 201, body = SignUpResult), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 410, body = ErrorBody)))]
async fn finish_sign_up(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RegistrationAnswer>,
) -> Result<(StatusCode, Json<SignUpResult>), ApiError> {
    let result = state
        .auth
        .finish_sign_up(body.ceremony_id, &body.credential, client(&headers))
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(SignUpResult {
            user: result.user.into(),
            session_token: result.token,
            recovery_codes: result.recovery_codes,
        }),
    ))
}

#[derive(Serialize, ToSchema)]
pub struct SignInResult {
    user: UserView,
    session_token: String,
}

impl From<SignIn> for SignInResult {
    fn from(result: SignIn) -> Self {
        SignInResult {
            user: result.user.into(),
            session_token: result.token,
        }
    }
}

/// Start signing in. The device offers the passkeys it has.
#[utoipa::path(post, path = "/v1/auth/sign-in/start", tag = "sign-in", security(()),
    responses((status = 200, body = Challenge)))]
async fn start_sign_in(State(state): State<AppState>) -> Result<Json<Challenge>, ApiError> {
    let (ceremony_id, options) = state.auth.start_sign_in().await?;
    let options = to_json(options);
    Ok(Json(Challenge {
        ceremony_id,
        options,
    }))
}

/// Finish signing in.
#[utoipa::path(post, path = "/v1/auth/sign-in/finish", tag = "sign-in", security(()), responses(
    (status = 200, body = SignInResult), (status = 401, body = ErrorBody),
    (status = 403, body = ErrorBody), (status = 410, body = ErrorBody)))]
async fn finish_sign_in(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SignInAnswer>,
) -> Result<Json<SignInResult>, ApiError> {
    let result = state
        .auth
        .finish_sign_in(body.ceremony_id, &body.credential, client(&headers))
        .await?;
    Ok(Json(result.into()))
}

#[derive(Deserialize, ToSchema)]
pub struct RecoveryRequest {
    handle: String,
    recovery_code: String,
}

/// Start getting back in with a recovery code, by adding a new passkey.
#[utoipa::path(post, path = "/v1/auth/recovery/start", tag = "sign-in", security(()), responses(
    (status = 200, body = Challenge), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn start_recovery(
    State(state): State<AppState>,
    Json(body): Json<RecoveryRequest>,
) -> Result<Json<Challenge>, ApiError> {
    let (ceremony_id, options) = state
        .auth
        .start_recovery(&body.handle, &body.recovery_code)
        .await?;
    let options = to_json(options);
    Ok(Json(Challenge {
        ceremony_id,
        options,
    }))
}

/// Finish recovery. Uses up the code and ends all your other sessions.
#[utoipa::path(post, path = "/v1/auth/recovery/finish", tag = "sign-in", security(()), responses(
    (status = 200, body = SignInResult), (status = 401, body = ErrorBody), (status = 410, body = ErrorBody)))]
async fn finish_recovery(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RegistrationAnswer>,
) -> Result<Json<SignInResult>, ApiError> {
    let result = state
        .auth
        .finish_recovery(body.ceremony_id, &body.credential, client(&headers))
        .await?;
    Ok(Json(result.into()))
}

/// End the current session.
#[utoipa::path(post, path = "/v1/auth/sign-out", tag = "sign-in", responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn sign_out(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<StatusCode, ApiError> {
    if let Credential::Session(id) = user.identity.credential {
        state.auth.end_session(&user.identity.user, id).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct Me {
    user: UserView,
    /// How this request was authenticated: `session`, `api_token`, or `development`.
    credential: &'static str,
    /// What this credential allows. For an API token, this can be less than
    /// `user.permissions`.
    permissions: Vec<&'static str>,
}

/// Who you are and what you may do.
#[utoipa::path(get, path = "/v1/me", operation_id = "get_me", tag = "account", responses(
    (status = 200, body = Me), (status = 401, body = ErrorBody)))]
async fn me(user: CurrentUser) -> Json<Me> {
    Json(Me {
        permissions: user
            .actor
            .permissions
            .iter()
            .map(Permission::as_str)
            .collect(),
        credential: match user.identity.credential {
            Credential::Session(_) => "session",
            Credential::ApiToken(_) => "api_token",
            Credential::Development => "development",
        },
        user: user.identity.user.into(),
    })
}

#[derive(Serialize, ToSchema)]
pub struct PasskeyView {
    id: Uuid,
    name: String,
    /// The passkey only works while this is the server's passkey domain.
    domain: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    last_used_at: Option<OffsetDateTime>,
}

#[derive(Serialize, ToSchema)]
pub struct PasskeyList {
    items: Vec<PasskeyView>,
    recovery_codes_left: i64,
}

/// Your passkeys.
#[utoipa::path(get, path = "/v1/passkeys", tag = "account", responses(
    (status = 200, body = PasskeyList), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn list_passkeys(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<Json<PasskeyList>, ApiError> {
    let user = &user.identity.user;
    let items = state.auth.passkeys(user).await?;
    Ok(Json(PasskeyList {
        items: items
            .into_iter()
            .map(|p| PasskeyView {
                id: p.id,
                name: p.name,
                domain: p.domain,
                created_at: p.created_at,
                last_used_at: p.last_used_at,
            })
            .collect(),
        recovery_codes_left: state.auth.recovery_codes_left(user).await?,
    }))
}

/// Start adding another passkey.
#[utoipa::path(post, path = "/v1/passkeys/start", tag = "account", responses(
    (status = 200, body = Challenge), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn start_add_passkey(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<Json<Challenge>, ApiError> {
    let (ceremony_id, options) = state.auth.start_add_passkey(&user.identity.user).await?;
    let options = to_json(options);
    Ok(Json(Challenge {
        ceremony_id,
        options,
    }))
}

#[derive(Serialize, ToSchema)]
pub struct Created {
    id: Uuid,
}

/// Finish adding another passkey.
#[utoipa::path(post, path = "/v1/passkeys/finish", tag = "account", responses(
    (status = 201, body = Created), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 410, body = ErrorBody)))]
async fn finish_add_passkey(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    headers: HeaderMap,
    Json(body): Json<RegistrationAnswer>,
) -> Result<(StatusCode, Json<Created>), ApiError> {
    let user = &user.identity.user;
    let id = state
        .auth
        .finish_add_passkey(user, body.ceremony_id, &body.credential, client(&headers))
        .await?;
    Ok((StatusCode::CREATED, Json(Created { id })))
}

#[derive(Deserialize, ToSchema)]
pub struct NameBody {
    name: String,
}

/// Rename a passkey.
#[utoipa::path(put, path = "/v1/passkeys/{id}", tag = "account", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn rename_passkey(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<Uuid>,
    Json(body): Json<NameBody>,
) -> Result<StatusCode, ApiError> {
    let user = &user.identity.user;
    state.auth.rename_passkey(user, id, &body.name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove a passkey. Your last working one cannot be removed.
#[utoipa::path(delete, path = "/v1/passkeys/{id}", tag = "account", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 409, body = ErrorBody)))]
async fn delete_passkey(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.auth.delete_passkey(&user.identity.user, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct SessionView {
    id: Uuid,
    /// The app or browser that signed in.
    client: String,
    /// This is the session making the request.
    current: bool,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    last_used_at: OffsetDateTime,
}

#[derive(Serialize, ToSchema)]
pub struct SessionList {
    items: Vec<SessionView>,
}

/// Where you are signed in.
#[utoipa::path(get, path = "/v1/sessions", tag = "account", responses(
    (status = 200, body = SessionList), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn list_sessions(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<Json<SessionList>, ApiError> {
    let sessions = state.auth.sessions(&user.identity.user).await?;
    let items = sessions
        .into_iter()
        .map(|s| SessionView {
            current: user.identity.credential == Credential::Session(s.id),
            id: s.id,
            client: s.client,
            created_at: s.created_at,
            last_used_at: s.last_used_at,
        })
        .collect();
    Ok(Json(SessionList { items }))
}

/// Sign out somewhere else.
#[utoipa::path(delete, path = "/v1/sessions/{id}", tag = "account", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn end_session(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.auth.end_session(&user.identity.user, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct RecoveryCodes {
    /// Shown only now.
    recovery_codes: Vec<String>,
}

/// Replace your recovery codes. The old ones stop working.
#[utoipa::path(post, path = "/v1/recovery-codes", tag = "account", responses(
    (status = 200, body = RecoveryCodes), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn replace_recovery_codes(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<Json<RecoveryCodes>, ApiError> {
    Ok(Json(RecoveryCodes {
        recovery_codes: state.auth.new_recovery_codes(&user.identity.user).await?,
    }))
}

#[derive(Serialize, ToSchema)]
pub struct ApiTokenView {
    id: Uuid,
    name: String,
    scopes: Vec<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    last_used_at: Option<OffsetDateTime>,
}

#[derive(Serialize, ToSchema)]
pub struct ApiTokenList {
    items: Vec<ApiTokenView>,
}

/// Your API tokens, without the tokens themselves.
#[utoipa::path(get, path = "/v1/api-tokens", tag = "account", responses(
    (status = 200, body = ApiTokenList), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn list_api_tokens(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<Json<ApiTokenList>, ApiError> {
    let items = state.auth.api_tokens(&user.identity.user).await?;
    Ok(Json(ApiTokenList {
        items: items
            .into_iter()
            .map(|t| ApiTokenView {
                id: t.id,
                name: t.name,
                scopes: t.scopes,
                expires_at: t.expires_at,
                created_at: t.created_at,
                last_used_at: t.last_used_at,
            })
            .collect(),
    }))
}

#[derive(Deserialize, ToSchema)]
pub struct ApiTokenRequest {
    name: String,
    /// Permissions the token gets. It never has more than you do.
    scopes: Vec<String>,
    /// Null means it works until you delete it.
    #[serde(default, with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
}

#[derive(Serialize, ToSchema)]
pub struct ApiTokenCreated {
    id: Uuid,
    /// Shown only now.
    token: String,
}

/// Create a token for a script.
#[utoipa::path(post, path = "/v1/api-tokens", tag = "account", responses(
    (status = 201, body = ApiTokenCreated), (status = 401, body = ErrorBody),
    (status = 403, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn create_api_token(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Json(body): Json<ApiTokenRequest>,
) -> Result<(StatusCode, Json<ApiTokenCreated>), ApiError> {
    let scopes = body
        .scopes
        .iter()
        .map(|s| {
            Permission::parse(s)
                .ok_or_else(|| ApiError::invalid(format!("there is no permission named {s}")))
        })
        .collect::<Result<PermissionSet, _>>()?;
    let created = state
        .auth
        .create_api_token(&user.identity.user, &body.name, scopes, body.expires_at)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiTokenCreated {
            id: created.id,
            token: created.token,
        }),
    ))
}

/// Delete an API token. It stops working at once.
#[utoipa::path(delete, path = "/v1/api-tokens/{id}", tag = "account", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_api_token(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.auth.delete_api_token(&user.identity.user, id).await?;
    Ok(StatusCode::NO_CONTENT)
}
