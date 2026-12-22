//! Who is making a request.

use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::uri::Authority;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use secret_auth::{AuthError, Credential, Identity};
use secret_types::{Actor, Permission};
use uuid::Uuid;

use crate::AppState;
use crate::error::ApiError;

#[derive(Debug, Clone, Copy)]
pub enum AuthMode {
    /// Every private endpoint needs a session or API token.
    Normal,
    /// Requests without a token act as this admin. Only safe on a loopback address.
    Development { user_id: Uuid },
}

/// The signed-in user. Extracting this is what makes a route private.
pub struct CurrentUser {
    pub actor: Actor,
    pub id: Uuid,
    pub identity: Identity,
}

impl CurrentUser {
    pub fn require(&self, permission: Permission) -> Result<(), ApiError> {
        if self.actor.can(permission) {
            Ok(())
        } else {
            Err(AuthError::NotPermitted(permission).into())
        }
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let has_header = parts.headers.contains_key(header::AUTHORIZATION);
        let identity = match (bearer_token(&parts.headers), state.mode) {
            (Some(token), _) => state.auth.authenticate(token).await?,
            (None, AuthMode::Development { user_id }) if !has_header => {
                state.auth.development_identity(user_id).await?
            }
            _ => return Err(AuthError::Unauthenticated.into()),
        };
        Ok(CurrentUser {
            actor: identity.actor,
            id: identity.user.id,
            identity,
        })
    }
}

/// A person who signed in, not a script with an API token. Used where a leaked
/// token must not be able to take over the account.
pub struct SignedIn(pub CurrentUser);

impl FromRequestParts<AppState> for SignedIn {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let user = CurrentUser::from_request_parts(parts, state).await?;
        if matches!(user.identity.credential, Credential::ApiToken(_)) {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "session_required",
                "API tokens cannot do this. Sign in with a passkey.",
            ));
        }
        Ok(SignedIn(user))
    }
}

/// In development mode there is no credential to check, so a web page open in
/// the user's browser could call the API. Reject requests that name another
/// host (DNS rebinding) or come from another site.
pub async fn guard_development_mode(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if matches!(state.mode, AuthMode::Development { .. }) && !is_local(request.headers()) {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            "local_only",
            "Development mode only accepts requests from this machine.",
        )
        .into_response();
    }
    next.run(request).await
}

fn is_local(headers: &HeaderMap) -> bool {
    let loopback = |host: &str| matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    let text = |name| headers.get(name).map(|v| v.to_str().unwrap_or(""));
    let host_ok = text(header::HOST)
        .and_then(|h| h.parse::<Authority>().ok())
        .is_some_and(|a| loopback(a.host()));
    let origin_ok = text(header::ORIGIN).is_none_or(|origin| {
        origin
            .parse::<Uri>()
            .is_ok_and(|uri| uri.host().is_some_and(loopback))
    });
    host_ok && origin_ok
}
