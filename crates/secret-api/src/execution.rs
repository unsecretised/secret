//! Running code: approvals, rules for tools, commands, custom tools, and
//! the sandbox.

use axum::extract::State;
use axum::http::StatusCode;
use secret_core::Decision;
use secret_db::audit::{self, Entry};
use secret_db::begin;
use secret_db::execution::{Approval, Command, CustomTool, ToolPolicy};
use secret_db::questions::Question;
use secret_tools::{NewCustomTool, Policy, ask};
use secret_types::Permission;
use serde::{Deserialize, Serialize};
use serde_json::Value;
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

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_approvals))
        .routes(routes!(get_approval))
        .routes(routes!(approve_call))
        .routes(routes!(deny_call))
        .routes(routes!(list_questions))
        .routes(routes!(get_question))
        .routes(routes!(answer_question))
        .routes(routes!(dismiss_question))
        .routes(routes!(list_tool_policies))
        .routes(routes!(set_tool_policy, reset_tool_policy))
        .routes(routes!(list_commands))
        .routes(routes!(get_command))
        .routes(routes!(read_command_output))
        .routes(routes!(stop_command))
        .routes(routes!(list_custom_tools))
        .routes(routes!(
            get_custom_tool,
            save_custom_tool,
            change_custom_tool,
            delete_custom_tool
        ))
        .routes(routes!(list_custom_tool_versions))
        .routes(routes!(test_custom_tool))
        .routes(routes!(get_sandbox, reset_sandbox))
        .routes(routes!(erase_browser))
        .routes(routes!(list_audit_log))
}

fn missing(what: &str) -> ApiError {
    let message = format!("there is no such {what}");
    ApiError::new(StatusCode::NOT_FOUND, "not_found", message)
}

// ---- Approvals ----

#[derive(Serialize, ToSchema)]
pub struct ApprovalView {
    id: Uuid,
    chat_id: Uuid,
    run_id: Uuid,
    /// The tool call in the answer that waits for this.
    call_id: String,
    tool: String,
    /// JSON text, exactly as it will be used.
    arguments: String,
    /// Why it needs approval, such as that it runs outside the sandbox.
    reason: String,
    /// `pending`, `approved`, `denied`, or `cancelled`.
    state: String,
    note: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    decided_at: Option<OffsetDateTime>,
}

impl From<Approval> for ApprovalView {
    fn from(a: Approval) -> Self {
        ApprovalView {
            id: a.id,
            chat_id: a.chat_id,
            run_id: a.run_id,
            call_id: a.call_id,
            tool: a.tool,
            arguments: a.arguments,
            reason: a.reason,
            state: a.state,
            note: a.note,
            created_at: a.created_at,
            decided_at: a.decided_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ApprovalList {
    /// Oldest first.
    items: Vec<ApprovalView>,
}

/// Tool calls that wait for your decision.
#[utoipa::path(get, path = "/v1/approvals", tag = "approvals", responses(
    (status = 200, body = ApprovalList), (status = 401, body = ErrorBody)))]
async fn list_approvals(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<ApprovalList>, ApiError> {
    let items = state.engine.approvals(&user.actor).await?;
    Ok(Json(ApprovalList {
        items: items.into_iter().map(Into::into).collect(),
    }))
}

/// One tool call that needed a decision.
#[utoipa::path(get, path = "/v1/approvals/{id}", tag = "approvals", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ApprovalView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_approval(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<ApprovalView>, ApiError> {
    Ok(Json(state.engine.approval(&user.actor, id).await?.into()))
}

#[derive(Deserialize, ToSchema)]
pub struct ApproveBody {
    /// Do not ask about this tool again in this chat. Changes that affect
    /// security are asked about all the same.
    #[serde(default)]
    always: bool,
}

/// Allow a tool call. The chat goes on once all its calls are decided. API
/// tokens cannot do this, so that code cannot approve itself.
#[utoipa::path(post, path = "/v1/approvals/{id}/approve", tag = "approvals", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ApprovalView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 409, body = ErrorBody)))]
async fn approve_call(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<Uuid>,
    Json(body): Json<ApproveBody>,
) -> Result<Json<ApprovalView>, ApiError> {
    let decision = Decision {
        approve: true,
        note: None,
        always: body.always,
    };
    let decided = state.engine.decide(&user.actor, id, decision).await?;
    Ok(Json(decided.into()))
}

#[derive(Deserialize, ToSchema)]
pub struct DenyBody {
    /// Told to the assistant, such as what to do instead.
    note: Option<String>,
}

/// Refuse a tool call. The assistant is told, and goes on without it.
#[utoipa::path(post, path = "/v1/approvals/{id}/deny", tag = "approvals", params(("id" = Uuid, Path)), responses(
    (status = 200, body = ApprovalView), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn deny_call(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<Uuid>,
    Json(body): Json<DenyBody>,
) -> Result<Json<ApprovalView>, ApiError> {
    let decision = Decision {
        approve: false,
        note: body.note,
        always: false,
    };
    let decided = state.engine.decide(&user.actor, id, decision).await?;
    Ok(Json(decided.into()))
}

// ---- Questions ----

#[derive(Serialize, ToSchema)]
pub struct AskedView {
    question: String,
    /// `single`, `multiple`, or `open`.
    kind: String,
    options: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct AnswerView {
    /// Some of the options, word for word.
    #[serde(default)]
    choices: Vec<String>,
    /// For open questions, or to answer something other than the options.
    text: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct QuestionView {
    id: Uuid,
    chat_id: Uuid,
    run_id: Uuid,
    call_id: String,
    questions: Vec<AskedView>,
    /// In the order of the questions. Null until they are answered.
    answers: Option<Vec<AnswerView>>,
    /// `pending`, `answered`, `dismissed`, or `cancelled`.
    state: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    answered_at: Option<OffsetDateTime>,
}

impl From<Question> for QuestionView {
    fn from(q: Question) -> Self {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let asked = q.questions.as_array().into_iter().flatten();
        QuestionView {
            id: q.id,
            chat_id: q.chat_id,
            run_id: q.run_id,
            call_id: q.call_id,
            questions: asked
                .map(|a| AskedView {
                    question: text(&a["question"]),
                    kind: text(&a["kind"]),
                    options: a["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(text)
                        .collect(),
                })
                .collect(),
            answers: q.answers.and_then(|a| serde_json::from_value(a).ok()),
            state: q.state,
            created_at: q.created_at,
            answered_at: q.answered_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct QuestionList {
    /// Oldest first.
    items: Vec<QuestionView>,
}

/// Questions from the assistant that wait for your answer.
#[utoipa::path(get, path = "/v1/questions", tag = "questions", responses(
    (status = 200, body = QuestionList), (status = 401, body = ErrorBody)))]
async fn list_questions(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<QuestionList>, ApiError> {
    let items = state.engine.questions(&user.actor).await?;
    Ok(Json(QuestionList {
        items: items.into_iter().map(Into::into).collect(),
    }))
}

/// One set of questions.
#[utoipa::path(get, path = "/v1/questions/{id}", tag = "questions", params(("id" = Uuid, Path)), responses(
    (status = 200, body = QuestionView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_question(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<QuestionView>, ApiError> {
    Ok(Json(state.engine.question(&user.actor, id).await?.into()))
}

#[derive(Deserialize, ToSchema)]
pub struct AnswerBody {
    /// One for each question, in order.
    answers: Vec<AnswerView>,
}

/// Answer the assistant's questions. The chat then goes on.
#[utoipa::path(post, path = "/v1/questions/{id}/answer", tag = "questions", params(("id" = Uuid, Path)), responses(
    (status = 200, body = QuestionView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn answer_question(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(body): Json<AnswerBody>,
) -> Result<Json<QuestionView>, ApiError> {
    let answers = body.answers.into_iter().map(|a| ask::Answer {
        choices: a.choices,
        text: a.text,
    });
    let answers = Some(answers.collect());
    let done = state
        .engine
        .answer_question(&user.actor, id, answers)
        .await?;
    Ok(Json(done.into()))
}

/// Decline to answer. The assistant is told, and goes on without.
#[utoipa::path(post, path = "/v1/questions/{id}/dismiss", tag = "questions", params(("id" = Uuid, Path)), responses(
    (status = 200, body = QuestionView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody)))]
async fn dismiss_question(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<QuestionView>, ApiError> {
    let done = state.engine.answer_question(&user.actor, id, None).await?;
    Ok(Json(done.into()))
}

// ---- Rules for tools ----

#[derive(Deserialize, IntoParams)]
pub struct PlaceQuery {
    /// For chats with this profile.
    profile_id: Option<Uuid>,
    /// For this chat only.
    chat_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct ToolPolicyView {
    tool: String,
    /// `allow`, `ask`, or `deny`.
    policy: String,
    profile_id: Option<Uuid>,
    chat_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct ToolPolicyList {
    items: Vec<ToolPolicyView>,
    /// Every tool that a rule can be made for, besides custom ones.
    tools: Vec<String>,
}

/// Your rules for tools, and those of a profile or chat if given. The
/// stricter of yours and the profile's wins; a chat's can lift `ask`, but not
/// `deny`. Without a rule, code outside the sandbox and changes that affect
/// security or everyone are asked about, and the rest is allowed.
#[utoipa::path(get, path = "/v1/tool-policies", tag = "approvals", params(PlaceQuery), responses(
    (status = 200, body = ToolPolicyList), (status = 401, body = ErrorBody)))]
async fn list_tool_policies(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(place): Query<PlaceQuery>,
) -> Result<Json<ToolPolicyList>, ApiError> {
    let found = state
        .engine
        .tool_policies(&user.actor, place.profile_id, place.chat_id)
        .await?;
    let view = |p: ToolPolicy| ToolPolicyView {
        tool: p.tool,
        policy: p.policy,
        profile_id: p.profile_id,
        chat_id: p.chat_id,
    };
    let names = state.engine.tools().names();
    Ok(Json(ToolPolicyList {
        items: found.into_iter().map(view).collect(),
        tools: names.into_iter().map(str::to_owned).collect(),
    }))
}

#[derive(Deserialize, ToSchema)]
pub struct ToolPolicyBody {
    /// `allow`, `ask`, or `deny`. Changes that affect security are asked about
    /// even with `allow`.
    policy: String,
    /// Must be true for `allow`.
    #[serde(default)]
    confirm: bool,
}

/// Make a rule for a tool: for yourself, or for one profile or chat. API
/// tokens cannot do this.
#[utoipa::path(put, path = "/v1/tool-policies/{name}", tag = "approvals",
    params(("name" = String, Path), PlaceQuery), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 409, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn set_tool_policy(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(name): Path<String>,
    Query(place): Query<PlaceQuery>,
    Json(body): Json<ToolPolicyBody>,
) -> Result<StatusCode, ApiError> {
    let policy = Policy::parse(&body.policy)
        .ok_or_else(|| ApiError::invalid("policy must be one of: allow, ask, deny"))?;
    if policy == Policy::Allow && !body.confirm {
        let message = "the tool will be used without asking you, so this must be confirmed";
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "confirmation_required",
            message,
        ));
    }
    state
        .engine
        .set_tool_policy(
            &user.actor,
            place.profile_id,
            place.chat_id,
            &name,
            Some(policy),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove a rule. API tokens cannot do this.
#[utoipa::path(delete, path = "/v1/tool-policies/{name}", tag = "approvals",
    params(("name" = String, Path), PlaceQuery), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn reset_tool_policy(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(name): Path<String>,
    Query(place): Query<PlaceQuery>,
) -> Result<StatusCode, ApiError> {
    state
        .engine
        .set_tool_policy(&user.actor, place.profile_id, place.chat_id, &name, None)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Commands ----

#[derive(Serialize, ToSchema)]
pub struct CommandView {
    id: Uuid,
    /// Null if the chat was deleted, or if a tool was tried without one.
    chat_id: Option<Uuid>,
    tool: String,
    /// The shell command, the Python code, or a custom tool's arguments.
    command: String,
    /// `host` or `sandbox`.
    place: String,
    background: bool,
    /// `running`, `ended`, `stopped`, `timed_out`, `failed` (it could not be
    /// run), or `interrupted` (the server stopped).
    state: String,
    exit_code: Option<i32>,
    signal: Option<i32>,
    error: Option<String>,
    /// Known once it has ended.
    output_bytes: i64,
    /// There was more output than was saved.
    output_cut: bool,
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    finished_at: Option<OffsetDateTime>,
}

impl From<Command> for CommandView {
    fn from(c: Command) -> Self {
        CommandView {
            id: c.id,
            chat_id: c.chat_id,
            tool: c.tool,
            command: c.command,
            place: c.place,
            background: c.background,
            state: c.state,
            exit_code: c.exit_code,
            signal: c.signal,
            error: c.error,
            output_bytes: c.output_bytes,
            output_cut: c.output_cut,
            started_at: c.started_at,
            finished_at: c.finished_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct CommandList {
    /// Newest first.
    items: Vec<CommandView>,
    next_cursor: Option<Uuid>,
}

#[derive(Deserialize, IntoParams)]
pub struct CommandsQuery {
    chat_id: Option<Uuid>,
    /// True for only those running, false for only those that have ended.
    running: Option<bool>,
    /// `next_cursor` of the previous page.
    cursor: Option<Uuid>,
    limit: Option<i64>,
}

/// Commands and code that the assistant has run for you.
#[utoipa::path(get, path = "/v1/commands", tag = "commands", params(CommandsQuery), responses(
    (status = 200, body = CommandList), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn list_commands(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<CommandsQuery>,
) -> Result<Json<CommandList>, ApiError> {
    let limit = page_limit(&state, &user, query.limit).await?;
    let commands = state.engine.commands();
    let found = commands.list(
        &user.actor,
        query.chat_id,
        query.running,
        query.cursor,
        limit + 1,
    );
    let mut found = found.await?;
    let more = found.len() > limit as usize;
    found.truncate(limit as usize);
    Ok(Json(CommandList {
        next_cursor: found.last().filter(|_| more).map(|c| c.id),
        items: found.into_iter().map(Into::into).collect(),
    }))
}

/// One command.
#[utoipa::path(get, path = "/v1/commands/{id}", tag = "commands", params(("id" = Uuid, Path)), responses(
    (status = 200, body = CommandView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_command(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<CommandView>, ApiError> {
    let found = state.engine.commands().get(&user.actor, id).await?;
    Ok(Json(found.ok_or_else(|| missing("command"))?.into()))
}

#[derive(Deserialize, IntoParams)]
pub struct OutputQuery {
    /// Start at this byte.
    #[serde(default)]
    offset: u64,
}

#[derive(Serialize, ToSchema)]
pub struct CommandOutput {
    /// Bytes that are not text are replaced.
    text: String,
    /// Where the next part starts. Null at the end of what there is so far.
    next_offset: Option<u64>,
}

/// What a command has printed, up to 100,000 bytes at a time. Works while it
/// is running.
#[utoipa::path(get, path = "/v1/commands/{id}/output", tag = "commands",
    params(("id" = Uuid, Path), OutputQuery), responses(
    (status = 200, body = CommandOutput), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn read_command_output(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<OutputQuery>,
) -> Result<Json<CommandOutput>, ApiError> {
    let commands = state.engine.commands();
    let found = commands.get(&user.actor, id).await?;
    let id = found.ok_or_else(|| missing("command"))?.id;
    let (text, next_offset) =
        commands
            .output(id, query.offset, 100_000)
            .await
            .map_err(|error| {
                tracing::error!(%error, "could not read a command's output");
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "The output could not be read. Details are in the server log.",
                )
            })?;
    Ok(Json(CommandOutput { text, next_offset }))
}

/// Stop a command. Harmless if it has already ended.
#[utoipa::path(post, path = "/v1/commands/{id}/stop", tag = "commands", params(("id" = Uuid, Path)), responses(
    (status = 200, body = CommandView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn stop_command(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<Json<CommandView>, ApiError> {
    let found = state.engine.commands().stop(&user.actor, id).await?;
    Ok(Json(found.ok_or_else(|| missing("command"))?.into()))
}

// ---- Custom tools ----

#[derive(Serialize, ToSchema)]
pub struct CustomToolView {
    name: String,
    /// Null if it is offered in every chat.
    profile_id: Option<Uuid>,
    enabled: bool,
    version: i32,
    description: String,
    /// JSON Schema of the arguments.
    #[schema(value_type = Object)]
    parameters: Value,
    code: String,
    /// Names of the secrets it is given.
    secrets: Vec<String>,
    /// Who wrote this version: `user` or `agent`.
    author: String,
    /// When this version was saved.
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<CustomTool> for CustomToolView {
    fn from(t: CustomTool) -> Self {
        CustomToolView {
            name: t.name,
            profile_id: t.profile_id,
            enabled: t.enabled,
            version: t.version,
            description: t.description,
            parameters: t.parameters,
            code: t.code,
            secrets: t.secrets,
            author: t.author,
            created_at: t.created_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct CustomToolList {
    items: Vec<CustomToolView>,
}

/// Your custom tools, made by you or the assistant.
#[utoipa::path(get, path = "/v1/custom-tools", tag = "custom tools", responses(
    (status = 200, body = CustomToolList), (status = 401, body = ErrorBody)))]
async fn list_custom_tools(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<CustomToolList>, ApiError> {
    let found = state.engine.custom_tools(&user.actor).await?;
    Ok(Json(CustomToolList {
        items: found.into_iter().map(Into::into).collect(),
    }))
}

/// The version of a custom tool that is in use.
#[utoipa::path(get, path = "/v1/custom-tools/{name}", tag = "custom tools", params(("name" = String, Path)), responses(
    (status = 200, body = CustomToolView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn get_custom_tool(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<Json<CustomToolView>, ApiError> {
    Ok(Json(
        state.engine.custom_tool(&user.actor, &name).await?.into(),
    ))
}

/// Every version of a custom tool, newest first.
#[utoipa::path(get, path = "/v1/custom-tools/{name}/versions", tag = "custom tools",
    params(("name" = String, Path)), responses(
    (status = 200, body = CustomToolList), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn list_custom_tool_versions(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<Json<CustomToolList>, ApiError> {
    let found = state
        .engine
        .custom_tool_versions(&user.actor, &name)
        .await?;
    Ok(Json(CustomToolList {
        items: found.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Deserialize, ToSchema)]
pub struct SaveToolBody {
    description: String,
    /// JSON Schema of the arguments, with `"type": "object"`.
    #[schema(value_type = Object)]
    parameters: Value,
    /// Python that defines `run`, which gets the arguments by name.
    code: String,
    /// Names of your secrets that it is given as environment variables.
    #[serde(default)]
    secrets: Vec<String>,
    /// Offer it only in this profile. Cannot be changed later.
    profile_id: Option<Uuid>,
}

/// Save a custom tool. If the name exists, this adds a version and uses it;
/// rules that allowed the old one are dropped.
#[utoipa::path(put, path = "/v1/custom-tools/{name}", tag = "custom tools", params(("name" = String, Path)), responses(
    (status = 200, body = CustomToolView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn save_custom_tool(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
    Json(body): Json<SaveToolBody>,
) -> Result<Json<CustomToolView>, ApiError> {
    let new = NewCustomTool {
        name,
        description: body.description,
        parameters: body.parameters,
        code: body.code,
        secrets: body.secrets,
        profile_id: body.profile_id,
        by_agent: false,
    };
    Ok(Json(
        state
            .engine
            .save_custom_tool(&user.actor, new)
            .await?
            .into(),
    ))
}

#[derive(Deserialize, ToSchema)]
pub struct ChangeToolBody {
    enabled: Option<bool>,
    /// Go to this version, older or newer.
    version: Option<i32>,
}

/// Turn a custom tool on or off, or use another version of it.
#[utoipa::path(patch, path = "/v1/custom-tools/{name}", tag = "custom tools", params(("name" = String, Path)), responses(
    (status = 200, body = CustomToolView), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn change_custom_tool(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
    Json(body): Json<ChangeToolBody>,
) -> Result<Json<CustomToolView>, ApiError> {
    let changed = state
        .engine
        .change_custom_tool(&user.actor, &name, body.enabled, body.version)
        .await?;
    Ok(Json(changed.into()))
}

/// Delete a custom tool and all its versions.
#[utoipa::path(delete, path = "/v1/custom-tools/{name}", tag = "custom tools", params(("name" = String, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_custom_tool(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_custom_tool(&user.actor, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, ToSchema)]
pub struct TestToolBody {
    #[schema(value_type = Object)]
    arguments: Value,
}

#[derive(Serialize, ToSchema)]
pub struct TestResult {
    /// Whether it ran to its end. See the exit code in the output too.
    ok: bool,
    output: String,
}

/// Run a custom tool once, where your chats would run it. Works while it is
/// turned off. API tokens cannot do this.
#[utoipa::path(post, path = "/v1/custom-tools/{name}/test", tag = "custom tools", params(("name" = String, Path)), responses(
    (status = 200, body = TestResult), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 404, body = ErrorBody)))]
async fn test_custom_tool(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(name): Path<String>,
    Json(body): Json<TestToolBody>,
) -> Result<Json<TestResult>, ApiError> {
    let outcome = state
        .engine
        .test_custom_tool(&user.actor, &name, &body.arguments)
        .await?;
    Ok(Json(TestResult {
        ok: outcome.ok,
        output: outcome.content,
    }))
}

// ---- Sandbox ----

#[derive(Serialize, ToSchema)]
pub struct SandboxView {
    /// It starts when needed and rests when idle.
    running: bool,
    /// Commands running in it.
    commands: usize,
}

/// Your sandbox.
#[utoipa::path(get, path = "/v1/sandbox", tag = "commands", responses(
    (status = 200, body = SandboxView), (status = 401, body = ErrorBody)))]
async fn get_sandbox(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<SandboxView>, ApiError> {
    let sandbox = state.engine.commands().sandbox(user.id).await;
    Ok(Json(SandboxView {
        running: sandbox.running,
        commands: sandbox.jobs,
    }))
}

#[derive(Deserialize, IntoParams)]
pub struct ResetQuery {
    /// Also delete every file in it, including installed packages.
    #[serde(default)]
    erase: bool,
    /// Must be true with `erase`.
    #[serde(default)]
    confirm: bool,
}

/// Stop your sandbox and everything in it. It starts again when needed.
#[utoipa::path(delete, path = "/v1/sandbox", tag = "commands", params(ResetQuery), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 409, body = ErrorBody), (status = 503, body = ErrorBody)))]
async fn reset_sandbox(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ResetQuery>,
) -> Result<StatusCode, ApiError> {
    if query.erase && !query.confirm {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "confirmation_required",
            "this deletes every file in your sandbox, so it must be confirmed",
        ));
    }
    let done = state.engine.commands().reset_sandbox(user.id, query.erase);
    done.await.map_err(secret_core::CoreError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Close your browser and delete its cookies, history, and everything else in
/// it. You are signed out of every site.
#[utoipa::path(delete, path = "/v1/browser", tag = "commands", responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn erase_browser(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<StatusCode, ApiError> {
    state.engine.erase_browser(&user.actor).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Audit log ----

#[derive(Serialize, ToSchema)]
pub struct AuditEntryView {
    id: Uuid,
    /// Null for the server and the command line.
    actor_id: Option<Uuid>,
    /// Such as `host.execute`, `approval.approve`, or `setting.change`.
    action: String,
    target: String,
    #[schema(value_type = Object)]
    detail: Value,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

#[derive(Serialize, ToSchema)]
pub struct AuditLog {
    /// Newest first.
    items: Vec<AuditEntryView>,
    next_cursor: Option<i64>,
}

#[derive(Deserialize, IntoParams)]
pub struct AuditQuery {
    /// Only this action, or those that start with it and a dot.
    action: Option<String>,
    actor_id: Option<Uuid>,
    /// `next_cursor` of the previous page.
    cursor: Option<i64>,
    limit: Option<i64>,
}

/// What has been done to and by Secret: commands on this machine, approvals,
/// and changes to settings and accounts. Needs `system.configure`.
#[utoipa::path(get, path = "/v1/audit-log", tag = "server", params(AuditQuery), responses(
    (status = 200, body = AuditLog), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
    (status = 422, body = ErrorBody)))]
async fn list_audit_log(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<AuditQuery>,
) -> Result<Json<AuditLog>, ApiError> {
    if !user.actor.can(Permission::SystemConfigure) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "this needs the system.configure permission",
        ));
    }
    let limit = page_limit(&state, &user, query.limit).await?;
    let mut tx = begin(&state.db, &user.actor).await?;
    let action = query.action.as_deref();
    let mut found = audit::list(&mut tx, action, query.actor_id, query.cursor, limit + 1).await?;
    let more = found.len() > limit as usize;
    found.truncate(limit as usize);
    let view = |e: Entry| AuditEntryView {
        id: e.id,
        actor_id: e.actor_id,
        action: e.action,
        target: e.target,
        detail: e.detail,
        created_at: e.created_at,
    };
    Ok(Json(AuditLog {
        next_cursor: found.last().filter(|_| more).map(|e| e.seq),
        items: found.into_iter().map(view).collect(),
    }))
}
