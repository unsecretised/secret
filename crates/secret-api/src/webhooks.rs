//! Webhooks: addresses that others send things to.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use secret_db::webhooks::{Delivery, Webhook};
use secret_tools::webhooks::{HookError, NewWebhook};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::{CurrentUser, SignedIn};
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};
use crate::settings::page_limit;

/// As much as `webhooks.max_body_kb` can be set to.
const MAX_BODY: usize = 25_600 << 10;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(receive_webhook))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .routes(routes!(list_webhooks, create_webhook))
        .routes(routes!(get_webhook, replace_webhook, delete_webhook))
        .routes(routes!(renew_webhook_address))
        .routes(routes!(test_webhook))
        .routes(routes!(list_deliveries))
        .routes(routes!(get_delivery))
}

impl From<HookError> for ApiError {
    fn from(error: HookError) -> Self {
        use HookError::*;
        let (status, code) = match error {
            Db(error) => return error.into(),
            Settings(error) => return error.into(),
            NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Refused(_) => (StatusCode::UNAUTHORIZED, "not_verified"),
            TooMany => (StatusCode::TOO_MANY_REQUESTS, "too_many_requests"),
            TooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
        };
        ApiError::new(status, code, error.to_string())
    }
}

/// Deliver something to a webhook. It is stored, and handled afterwards. The
/// same signed delivery again changes nothing.
#[utoipa::path(post, path = "/v1/hooks/{token}", tag = "webhooks", security(()), params(("token" = String, Path)),
    request_body(content = Vec<u8>, content_type = "application/octet-stream"), responses(
    (status = 202), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 413, body = ErrorBody), (status = 429, body = ErrorBody)))]
async fn receive_webhook(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let mut all = Map::new();
    for (name, value) in &headers {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
        all.insert(name.as_str().to_owned(), Value::String(value));
    }
    state.engine.receive_webhook(&token, all, &body).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Serialize, ToSchema)]
pub struct WebhookView {
    id: Uuid,
    name: String,
    source: String,
    verification: String,
    header: Option<String>,
    code: Option<String>,
    text: Option<String>,
    profile_id: Option<Uuid>,
    model_id: Option<Uuid>,
    chat_id: Option<Uuid>,
    enabled: bool,
    /// Where to send things. Shown only when it is new.
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

fn view(w: Webhook, url: Option<String>) -> WebhookView {
    WebhookView {
        id: w.id,
        name: w.name,
        source: w.source,
        verification: w.verification,
        header: w.header,
        code: w.code,
        text: w.text,
        profile_id: w.profile_id,
        model_id: w.model_id,
        chat_id: w.chat_id,
        enabled: w.enabled,
        url,
        created_at: w.created_at,
        updated_at: w.updated_at,
    }
}

#[derive(Serialize, ToSchema)]
pub struct WebhookList {
    items: Vec<WebhookView>,
}

fn address() -> String {
    "address".into()
}

fn none() -> String {
    "none".into()
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
pub struct WebhookBody {
    name: String,
    /// `address`: others send to an address of its own. `email`: whenever mail
    /// arrives for you.
    #[serde(default = "address")]
    source: String,
    /// How senders prove who they are: `none` (whoever knows the address),
    /// `header` (they send the secret in `header`, like GitLab), `github`, or
    /// `standard` (Standard Webhooks).
    #[serde(default = "none")]
    verification: String,
    header: Option<String>,
    /// From 8 to 500 characters. Kept encrypted. Leave out to keep the one
    /// there is.
    secret: Option<String>,
    /// Python with a function `run(headers, body, data)`, which looks at it
    /// first. `data` is the body read as JSON, or None. It runs where your
    /// commands run, each time without asking.
    code: Option<String>,
    /// What the assistant should do, in a new chat. It is also given what the
    /// code returned, or everything if there is no code. If the code returns
    /// nothing, no chat is started.
    text: Option<String>,
    profile_id: Option<Uuid>,
    model_id: Option<Uuid>,
    /// Go on in this chat, instead of starting a new one each time.
    chat_id: Option<Uuid>,
    #[serde(default = "yes")]
    enabled: bool,
}

fn new(id: Option<Uuid>, body: WebhookBody) -> NewWebhook {
    NewWebhook {
        id,
        name: body.name,
        source: body.source,
        verification: body.verification,
        header: body.header,
        secret: body.secret,
        code: body.code,
        text: body.text,
        profile_id: body.profile_id,
        model_id: body.model_id,
        chat_id: body.chat_id,
        enabled: body.enabled,
    }
}

/// Your webhooks, oldest first.
#[utoipa::path(get, path = "/v1/webhooks", tag = "webhooks", responses(
    (status = 200, body = WebhookList), (status = 401, body = ErrorBody)))]
async fn list_webhooks(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<WebhookList>, ApiError> {
    let all = state.engine.webhooks(&user.actor).await?;
    let items = all.into_iter().map(|w| view(w, None)).collect();
    Ok(Json(WebhookList { items }))
}

/// Make something happen when others send data, or when mail arrives.
#[utoipa::path(post, path = "/v1/webhooks", tag = "webhooks", responses(
    (status = 201, body = WebhookView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn create_webhook(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Json(body): Json<WebhookBody>,
) -> Result<(StatusCode, Json<WebhookView>), ApiError> {
    let saved = state.engine.save_webhook(&user.actor, new(None, body));
    let (saved, url) = saved.await?;
    Ok((StatusCode::CREATED, Json(view(saved, url))))
}

/// One webhook.
#[utoipa::path(get, path = "/v1/webhooks/{id}", tag = "webhooks", params(("id" = Uuid, Path)), responses(
    (status = 200, body = WebhookView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_webhook(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<WebhookView>, ApiError> {
    let found = state.engine.webhook(&user.actor, id).await?;
    Ok(Json(view(found, None)))
}

/// Replace a webhook. It keeps its address and history.
#[utoipa::path(put, path = "/v1/webhooks/{id}", tag = "webhooks", params(("id" = Uuid, Path)), responses(
    (status = 200, body = WebhookView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn replace_webhook(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<Uuid>,
    Json(body): Json<WebhookBody>,
) -> Result<Json<WebhookView>, ApiError> {
    let saved = state.engine.save_webhook(&user.actor, new(Some(id), body));
    let (saved, url) = saved.await?;
    Ok(Json(view(saved, url)))
}

/// Delete a webhook with its history. Chats it started stay.
#[utoipa::path(delete, path = "/v1/webhooks/{id}", tag = "webhooks", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_webhook(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_webhook(&user.actor, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct WebhookAddress {
    /// Shown only now.
    url: String,
}

/// Give a webhook another address. The old one stops working.
#[utoipa::path(post, path = "/v1/webhooks/{id}/address", tag = "webhooks", params(("id" = Uuid, Path)), responses(
    (status = 200, body = WebhookAddress), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn renew_webhook_address(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<Uuid>,
) -> Result<Json<WebhookAddress>, ApiError> {
    let url = state.engine.renew_webhook(&user.actor, id).await?;
    Ok(Json(WebhookAddress { url }))
}

#[derive(Deserialize, ToSchema)]
pub struct TestBody {
    /// With lowercase names.
    #[serde(default)]
    #[schema(value_type = Object)]
    headers: Map<String, Value>,
    #[serde(default)]
    body: String,
}

#[derive(Serialize, ToSchema)]
pub struct TestSent {
    /// See how it went at `/v1/webhook-deliveries/{id}`.
    delivery_id: Uuid,
}

/// Pretend that something arrived, without any check of the sender.
#[utoipa::path(post, path = "/v1/webhooks/{id}/test", tag = "webhooks", params(("id" = Uuid, Path)), responses(
    (status = 202, body = TestSent), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn test_webhook(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<TestBody>,
) -> Result<(StatusCode, Json<TestSent>), ApiError> {
    let headers = Value::Object(body.headers);
    let sent = state
        .engine
        .test_webhook(&user.actor, id, headers, &body.body);
    let delivery_id = sent.await?;
    Ok((StatusCode::ACCEPTED, Json(TestSent { delivery_id })))
}

#[derive(Deserialize, IntoParams)]
pub struct DeliveriesQuery {
    /// `next_cursor` of the page before.
    cursor: Option<Uuid>,
    /// From 1 to 200. Defaults to 50.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct DeliveryView {
    id: Uuid,
    webhook_id: Uuid,
    /// `pending`, `running` (its code), `done`, or `failed`.
    state: String,
    /// What the code said, or why it failed.
    output: Option<String>,
    test: bool,
    chat_id: Option<Uuid>,
    run_id: Option<Uuid>,
    /// Without those that hold credentials.
    #[schema(value_type = Object)]
    headers: Value,
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    finished_at: Option<OffsetDateTime>,
}

impl From<Delivery> for DeliveryView {
    fn from(d: Delivery) -> Self {
        DeliveryView {
            id: d.id,
            webhook_id: d.webhook_id,
            state: d.state,
            output: d.output,
            test: d.test,
            chat_id: d.chat_id,
            run_id: d.run_id,
            headers: d.headers,
            received_at: d.received_at,
            finished_at: d.finished_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct DeliveryPage {
    items: Vec<DeliveryView>,
    next_cursor: Option<Uuid>,
}

/// What arrived at a webhook, newest first. The last 200 are kept.
#[utoipa::path(get, path = "/v1/webhooks/{id}/deliveries", tag = "webhooks",
    params(("id" = Uuid, Path), DeliveriesQuery), responses(
    (status = 200, body = DeliveryPage), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn list_deliveries(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<DeliveriesQuery>,
) -> Result<Json<DeliveryPage>, ApiError> {
    let limit = page_limit(&state, &user, query.limit).await?;
    let found = state
        .engine
        .deliveries(&user.actor, id, query.cursor, limit + 1);
    let mut items = found.await?;
    let more = items.len() as i64 > limit;
    items.truncate(limit as usize);
    Ok(Json(DeliveryPage {
        next_cursor: items.last().filter(|_| more).map(|d| d.id),
        items: items.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Serialize, ToSchema)]
pub struct DeliveryDetail {
    #[serde(flatten)]
    delivery: DeliveryView,
    /// What was sent, as text.
    body: String,
}

/// One delivery, with what was sent.
#[utoipa::path(get, path = "/v1/webhook-deliveries/{id}", tag = "webhooks", params(("id" = Uuid, Path)), responses(
    (status = 200, body = DeliveryDetail), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_delivery(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<DeliveryDetail>, ApiError> {
    let found = state.engine.delivery(&user.actor, id).await?;
    let body = String::from_utf8_lossy(&found.body).into_owned();
    Ok(Json(DeliveryDetail {
        delivery: found.into(),
        body,
    }))
}
