//! Mail that a Cloudflare Email Worker, or anything alike, forwards here.

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::Response;
use secret_db::emails::Email;
use secret_tools::email::EmailError;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::artifacts::download;
use crate::auth::{CurrentUser, SignedIn};
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};
use crate::settings::page_limit;

/// Cloudflare takes messages of up to 25 MiB.
const MAX_MESSAGE: usize = 32 << 20;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(receive_email))
        .layer(DefaultBodyLimit::max(MAX_MESSAGE))
        .routes(routes!(
            get_email_address,
            create_email_address,
            delete_email_address
        ))
        .routes(routes!(list_emails))
        .routes(routes!(get_email, delete_email))
        .routes(routes!(download_email))
        .routes(routes!(download_email_attachment))
}

impl From<EmailError> for ApiError {
    fn from(error: EmailError) -> Self {
        use EmailError::*;
        let (status, code) = match error {
            Db(error) => return error.into(),
            Settings(error) => return error.into(),
            NoAddress | NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Empty | Unreadable => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_message"),
            Full => (StatusCode::INSUFFICIENT_STORAGE, "storage_full"),
        };
        ApiError::new(status, code, error.to_string())
    }
}

/// Deliver a message. The body is the original message (RFC 822), and the
/// secret in the address says whose mailbox it goes to. It is stored once this
/// answers 201; with any other answer it is not, and can be sent again.
#[utoipa::path(post, path = "/v1/inbound-email/{token}", tag = "email", security(()), params(("token" = String, Path)),
    request_body(content = Vec<u8>, content_type = "message/rfc822"), responses(
    (status = 201), (status = 404, body = ErrorBody), (status = 413, body = ErrorBody),
    (status = 422, body = ErrorBody), (status = 507, body = ErrorBody)))]
async fn receive_email(
    State(state): State<AppState>,
    Path(token): Path<String>,
    raw: Bytes,
) -> Result<StatusCode, ApiError> {
    state.engine.receive_email(&token, &raw).await?;
    Ok(StatusCode::CREATED)
}

#[derive(Serialize, ToSchema)]
pub struct EmailAddressView {
    /// When it was made. Null if there is none.
    #[serde(with = "time::serde::rfc3339::option")]
    created_at: Option<OffsetDateTime>,
}

/// Whether there is an address to forward your mail to.
#[utoipa::path(get, path = "/v1/email-address", tag = "email", responses(
    (status = 200, body = EmailAddressView), (status = 401, body = ErrorBody)))]
async fn get_email_address(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<EmailAddressView>, ApiError> {
    let created_at = state.engine.email_address(&user.actor).await?;
    Ok(Json(EmailAddressView { created_at }))
}

#[derive(Serialize, ToSchema)]
pub struct NewEmailAddress {
    /// Set this as `EMAILINPUT_URL` of the worker. Anyone who has it can put
    /// mail in your mailbox. It is shown only once.
    url: String,
}

/// Make a new address to forward your mail to. An earlier one stops working.
#[utoipa::path(post, path = "/v1/email-address", tag = "email", responses(
    (status = 201, body = NewEmailAddress), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn create_email_address(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<(StatusCode, Json<NewEmailAddress>), ApiError> {
    let url = state.engine.new_email_address(&user.actor).await?;
    Ok((StatusCode::CREATED, Json(NewEmailAddress { url })))
}

/// Stop taking mail. What has arrived stays.
#[utoipa::path(delete, path = "/v1/email-address", tag = "email", responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn delete_email_address(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_email_address(&user.actor).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, ToSchema)]
pub struct EmailSummary {
    id: Uuid,
    /// As written in the message. It can be fake.
    from: String,
    to: String,
    subject: String,
    #[serde(with = "time::serde::rfc3339::option")]
    sent_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    size_bytes: i64,
    attachment_count: i32,
}

impl From<Email> for EmailSummary {
    fn from(e: Email) -> Self {
        EmailSummary {
            id: e.id,
            from: e.sender,
            to: e.recipients,
            subject: e.subject,
            sent_at: e.sent_at,
            received_at: e.received_at,
            size_bytes: e.size_bytes,
            attachment_count: e.attachments,
        }
    }
}

#[derive(Deserialize, IntoParams)]
pub struct EmailsQuery {
    /// In the sender, subject, or text.
    search: Option<String>,
    /// `next_cursor` of the page before.
    cursor: Option<Uuid>,
    /// From 1 to 200. Defaults to 50.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct EmailPage {
    items: Vec<EmailSummary>,
    next_cursor: Option<Uuid>,
}

/// Your mail, newest first.
#[utoipa::path(get, path = "/v1/emails", tag = "email", params(EmailsQuery), responses(
    (status = 200, body = EmailPage), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn list_emails(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<EmailsQuery>,
) -> Result<Json<EmailPage>, ApiError> {
    let limit = page_limit(&state, &user, query.limit).await?;
    let search = query.search.as_deref();
    let found = state
        .engine
        .emails(&user.actor, search, query.cursor, limit + 1);
    let mut items = found.await?;
    let more = items.len() as i64 > limit;
    items.truncate(limit as usize);
    Ok(Json(EmailPage {
        next_cursor: items.last().filter(|_| more).map(|e| e.id),
        items: items.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Serialize, ToSchema)]
pub struct AttachmentView {
    /// From 1, for downloading it.
    number: usize,
    name: String,
    media_type: String,
    size_bytes: usize,
}

#[derive(Serialize, ToSchema)]
pub struct EmailView {
    #[serde(flatten)]
    summary: EmailSummary,
    /// Plain text, made from HTML if there is nothing else.
    text: String,
    attachments: Vec<AttachmentView>,
}

/// One email.
#[utoipa::path(get, path = "/v1/emails/{id}", tag = "email", params(("id" = Uuid, Path)), responses(
    (status = 200, body = EmailView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn get_email(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<EmailView>, ApiError> {
    let (email, contents) = state.engine.email(&user.actor, id).await?;
    let attachments = contents.attachments.into_iter().enumerate();
    let attachments = attachments.map(|(i, a)| AttachmentView {
        number: i + 1,
        name: a.name,
        media_type: a.media_type,
        size_bytes: a.contents.len(),
    });
    Ok(Json(EmailView {
        summary: email.into(),
        text: contents.text,
        attachments: attachments.collect(),
    }))
}

/// Delete an email.
#[utoipa::path(delete, path = "/v1/emails/{id}", tag = "email", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_email(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_email(&user.actor, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The message exactly as it arrived.
#[utoipa::path(get, path = "/v1/emails/{id}/raw", tag = "email", params(("id" = Uuid, Path)), responses(
    (status = 200, body = Vec<u8>, content_type = "message/rfc822"), (status = 401, body = ErrorBody),
    (status = 404, body = ErrorBody)))]
async fn download_email(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let raw = state.engine.raw_email(&user.actor, id).await?;
    Ok(download(raw, "message.eml", "message/rfc822"))
}

/// Download an attachment.
#[utoipa::path(get, path = "/v1/emails/{id}/attachments/{number}", tag = "email",
    params(("id" = Uuid, Path), ("number" = usize, Path)), responses(
    (status = 200, body = Vec<u8>, content_type = "application/octet-stream"), (status = 401, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn download_email_attachment(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((id, number)): Path<(Uuid, usize)>,
) -> Result<Response, ApiError> {
    let (_, contents) = state.engine.email(&user.actor, id).await?;
    let mut all = contents.attachments.into_iter();
    let found = number.checked_sub(1).and_then(|n| all.nth(n));
    let found = found.ok_or(EmailError::NotFound)?;
    Ok(download(found.contents, &found.name, &found.media_type))
}
