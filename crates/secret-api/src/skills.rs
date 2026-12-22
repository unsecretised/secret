//! Skills: instructions that the assistant loads when a task needs them.

use axum::extract::State;
use axum::http::StatusCode;
use secret_db::skills::Skill;
use secret_tools::NewSkill;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path};

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_skills))
        .routes(routes!(get_skill, save_skill, delete_skill))
}

#[derive(Serialize, ToSchema)]
pub struct SkillSummary {
    name: String,
    /// All that the assistant sees before it loads the skill.
    description: String,
    enabled: bool,
    /// Offered only in this profile, or everywhere if null.
    profile_id: Option<Uuid>,
    /// Who wrote the current text: `user` or `agent`.
    author: String,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

#[derive(Serialize, ToSchema)]
pub struct SkillView {
    #[serde(flatten)]
    summary: SkillSummary,
    instructions: String,
}

impl From<Skill> for SkillView {
    fn from(s: Skill) -> Self {
        SkillView {
            summary: SkillSummary {
                name: s.name,
                description: s.description,
                enabled: s.enabled,
                profile_id: s.profile_id,
                author: s.author,
                updated_at: s.updated_at,
            },
            instructions: s.body,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct SkillList {
    items: Vec<SkillSummary>,
}

/// Your skills.
#[utoipa::path(get, path = "/v1/skills", tag = "skills", responses(
    (status = 200, body = SkillList), (status = 401, body = ErrorBody)))]
async fn list_skills(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<SkillList>, ApiError> {
    let items = state.engine.skills(&user.actor).await?;
    let items = items.into_iter().map(|s| SkillView::from(s).summary);
    Ok(Json(SkillList {
        items: items.collect(),
    }))
}

/// One skill with its instructions.
#[utoipa::path(get, path = "/v1/skills/{name}", tag = "skills", params(("name" = String, Path)), responses(
    (status = 200, body = SkillView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_skill(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<Json<SkillView>, ApiError> {
    Ok(Json(state.engine.skill(&user.actor, &name).await?.into()))
}

fn yes() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillBody {
    /// When to use it, in up to 500 characters.
    description: String,
    /// Markdown, up to 19,000 characters.
    instructions: String,
    #[serde(default = "yes")]
    enabled: bool,
    /// Offer it only in this profile.
    profile_id: Option<Uuid>,
}

/// Create or replace a skill. The name has lowercase letters, digits, and hyphens.
#[utoipa::path(put, path = "/v1/skills/{name}", tag = "skills", params(("name" = String, Path)), responses(
    (status = 200, body = SkillView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn save_skill(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
    Json(body): Json<SkillBody>,
) -> Result<Json<SkillView>, ApiError> {
    let new = NewSkill {
        name,
        description: body.description,
        body: body.instructions,
        enabled: body.enabled,
        profile_id: body.profile_id,
        by_agent: false,
    };
    Ok(Json(
        state.engine.save_skill(&user.actor, new).await?.into(),
    ))
}

/// Delete a skill.
#[utoipa::path(delete, path = "/v1/skills/{name}", tag = "skills", params(("name" = String, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_skill(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_skill(&user.actor, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}
