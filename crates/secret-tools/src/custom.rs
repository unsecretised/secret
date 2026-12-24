//! Tools written in Python by the user or the assistant.

use jsonschema::Validator;
use secret_db::execution::{self as store, CustomTool};
use secret_db::{DbError, PgPool, audit, begin};
use secret_types::Actor;
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Check, Tool, ToolContext, ToolError, Toolbox, arguments, secrets};

/// Each one takes room in every prompt.
const MAX_TOOLS: usize = 50;

pub struct NewCustomTool {
    pub name: String,
    pub description: String,
    /// JSON Schema of an object.
    pub parameters: Value,
    /// Defines `run`, which gets the arguments by name.
    pub code: String,
    /// Names of the user's secrets that it is given.
    pub secrets: Vec<String>,
    /// `None` offers it in every chat.
    pub profile_id: Option<Uuid>,
    pub by_agent: bool,
}

/// Makes sure that nothing is fetched to check arguments.
pub fn validator(parameters: &Value) -> Result<Validator, ToolError> {
    if parameters["type"] != json!("object") {
        let message = "parameters must be a JSON Schema with \"type\": \"object\"";
        return Err(ToolError::Said(message.into()));
    }
    jsonschema::validator_for(parameters)
        .map_err(|e| ToolError::Said(format!("parameters are not a valid JSON Schema: {e}")))
}

pub async fn save(
    pool: &PgPool,
    toolbox: &Toolbox,
    actor: &Actor,
    new: NewCustomTool,
) -> Result<CustomTool, ToolError> {
    let said = |text: &str| Err(ToolError::Said(text.into()));
    let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    if !new.name.starts_with(|c: char| c.is_ascii_lowercase())
        || new.name.len() > 64
        || !new.name.bytes().all(valid)
    {
        return said(
            "name must be 1 to 64 lowercase letters, digits, and underscores, starting with a letter",
        );
    }
    if new.name.contains("__") {
        return said("two underscores in a row are for tools of MCP servers");
    }
    if toolbox.names().contains(&new.name.as_str()) {
        return said("this name belongs to a built-in tool");
    }
    if new.description.trim().is_empty() || new.description.chars().count() > 2000 {
        return said("description must be 1 to 2000 characters");
    }
    if new.code.len() > 200_000 || new.code.contains('\0') || !new.code.contains("def run(") {
        return said("code must define a function named run, in at most 200,000 characters");
    }
    validator(&new.parameters)?;
    if new.secrets.len() > secrets::MAX_USED {
        return said("a tool can use at most 20 secrets");
    }
    for name in &new.secrets {
        secrets::check_name(name)?;
    }

    let user_id = actor.user_id.expect("custom tools belong to users");
    let mut tool = CustomTool {
        id: Uuid::now_v7(),
        user_id,
        profile_id: new.profile_id,
        name: new.name,
        enabled: true,
        version: 1,
        description: new.description,
        parameters: new.parameters,
        code: new.code,
        secrets: new.secrets,
        author: if new.by_agent { "agent" } else { "user" }.into(),
        created_at: OffsetDateTime::now_utc(),
    };
    let mut tx = begin(pool, actor).await?;
    let all = store::custom_tools(&mut tx, user_id).await?;
    match all.iter().find(|t| t.name == tool.name) {
        // Nor does it say more, since that profile is private to this one.
        Some(old) if old.profile_id != tool.profile_id => {
            return said("this name is taken by a tool with another scope");
        }
        None if all.len() >= MAX_TOOLS => {
            return said("there are too many custom tools; delete some first");
        }
        _ => {}
    }
    tool.version = store::save_custom_tool(&mut tx, &tool).await?;
    let detail = json!({ "version": tool.version, "author": tool.author });
    audit::record(&mut tx, actor, "tool.save", &tool.name, detail).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(tool)
}

pub fn tools() -> Vec<Tool> {
    let name = json!({ "type": "string", "minLength": 1, "maxLength": 64 });
    vec![
        Tool {
            name: "create_tool",
            description: "Save Python code as a tool that you can use from then on, or replace one with a new version. For things that will be needed again. Try it afterwards.",
            properties: json!({
                "name": { "type": "string", "description": "Lowercase letters, digits, and underscores." },
                "description": { "type": "string", "description": "What it does and when to use it." },
                "parameters": { "type": "object", "description": "JSON Schema of the arguments: {\"type\": \"object\", \"properties\": {...}, \"required\": [...]}" },
                "code": { "type": "string", "description": "Must define run(...), which gets the arguments by name and returns the answer. Works like run_python." },
                "secrets": secrets::property(),
                "everywhere": { "type": "boolean", "description": "Offer it in all profiles, not only this one." },
            }),
            required: &["name", "description", "parameters", "code"],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(create(ctx, args)),
        },
        Tool {
            name: "read_tool",
            description: "Read the code and description of a tool made with create_tool, before changing it. Without a name, lists them all.",
            properties: json!({ "name": name }),
            required: &[],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(read(ctx, args)),
        },
        Tool {
            name: "change_tool",
            description: "Turn a tool made with create_tool on or off, or go back to an earlier version.",
            properties: json!({
                "name": name, "enabled": { "type": "boolean" }, "version": { "type": "integer", "minimum": 1 },
            }),
            required: &["name"],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(change(ctx, args)),
        },
    ]
}

/// Whether a chat in the profile `profile_id` may see it.
pub fn is_visible(tool: &CustomTool, profile_id: Option<Uuid>) -> bool {
    tool.profile_id.is_none() || tool.profile_id == profile_id
}

async fn find(ctx: &ToolContext, name: &str) -> Result<CustomTool, ToolError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let found = store::custom_tool(&mut tx, user_id, name).await?;
    found
        .filter(|t| is_visible(t, ctx.profile_id))
        .ok_or_else(|| ToolError::Said(format!("There is no custom tool named {name}.")))
}

async fn create(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        name: String,
        description: String,
        parameters: Value,
        code: String,
        #[serde(default)]
        secrets: Vec<String>,
        #[serde(default)]
        everywhere: bool,
    }
    let args: Args = arguments(args)?;
    // A new version stays where the tool is.
    let profile_id = match find(ctx, &args.name).await {
        Ok(old) => old.profile_id,
        Err(ToolError::Said(_)) => ctx.profile_id.filter(|_| !args.everywhere),
        Err(error) => return Err(error),
    };
    let new = NewCustomTool {
        name: args.name,
        description: args.description,
        parameters: args.parameters,
        code: args.code,
        secrets: args.secrets,
        profile_id,
        by_agent: true,
    };
    let tool = save(&ctx.pool, &ctx.tools, &ctx.actor, new).await?;
    Ok(format!(
        "Saved {} as version {}. You can use it now.",
        tool.name, tool.version
    ))
}

async fn read(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        name: Option<String>,
    }
    if let Some(name) = arguments::<Args>(args)?.name {
        let t = find(ctx, &name).await?;
        let about = json!({
            "name": t.name, "version": t.version, "enabled": t.enabled,
            "description": t.description, "parameters": t.parameters, "secrets": t.secrets,
        });
        return Ok(format!("{about}\n\n{}", t.code));
    }
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let all = store::custom_tools(&mut tx, user_id).await?;
    let lines = all
        .iter()
        .filter(|t| is_visible(t, ctx.profile_id))
        .map(|t| json!({ "name": t.name, "version": t.version, "enabled": t.enabled }).to_string());
    let lines: Vec<String> = lines.collect();
    Ok(if lines.is_empty() {
        "There are no custom tools yet.".into()
    } else {
        lines.join("\n")
    })
}

async fn change(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        name: String,
        enabled: Option<bool>,
        version: Option<i32>,
    }
    let args: Args = arguments(args)?;
    let tool = find(ctx, &args.name).await?;
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let done = store::change_custom_tool(
        &mut tx,
        tool.user_id,
        &args.name,
        args.enabled,
        args.version,
    )
    .await?;
    if !done {
        return Err(ToolError::Said("It has no such version.".into()));
    }
    tx.commit().await.map_err(DbError::from)?;
    Ok("Changed.".into())
}
