//! Secret's HTTP API.

mod account;
mod artifacts;
mod auth;
mod chats;
mod emails;
mod error;
mod execution;
mod extract;
mod health;
mod integrations;
mod limits;
mod mcp;
mod memory;
mod models;
mod notifications;
mod openapi;
mod pages;
mod profiles;
mod runs;
mod schedules;
mod secrets;
mod server;
mod services;
mod settings;
mod shares;
mod skills;
mod users;
mod voice;
mod webhooks;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::Response;
use axum::routing::get;
use secret_auth::AuthService;
use secret_core::Engine;
use secret_db::PgPool;
use secret_settings::SettingsService;
use tower_http::timeout::RequestBodyTimeoutLayer;
use tower_http::trace::TraceLayer;
use utoipa_axum::router::OpenApiRouter;

pub use auth::AuthMode;
use error::ApiError;
use limits::Limiter;
pub use server::serve;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub settings: SettingsService,
    pub auth: AuthService,
    pub engine: Engine,
    pub mode: AuthMode,
    pub started: Instant,
    limiter: Arc<Limiter>,
}

impl AppState {
    pub fn new(
        db: PgPool,
        settings: SettingsService,
        auth: AuthService,
        engine: Engine,
        mode: AuthMode,
    ) -> Self {
        AppState {
            db,
            settings,
            auth,
            engine,
            mode,
            started: Instant::now(),
            limiter: Arc::default(),
        }
    }
}

/// Give this to [`serve`], or every client shares one rate limit.
pub fn router(state: AppState) -> Router {
    // Routes are registered from their OpenAPI descriptions, so an
    // undocumented route is not possible here.
    let (routes, spec) = OpenApiRouter::with_openapi(openapi::base())
        .merge(health::routes())
        .merge(account::routes())
        .merge(users::routes())
        .merge(settings::routes())
        .merge(secrets::routes())
        .merge(models::routes())
        .merge(chats::routes())
        .merge(runs::routes())
        .merge(voice::routes())
        .merge(profiles::routes())
        .merge(memory::routes())
        .merge(execution::routes())
        .merge(artifacts::routes())
        .merge(skills::routes())
        .merge(mcp::routes())
        .merge(emails::routes())
        .merge(schedules::routes())
        .merge(webhooks::routes())
        .merge(services::routes())
        .merge(notifications::routes())
        .merge(shares::routes())
        .merge(integrations::routes())
        .split_for_parts();
    let spec = openapi::with_settings(spec, state.settings.registry());

    Router::new()
        .merge(routes)
        .merge(settings::setting_routes(state.settings.registry()))
        .merge(pages::routes())
        .merge(shares::pages())
        .route("/v1/openapi.json", get(async move || axum::Json(spec)))
        .fallback(async || ApiError::new(StatusCode::NOT_FOUND, "not_found", "No such endpoint."))
        .method_not_allowed_fallback(async || {
            ApiError::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "This endpoint does not support that method.",
            )
        })
        .layer(from_fn_with_state(state.clone(), limits::enforce))
        .layer(from_fn_with_state(
            state.clone(),
            auth::guard_development_mode,
        ))
        // Without a word from the client, not in all.
        .layer(RequestBodyTimeoutLayer::new(Duration::from_secs(60)))
        .layer(from_fn(response_headers))
        .layer(TraceLayer::new_for_http().make_span_with(span))
        .with_state(state)
}

/// As usual, but without the secrets that some addresses have in them.
fn span(request: &Request) -> tracing::Span {
    let path = request.uri().path();
    let secret = [
        secret_core::MAIL_PATH,
        secret_tools::webhooks::PATH,
        secret_tools::shares::PATH,
    ];
    let secret = secret.into_iter().find(|p| path.starts_with(p));
    let path = secret.unwrap_or(path);
    tracing::debug_span!("request", method = %request.method(), path)
}

/// Responses can hold tokens and private data, so nothing is cached unless a
/// route says otherwise.
async fn response_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}
