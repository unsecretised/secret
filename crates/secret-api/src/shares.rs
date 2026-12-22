//! Links that show a file or a chat to everyone who has them, and the one
//! page behind them. It has no scripts.

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Form, State};
use axum::http::{HeaderName, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Router, extract};
use pulldown_cmark::{CowStr, Event, HeadingLevel, Options, Parser, Tag, TagEnd, html};
use secret_core::{ShareLimits, Visit};
use secret_db::shares::Share;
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

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_shares, create_share))
        .routes(routes!(delete_share))
        .routes(routes!(get_share_content))
        .routes(routes!(preview_chat_share))
}

pub fn pages() -> Router<AppState> {
    let css = (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("pages/share.css"),
    );
    Router::new()
        .route("/s/{token}", get(look).post(ask))
        .layer(DefaultBodyLimit::max(8 << 10))
        .route("/share.css", get(async move || css))
}

#[derive(Serialize, ToSchema)]
pub struct ShareView {
    id: Uuid,
    /// Of the file, or the title of the chat, when it was shared.
    name: String,
    artifact_id: Option<Uuid>,
    artifact_version: Option<i32>,
    /// `None` if the chat was deleted. The link still works.
    chat_id: Option<Uuid>,
    has_password: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
    max_uses: Option<i32>,
    /// How often it was downloaded or opened.
    uses: i32,
    /// Whether the link still works.
    active: bool,
    /// Shown only when it is new.
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

fn view(s: Share, url: Option<String>) -> ShareView {
    let now = OffsetDateTime::now_utc();
    ShareView {
        active: s.expires_at.is_none_or(|at| at > now) && s.max_uses.is_none_or(|m| s.uses < m),
        id: s.id,
        name: s.name,
        artifact_id: s.artifact_id,
        artifact_version: s.artifact_version,
        chat_id: s.chat_id,
        has_password: s.password.is_some(),
        expires_at: s.expires_at,
        max_uses: s.max_uses,
        uses: s.uses,
        url,
        created_at: s.created_at,
    }
}

#[derive(Serialize, ToSchema)]
pub struct ShareList {
    items: Vec<ShareView>,
}

#[derive(Deserialize, ToSchema)]
pub struct ShareBody {
    /// Either this, for a file, or `chat_id`.
    artifact_id: Option<Uuid>,
    /// Defaults to the latest. Later versions are not shown.
    artifact_version: Option<i32>,
    chat_id: Option<Uuid>,
    /// Only these messages of the chat. Defaults to all of the visible branch.
    message_ids: Option<Vec<Uuid>>,
    /// 8 to 200 characters.
    password: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
    /// How often it can be downloaded or opened.
    max_uses: Option<i32>,
}

/// Your links, newest first, also those that no longer work.
#[utoipa::path(get, path = "/v1/shares", tag = "shares", responses(
    (status = 200, body = ShareList), (status = 401, body = ErrorBody)))]
async fn list_shares(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<ShareList>, ApiError> {
    let all = state.engine.shares(&user.actor).await?;
    let items = all.into_iter().map(|s| view(s, None)).collect();
    Ok(Json(ShareList { items }))
}

/// Show a file or a chat to everyone who has the link. Of a chat, a copy of its
/// text is made, without thinking, tools, or files. See it first with
/// `/v1/chats/{id}/share-preview`.
#[utoipa::path(post, path = "/v1/shares", tag = "shares", responses(
    (status = 201, body = ShareView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn create_share(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Json(body): Json<ShareBody>,
) -> Result<(StatusCode, Json<ShareView>), ApiError> {
    let limits = ShareLimits {
        password: body.password,
        expires_at: body.expires_at,
        max_uses: body.max_uses,
    };
    let (engine, actor) = (&state.engine, &user.actor);
    let (share, url) = match (body.artifact_id, body.chat_id) {
        (Some(id), None) => {
            let made = engine.share_file(actor, id, body.artifact_version, limits);
            made.await?
        }
        (None, Some(id)) => {
            let made = engine.share_chat(actor, id, body.message_ids.as_deref(), limits);
            made.await?
        }
        _ => return Err(ApiError::invalid("give either artifact_id or chat_id")),
    };
    Ok((StatusCode::CREATED, Json(view(share, Some(url)))))
}

/// Make a link stop working. What it shows stays.
#[utoipa::path(delete, path = "/v1/shares/{id}", tag = "shares", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_share(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_share(&user.actor, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct SharedMessage {
    /// `user` or `assistant`.
    role: String,
    /// Markdown.
    text: String,
}

/// What others see of a chat.
#[derive(Serialize, Deserialize, ToSchema)]
pub struct SharedChat {
    title: String,
    messages: Vec<SharedMessage>,
}

fn read(content: Value) -> Result<SharedChat, ApiError> {
    serde_json::from_value(content).map_err(|error| {
        tracing::error!(%error, "a shared chat cannot be read");
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Something went wrong.",
        )
    })
}

/// What others see of a chat that you shared.
#[utoipa::path(get, path = "/v1/shares/{id}/content", tag = "shares", params(("id" = Uuid, Path)), responses(
    (status = 200, body = SharedChat), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_share_content(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<SharedChat>, ApiError> {
    let all = state.engine.shares(&user.actor).await?;
    let content = all.into_iter().find(|s| s.id == id).and_then(|s| s.content);
    let missing = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "There is no such shared chat.",
        )
    };
    Ok(Json(read(content.ok_or_else(missing)?)?))
}

/// What others would see of this chat if you shared all of it now.
#[utoipa::path(get, path = "/v1/chats/{id}/share-preview", tag = "shares", params(("id" = Uuid, Path)), responses(
    (status = 200, body = SharedChat), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn preview_chat_share(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<SharedChat>, ApiError> {
    let content = state.engine.shown_of_chat(&user.actor, id, None).await?;
    Ok(Json(read(content)?))
}

// ---- The page ----

#[derive(Deserialize)]
struct Asked {
    #[serde(default)]
    password: String,
}

async fn look(
    State(state): State<AppState>,
    extract::Path(token): extract::Path<String>,
) -> Response {
    answer(&state, &token, None).await
}

async fn ask(
    State(state): State<AppState>,
    extract::Path(token): extract::Path<String>,
    Form(asked): Form<Asked>,
) -> Response {
    answer(&state, &token, Some(&asked.password)).await
}

async fn answer(state: &AppState, token: &str, asked: Option<&str>) -> Response {
    let visit = match state.engine.visit(token, asked).await {
        Ok(visit) => visit,
        Err(error) => {
            tracing::error!(%error, "a share could not be shown");
            let text = "<h1>Something went wrong</h1><p>Please try again later.</p>";
            return page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong",
                text,
            );
        }
    };
    match visit {
        Visit::Nothing => {
            let text = "<h1>This link does not work</h1><p>It may have expired, been used up, or been removed. Ask the person who sent it for a new one.</p>";
            page(StatusCode::NOT_FOUND, "This link does not work", text)
        }
        Visit::Closed {
            password,
            wrong,
            file,
        } => {
            let status = if wrong {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::OK
            };
            let (title, about) = match &file {
                Some((name, bytes)) => (name.as_str(), size(*bytes)),
                None if password => (
                    "Enter the password",
                    "The person who sent this link has it.".into(),
                ),
                None => (
                    "Shared chat",
                    "This link can only be opened a few times.".into(),
                ),
            };
            let button = if file.is_some() { "Download" } else { "Open" };
            let mut form = String::new();
            if password {
                let (error, more) = match wrong {
                    true => (
                        "<p class=\"error\" id=\"error\">That is not the password.</p>",
                        " aria-invalid=\"true\" aria-describedby=\"error\"",
                    ),
                    false => ("", ""),
                };
                form = format!(
                    "<label for=\"password\">Password</label><input id=\"password\" name=\"password\" type=\"password\" autocomplete=\"off\" required autofocus{more}>{error}"
                );
            }
            let body = format!(
                "<h1>{}</h1><p class=\"muted\">{}</p><form method=\"post\">{form}<button>{button}</button></form>",
                escape(title),
                escape(&about)
            );
            page(status, title, &body)
        }
        Visit::File(artifact, path) => {
            // Always whole, so that a limit cannot be got around in parts.
            let request = Request::new(Body::empty());
            crate::artifacts::serve(&path, &artifact, request).await
        }
        Visit::Chat(content) => match read(content) {
            Ok(chat) => {
                let mut body = format!("<h1>{}</h1>", escape(&chat.title));
                for m in &chat.messages {
                    let who = if m.role == "user" {
                        "User"
                    } else {
                        "Assistant"
                    };
                    body += &format!(
                        "<article><h2>{who}</h2><div>{}</div></article>",
                        markdown(&m.text)
                    );
                }
                page(StatusCode::OK, &chat.title, &body)
            }
            Err(error) => error.into_response(),
        },
    }
}

fn page(status: StatusCode, title: &str, body: &str) -> Response {
    const POLICY: &str = "default-src 'none'; style-src 'self'; form-action 'self'; \
        base-uri 'none'; frame-ancestors 'none'";
    let headers: [(HeaderName, &str); 4] = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::REFERRER_POLICY, "no-referrer"),
        (HeaderName::from_static("x-robots-tag"), "noindex, nofollow"),
    ];
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{}</title><link rel=\"stylesheet\" href=\"/share.css\"></head><body><main>{body}</main></body></html>",
        escape(title)
    );
    (status, headers, html).into_response()
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn size(bytes: i64) -> String {
    match bytes as f64 {
        b if b < 1e3 => format!("{bytes} bytes"),
        b if b < 1e6 => format!("{:.0} KB", b / 1e3),
        b if b < 1e9 => format!("{:.1} MB", b / 1e6),
        b => format!("{:.1} GB", b / 1e9),
    }
}

/// HTML in the text is shown as text, links go only to web and mail
/// addresses, and pictures become links, so opening the page tells no one.
fn markdown(text: &str) -> String {
    let safe = |url: &str| {
        let url = url.to_ascii_lowercase();
        ["https://", "http://", "mailto:"]
            .iter()
            .any(|s| url.starts_with(s))
    };
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let events = Parser::new_ext(text, options).map(|event| match event {
        Event::Html(t) | Event::InlineHtml(t) => Event::Text(t),
        // Below the page's own headings.
        Event::Start(Tag::Heading { level, .. }) => Event::Start(Tag::Heading {
            level: below(level),
            id: None,
            classes: Vec::new(),
            attrs: Vec::new(),
        }),
        Event::End(TagEnd::Heading(level)) => Event::End(TagEnd::Heading(below(level))),
        Event::Start(
            Tag::Link {
                link_type,
                dest_url,
                title,
                ..
            }
            | Tag::Image {
                link_type,
                dest_url,
                title,
                ..
            },
        ) => Event::Start(Tag::Link {
            link_type,
            dest_url: if safe(&dest_url) {
                dest_url
            } else {
                CowStr::Borrowed("#")
            },
            title,
            id: CowStr::Borrowed(""),
        }),
        Event::End(TagEnd::Image) => Event::End(TagEnd::Link),
        other => other,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

fn below(level: HeadingLevel) -> HeadingLevel {
    match level {
        HeadingLevel::H1 | HeadingLevel::H2 => HeadingLevel::H3,
        HeadingLevel::H3 => HeadingLevel::H4,
        HeadingLevel::H4 => HeadingLevel::H5,
        _ => HeadingLevel::H6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_cannot_become_code() {
        let html = markdown(
            "# Hi\n<script>alert(1)</script> <img src=x onerror=y>\n\n[a](javascript:alert(1)) [b](https://example.com/?q=\"x) ![pic](https://track.example/p.png)\n\n```\n<b>\n```",
        );
        for bad in ["<script", "<img", "javascript:", "<b>", "<h1"] {
            assert!(!html.contains(bad), "{bad} in {html}");
        }
        assert!(html.contains("<h3>Hi</h3>") && html.contains("&lt;script&gt;"));
        assert!(
            html.contains("<a href=\"https://track.example/p.png\""),
            "{html}"
        );
        assert_eq!(escape("<a href='\"&"), "&lt;a href=&#39;&quot;&amp;");
    }
}
