//! The registration page, the page that sign-ins elsewhere return to, and the file
//! that lets Apple apps use this server's passkeys.

use axum::extract::State;
use axum::http::{HeaderName, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use secret_settings::keys;
use serde_json::json;

use crate::AppState;
use crate::error::ApiError;

pub fn routes() -> Router<AppState> {
    let file = |kind: &'static str, body: &'static str| {
        get(async move || ([(header::CONTENT_TYPE, kind)], body))
    };
    Router::new()
        .route(
            "/register",
            get(async || page(include_str!("pages/register.html"))),
        )
        .route(
            secret_core::RETURN_PATH,
            get(async || page(include_str!("pages/callback.html"))),
        )
        .route(
            "/register.js",
            file(
                "text/javascript; charset=utf-8",
                include_str!("pages/register.js"),
            ),
        )
        .route(
            "/register.css",
            file(
                "text/css; charset=utf-8",
                include_str!("pages/register.css"),
            ),
        )
        .route(
            "/.well-known/apple-app-site-association",
            get(apple_app_site_association),
        )
}

fn page(body: &'static str) -> impl IntoResponse {
    // Only this page's own files run, and no other site can frame it.
    const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
        connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
    let headers: [(HeaderName, &str); 3] = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::REFERRER_POLICY, "no-referrer"),
    ];
    (headers, body)
}

/// Apple devices fetch this to check that an app may use the domain's passkeys.
async fn apple_app_site_association(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ApiError> {
    let apps = state.settings.system(keys::APPLE_APP_IDS).await?;
    if apps.as_array().is_none_or(Vec::is_empty) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "No Apple apps are linked to this server.",
        ));
    }
    Ok(Json(json!({ "webcredentials": { "apps": apps } })))
}
