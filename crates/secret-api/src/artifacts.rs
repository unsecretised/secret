//! Artifacts: files that users and the assistant make.

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use secret_db::artifacts::{Artifact, Version};
use secret_files::{Author, Target, View};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tower::ServiceExt;
use tower_http::services::ServeFile;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};
use crate::settings::page_limit;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_artifacts, create_artifact))
        .routes(routes!(get_artifact, rename_artifact, delete_artifact))
        .routes(routes!(download_artifact, update_artifact))
        .routes(routes!(list_artifact_versions))
        .routes(routes!(restore_artifact))
        .routes(routes!(get_storage))
}

#[derive(Serialize, ToSchema)]
pub struct ArtifactView {
    id: Uuid,
    name: String,
    /// Guessed from the name.
    media_type: String,
    /// The latest version, from 1.
    version: i32,
    /// Of the latest version.
    size_bytes: i64,
    /// Where it was made.
    chat_id: Option<Uuid>,
    /// Only chats with this profile see it, or all that use global memory
    /// if null.
    profile_id: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

impl From<Artifact> for ArtifactView {
    fn from(a: Artifact) -> Self {
        ArtifactView {
            id: a.id,
            name: a.name,
            media_type: a.media_type,
            version: a.version,
            size_bytes: a.size_bytes,
            chat_id: a.chat_id,
            profile_id: a.profile_id,
            created_at: a.created_at,
            updated_at: a.updated_at,
        }
    }
}

#[derive(Deserialize, IntoParams)]
pub struct ArtifactsQuery {
    /// Only files with this in their name.
    search: Option<String>,
    /// Only files of this profile.
    profile_id: Option<Uuid>,
    /// `next_cursor` of the page before.
    cursor: Option<Uuid>,
    /// From 1 to 200. Defaults to 50.
    limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct ArtifactPage {
    /// In the order they were made, newest first.
    items: Vec<ArtifactView>,
    next_cursor: Option<Uuid>,
}

/// All your files, newest first.
#[utoipa::path(get, path = "/v1/artifacts", tag = "artifacts", params(ArtifactsQuery), responses(
    (status = 200, body = ArtifactPage), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn list_artifacts(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ArtifactsQuery>,
) -> Result<Json<ArtifactPage>, ApiError> {
    let limit = page_limit(&state, &user, query.limit).await?;
    let view = query.profile_id.map(|id| View {
        profile_id: Some(id),
        global: false,
    });
    let search = query.search.as_deref();
    let mut items = state
        .engine
        .files()
        .list(&user.actor, view, search, query.cursor, limit + 1)
        .await?;
    let more = items.len() as i64 > limit;
    items.truncate(limit as usize);
    Ok(Json(ArtifactPage {
        next_cursor: items.last().filter(|_| more).map(|a| a.id),
        items: items.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Deserialize, IntoParams)]
pub struct NewArtifactQuery {
    /// The file's name, with its extension.
    name: String,
    /// Make it part of a profile.
    profile_id: Option<Uuid>,
}

/// Upload a file. The body is its contents.
#[utoipa::path(post, path = "/v1/artifacts", tag = "artifacts", params(NewArtifactQuery),
    request_body(content = Vec<u8>, content_type = "application/octet-stream"), responses(
    (status = 201, body = ArtifactView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 413, body = ErrorBody), (status = 422, body = ErrorBody), (status = 507, body = ErrorBody)))]
async fn create_artifact(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<NewArtifactQuery>,
    body: Body,
) -> Result<(StatusCode, Json<ArtifactView>), ApiError> {
    // Before the upload, which may take long.
    let name = secret_files::check_name(&query.name)?;
    if let Some(id) = query.profile_id {
        state.engine.memory().profile(&user.actor, id).await?;
    }
    let files = state.engine.files();
    let contents = files.receive(&user.actor, body.into_data_stream()).await?;
    let target = Target::New {
        name,
        profile_id: query.profile_id,
        chat_id: None,
    };
    let made = files
        .save(&user.actor, target, contents, Author::User)
        .await?;
    Ok((StatusCode::CREATED, Json(made.into())))
}

/// One file's details.
#[utoipa::path(get, path = "/v1/artifacts/{id}", tag = "artifacts", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ArtifactView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_artifact(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<ArtifactView>, ApiError> {
    let found = state.engine.files().get(&user.actor, None, id).await?;
    Ok(Json(found.into()))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameArtifactBody {
    name: String,
}

/// Rename a file.
#[utoipa::path(patch, path = "/v1/artifacts/{id}", tag = "artifacts", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ArtifactView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn rename_artifact(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<RenameArtifactBody>,
) -> Result<Json<ArtifactView>, ApiError> {
    let files = state.engine.files();
    Ok(Json(
        files.rename(&user.actor, id, &body.name).await?.into(),
    ))
}

/// Delete a file with all its versions.
#[utoipa::path(delete, path = "/v1/artifacts/{id}", tag = "artifacts", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_artifact(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.engine.files().delete(&user.actor, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, IntoParams)]
pub struct DownloadQuery {
    /// Defaults to the latest.
    version: Option<i32>,
}

/// Download a file. Supports ranges.
#[utoipa::path(get, path = "/v1/artifacts/{id}/content", tag = "artifacts", params(("id" = Uuid, Path), DownloadQuery), responses(
    (status = 200, content_type = "application/octet-stream", body = Vec<u8>), (status = 206),
    (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn download_artifact(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<DownloadQuery>,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    let files = state.engine.files();
    let artifact = files.get(&user.actor, None, id).await?;
    let path = files.path(&user.actor, &artifact, query.version).await?;
    Ok(serve(&path, &artifact, request).await)
}

/// Sends a file so that nothing in it can run on Secret's own domain.
pub async fn serve(
    path: &std::path::Path,
    artifact: &Artifact,
    request: Request<Body>,
) -> Response {
    let served = ServeFile::new(path).oneshot(request).await;
    let mut response = served.expect("cannot fail").into_response();
    let status = response.status();
    let headers = response.headers_mut();
    if let Ok(kind) = HeaderValue::from_str(&artifact.media_type)
        && status.is_success()
    {
        headers.insert(header::CONTENT_TYPE, kind);
    }
    let disposition = disposition(&artifact.name);
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).expect("only visible ASCII"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    response
}

/// Sends something that is no artifact, with the same care.
pub fn download(contents: Vec<u8>, name: &str, media_type: &str) -> Response {
    let kind = HeaderValue::from_str(media_type)
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    let disposition = HeaderValue::from_str(&disposition(name)).expect("only visible ASCII");
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_DISPOSITION, disposition),
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        ),
    ];
    (headers, contents).into_response()
}

/// Always a download, never shown in place.
fn disposition(name: &str) -> String {
    let encoded: String = name
        .bytes()
        .map(|b| match b {
            b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => char::from(b).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect();
    format!("attachment; filename*=UTF-8''{encoded}")
}

/// Upload a new version of a file. The body is its contents.
#[utoipa::path(put, path = "/v1/artifacts/{id}/content", tag = "artifacts", params(("id" = Uuid, Path)),
    request_body(content = Vec<u8>, content_type = "application/octet-stream"), responses(
    (status = 200, body = ArtifactView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 413, body = ErrorBody), (status = 507, body = ErrorBody)))]
async fn update_artifact(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    body: Body,
) -> Result<Json<ArtifactView>, ApiError> {
    let files = state.engine.files();
    files.get(&user.actor, None, id).await?;
    let contents = files.receive(&user.actor, body.into_data_stream()).await?;
    let target = Target::Existing(id);
    let saved = files
        .save(&user.actor, target, contents, Author::User)
        .await?;
    Ok(Json(saved.into()))
}

#[derive(Serialize, ToSchema)]
pub struct ArtifactVersionView {
    version: i32,
    size_bytes: i64,
    sha256: String,
    /// `user` or `assistant`.
    author: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<Version> for ArtifactVersionView {
    fn from(v: Version) -> Self {
        ArtifactVersionView {
            version: v.version,
            size_bytes: v.size_bytes,
            sha256: v.sha256,
            author: v.author,
            created_at: v.created_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ArtifactVersionList {
    /// Newest first.
    items: Vec<ArtifactVersionView>,
}

/// Every version of a file.
#[utoipa::path(get, path = "/v1/artifacts/{id}/versions", tag = "artifacts", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ArtifactVersionList), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn list_artifact_versions(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<ArtifactVersionList>, ApiError> {
    let items = state.engine.files().versions(&user.actor, id).await?;
    Ok(Json(ArtifactVersionList {
        items: items.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreBody {
    version: i32,
}

/// Go back to an older version. It becomes a new version, so nothing is lost.
#[utoipa::path(post, path = "/v1/artifacts/{id}/restore", tag = "artifacts", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ArtifactView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 507, body = ErrorBody)))]
async fn restore_artifact(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<RestoreBody>,
) -> Result<Json<ArtifactView>, ApiError> {
    let files = state.engine.files();
    let restored = files
        .restore(&user.actor, id, body.version, Author::User)
        .await?;
    Ok(Json(restored.into()))
}

#[derive(Serialize, ToSchema)]
pub struct StorageView {
    /// By all your files, with every version.
    used_bytes: u64,
    limit_bytes: u64,
}

/// How much room your files take.
#[utoipa::path(get, path = "/v1/storage", tag = "artifacts", responses(
    (status = 200, body = StorageView), (status = 401, body = ErrorBody)))]
async fn get_storage(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<StorageView>, ApiError> {
    let (used_bytes, limit_bytes) = state.engine.files().usage(&user.actor).await?;
    Ok(Json(StorageView {
        used_bytes,
        limit_bytes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_break_out_of_the_header() {
        let got = disposition("a\"; x=\r\né.txt");
        let expected = "attachment; filename*=UTF-8''a%22%3B%20x%3D%0D%0A%C3%A9.txt";
        assert_eq!(got, expected);
    }
}
