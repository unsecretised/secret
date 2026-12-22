//! One endpoint per setting, generated from the registry, plus history and undo.

use axum::Router;
use axum::extract::State;
use axum::routing::get;
use secret_db::settings::{Change, Target};
use secret_settings::{Applied, Context, Effective, Registry, SettingDef, keys};
use secret_types::{Permission, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value;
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
        .routes(routes!(list))
        .routes(routes!(history))
        .routes(routes!(undo))
}

/// Three endpoints per setting. `openapi::with_settings` describes them.
pub fn setting_routes(registry: &Registry) -> Router<AppState> {
    let mut router = Router::new();
    for def in registry.iter() {
        let key = def.key;
        let methods = get(async move |state, user, query| read(state, user, query, key).await)
            .put(async move |state, user, query, body| write(state, user, query, body, key).await)
            .delete(async move |state, user, query| reset(state, user, query, key).await);
        router = router.route(&format!("/v1/settings/{key}"), methods);
    }
    router
}

#[derive(Serialize, ToSchema)]
pub struct SettingView {
    key: &'static str,
    summary: &'static str,
    /// The value in effect for you.
    value: Value,
    /// Where it came from: a scope, or `default`.
    source: &'static str,
    default: Value,
    /// Scopes where this setting can be stored.
    scopes: Vec<&'static str>,
    needs_restart: bool,
    needs_confirmation: bool,
}

impl SettingView {
    fn new(def: &SettingDef, effective: Effective) -> Self {
        SettingView {
            key: def.key,
            summary: def.summary,
            value: effective.value,
            source: effective.source.map_or("default", Scope::as_str),
            default: (def.default)(),
            scopes: def.scopes.iter().map(|s| s.as_str()).collect(),
            needs_restart: def.needs_restart,
            needs_confirmation: def.needs_confirmation,
        }
    }
}

#[derive(Deserialize, IntoParams)]
pub struct PlaceQuery {
    /// Show what is in effect for chats with this profile.
    profile_id: Option<Uuid>,
    /// Show what is in effect for this chat, with its profile.
    chat_id: Option<Uuid>,
}

#[derive(Deserialize)]
struct ScopeQuery {
    scope: Option<String>,
    profile_id: Option<Uuid>,
    chat_id: Option<Uuid>,
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteBody {
    /// Required, but optional here so that a missing value gets a clear error.
    value: Option<Value>,
    #[serde(default)]
    confirm: bool,
}

#[derive(Serialize, ToSchema)]
pub struct WriteResult {
    /// Use this to undo the change. Null if the value was already set.
    change_id: Option<Uuid>,
    /// The change takes effect after the server restarts.
    needs_restart: bool,
}

impl From<Applied> for WriteResult {
    fn from(applied: Applied) -> Self {
        WriteResult {
            change_id: applied.change_id,
            needs_restart: applied.needs_restart,
        }
    }
}

/// Fails unless the profile or chat is the user's own.
async fn context(
    state: &AppState,
    user: &CurrentUser,
    place: &PlaceQuery,
) -> Result<Context, ApiError> {
    let mut ctx = Context {
        user: Some(user.id),
        ..Default::default()
    };
    match (place.profile_id, place.chat_id) {
        (None, None) => {}
        (Some(id), None) => {
            ctx.profile = Some(state.engine.memory().profile(&user.actor, id).await?.id);
        }
        (None, Some(id)) => {
            let detail = state.engine.chat_detail(&user.actor, id).await?;
            ctx.profile = detail.chat().profile_id;
            ctx.chat = Some(id);
        }
        (Some(_), Some(_)) => {
            return Err(ApiError::invalid("give profile_id or chat_id, not both"));
        }
    }
    Ok(ctx)
}

/// Fails unless the profile or chat is the user's own.
async fn target(
    state: &AppState,
    user: &CurrentUser,
    query: &ScopeQuery,
) -> Result<Target, ApiError> {
    match (query.scope.as_deref(), query.profile_id, query.chat_id) {
        (Some("system"), None, None) => Ok(Target::SYSTEM),
        (Some("user"), None, None) => Ok(Target::user(user.id)),
        (Some("profile"), Some(id), None) => {
            state.engine.memory().profile(&user.actor, id).await?;
            Ok(Target::profile(id, user.id))
        }
        (Some("chat"), None, Some(id)) => {
            state.engine.chat_detail(&user.actor, id).await?;
            Ok(Target::chat(id, user.id))
        }
        _ => Err(ApiError::invalid(
            "scope must be system, user, profile (with profile_id), or chat (with chat_id)",
        )),
    }
}

async fn read(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(place): Query<PlaceQuery>,
    key: &'static str,
) -> Result<Json<SettingView>, ApiError> {
    user.require(Permission::SettingsRead)?;
    let ctx = context(&state, &user, &place).await?;
    let effective = state.settings.get(&user.actor, &ctx, key).await?;
    let def = state.settings.registry().get(key).expect("route exists");
    Ok(Json(SettingView::new(def, effective)))
}

async fn write(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ScopeQuery>,
    Json(body): Json<WriteBody>,
    key: &'static str,
) -> Result<Json<WriteResult>, ApiError> {
    let value = body
        .value
        .ok_or_else(|| ApiError::invalid("value is required"))?;
    let target = target(&state, &user, &query).await?;
    let confirm = body.confirm || query.confirm;
    let applied = state
        .settings
        .set(&user.actor, &target, key, Some(value), confirm)
        .await?;
    Ok(Json(applied.into()))
}

async fn reset(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ScopeQuery>,
    key: &'static str,
) -> Result<Json<WriteResult>, ApiError> {
    let target = target(&state, &user, &query).await?;
    let applied = state
        .settings
        .set(&user.actor, &target, key, None, query.confirm)
        .await?;
    Ok(Json(applied.into()))
}

#[derive(Serialize, ToSchema)]
pub struct SettingList {
    items: Vec<SettingView>,
}

/// Every setting, with the value in effect for you and where it came from.
#[utoipa::path(get, path = "/v1/settings", operation_id = "list_settings", tag = "settings", params(PlaceQuery), responses(
    (status = 200, body = SettingList), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
pub async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(place): Query<PlaceQuery>,
) -> Result<Json<SettingList>, ApiError> {
    user.require(Permission::SettingsRead)?;
    let ctx = context(&state, &user, &place).await?;
    let mut all = state.settings.get_all(&user.actor, &ctx).await?;
    let items = state
        .settings
        .registry()
        .iter()
        .filter_map(|def| Some(SettingView::new(def, all.remove(def.key)?)))
        .collect();
    Ok(Json(SettingList { items }))
}

#[derive(Deserialize, IntoParams)]
pub struct PageQuery {
    /// `next_cursor` from the previous page.
    cursor: Option<String>,
    /// From 1 to 200. Defaults to the `api.default_page_size` setting.
    limit: Option<i64>,
}

/// The page size to use for a list request.
pub async fn page_limit(
    state: &AppState,
    user: &CurrentUser,
    requested: Option<i64>,
) -> Result<i64, ApiError> {
    match requested {
        Some(limit) if (1..=200).contains(&limit) => Ok(limit),
        Some(_) => Err(ApiError::invalid("limit must be from 1 to 200")),
        None => {
            let ctx = Context {
                user: Some(user.id),
                ..Default::default()
            };
            let size = state
                .settings
                .get(&user.actor, &ctx, keys::PAGE_SIZE)
                .await?;
            Ok(size.value.as_i64().expect("validated as an integer"))
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ChangeView {
    id: Uuid,
    key: String,
    scope: String,
    /// The profile or chat, for those scopes.
    scope_id: Option<Uuid>,
    /// Null if no value was stored at this scope.
    old_value: Option<Value>,
    /// Null if the stored value was removed.
    new_value: Option<Value>,
    actor_id: Option<Uuid>,
    undo_of: Option<Uuid>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<Change> for ChangeView {
    fn from(c: Change) -> Self {
        ChangeView {
            id: c.id,
            key: c.key,
            scope_id: (c.scope == "profile" || c.scope == "chat").then_some(c.scope_id),
            scope: c.scope,
            old_value: c.old_value,
            new_value: c.new_value,
            actor_id: c.actor_id,
            undo_of: c.undo_of,
            created_at: c.created_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ChangeList {
    items: Vec<ChangeView>,
    /// Null on the last page.
    next_cursor: Option<String>,
}

/// Your setting changes, newest first. Admins also see system changes.
#[utoipa::path(get, path = "/v1/setting-changes", operation_id = "list_setting_changes", tag = "settings", params(PageQuery), responses(
    (status = 200, body = ChangeList), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
pub async fn history(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(page): Query<PageQuery>,
) -> Result<Json<ChangeList>, ApiError> {
    user.require(Permission::SettingsRead)?;
    let before = page
        .cursor
        .map(|c| c.parse::<i64>())
        .transpose()
        .map_err(|_| ApiError::invalid("cursor is not valid"))?;
    let limit = page_limit(&state, &user, page.limit).await?;
    // One extra row shows whether another page exists.
    let mut rows = state
        .settings
        .history(&user.actor, before, limit + 1)
        .await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = rows.last().filter(|_| more).map(|c| c.seq.to_string());
    Ok(Json(ChangeList {
        items: rows.into_iter().map(Into::into).collect(),
        next_cursor,
    }))
}

#[derive(Deserialize, IntoParams)]
pub struct UndoQuery {
    /// Required if the setting needs confirmation.
    #[serde(default)]
    confirm: bool,
}

/// Undo a change, if it is still the latest one to that stored value.
#[utoipa::path(post, path = "/v1/setting-changes/{id}/undo", operation_id = "undo_setting_change", tag = "settings",
    params(("id" = Uuid, Path), UndoQuery), responses(
    (status = 200, body = WriteResult), (status = 401, body = ErrorBody),
    (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody)))]
pub async fn undo(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<UndoQuery>,
) -> Result<Json<WriteResult>, ApiError> {
    let applied = state.settings.undo(&user.actor, id, query.confirm).await?;
    Ok(Json(applied.into()))
}
