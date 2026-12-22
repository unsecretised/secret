//! Files that the user can download.

use secret_db::artifacts::Artifact;
use secret_files::{Author, FileError, Received, Target, View};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::commands::Place;
use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

impl From<FileError> for ToolError {
    fn from(error: FileError) -> Self {
        match error {
            FileError::Db(_) | FileError::Settings(_) | FileError::Io(_) => {
                ToolError::Internal(error.to_string())
            }
            other => ToolError::Said(format!("Not done: {other}.")),
        }
    }
}

pub fn view(ctx: &ToolContext) -> View {
    View {
        profile_id: ctx.space.profile_id,
        global: ctx.space.global,
    }
}

/// Moving files to and from this machine, outside of the user's own folder,
/// is like running a command there.
fn check_path(ctx: &ToolContext, args: &Value) -> Check {
    let mut check = Check::free(ctx, args);
    if let (Place::Host, Some(path)) = (ctx.place, args["path"].as_str())
        && !ctx.tools.commands().is_own_path(ctx, path)
    {
        check.default = Policy::Ask;
        check.reason = "This path is on this machine, outside your Secret folder.".into();
    }
    check
}

fn check_delete(ctx: &ToolContext, args: &Value) -> Check {
    Check {
        default: Policy::Ask,
        reason: "This deletes the file with all its versions.".into(),
        ..Check::free(ctx, args)
    }
}

pub fn tools() -> Vec<Tool> {
    let id = json!({ "type": "string", "format": "uuid", "description": "The artifact's id." });
    let content = json!({ "type": "string", "maxLength": 5_000_000, "description": "The whole text of the file. Give this or path." });
    let path = json!({ "type": "string", "minLength": 1, "maxLength": 1000, "description": "A file that your commands made. Give this or content." });
    let tool = |name, description, properties, required, check, run| Tool {
        name,
        description,
        properties,
        required,
        uses_memory: false,
        runs_code: false,
        check,
        run,
    };
    vec![
        tool(
            "list_artifacts",
            "List the user's artifacts, newest first. Artifacts are files that you or the user made and that the user can download.",
            json!({ "name": { "type": "string", "description": "Only those with this in their name." } }),
            &[],
            Check::free,
            |ctx, args| Box::pin(list(ctx, args)),
        ),
        tool(
            "create_artifact",
            "Give the user a file to download, from text or from a file that your commands made.",
            json!({ "name": { "type": "string", "description": "With its extension, such as report.md." }, "content": content, "path": path }),
            &["name"],
            check_path,
            |ctx, args| Box::pin(create(ctx, args)),
        ),
        tool(
            "update_artifact",
            "Replace the contents of an artifact, rename it, or both. Older versions are kept.",
            json!({ "id": id, "name": { "type": "string" }, "content": content, "path": path }),
            &["id"],
            check_path,
            |ctx, args| Box::pin(update(ctx, args)),
        ),
        tool(
            "copy_artifact",
            "Copy an artifact to where your commands run, so that they can use it.",
            json!({
                "id": id, "version": { "type": "integer", "minimum": 1, "description": "Leave out for the latest." },
                "path": { "type": "string", "minLength": 1, "maxLength": 1000, "description": "Where to put it. Replaces what is there. Leave out for its own name in your folder." },
            }),
            &["id"],
            check_path,
            |ctx, args| Box::pin(copy(ctx, args)),
        ),
        tool(
            "delete_artifact",
            "Delete an artifact with all its versions. This cannot be undone.",
            json!({ "id": id }),
            &["id"],
            check_delete,
            |ctx, args| Box::pin(delete(ctx, args)),
        ),
    ]
}

/// For the model.
pub fn describe(a: &Artifact) -> String {
    json!({
        "id": a.id, "name": a.name, "type": a.media_type, "version": a.version,
        "bytes": a.size_bytes, "changed": a.updated_at.date().to_string(),
    })
    .to_string()
}

#[derive(Deserialize)]
struct Contents {
    content: Option<String>,
    path: Option<String>,
}

impl Contents {
    async fn receive(self, ctx: &ToolContext) -> Result<Option<Received>, ToolError> {
        let files = ctx.tools.files();
        match (self.content, self.path) {
            (Some(_), Some(_)) => Err(ToolError::Said("Give content or path, not both.".into())),
            (Some(text), None) => Ok(Some(
                files.receive_bytes(&ctx.actor, text.as_bytes()).await?,
            )),
            (None, Some(path)) => Ok(Some(ctx.tools.commands().take_file(ctx, &path).await?)),
            (None, None) => Ok(None),
        }
    }
}

async fn list(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    let name = args["name"].as_str();
    let files = ctx.tools.files();
    let found = files
        .list(&ctx.actor, Some(view(ctx)), name, None, 50)
        .await?;
    if found.is_empty() {
        return Ok("There are no such artifacts.".into());
    }
    let lines: Vec<String> = found.iter().map(describe).collect();
    Ok(lines.join("\n"))
}

async fn create(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        name: String,
        #[serde(flatten)]
        contents: Contents,
    }
    let args: Args = arguments(args)?;
    let name = secret_files::check_name(&args.name)?;
    let Some(contents) = args.contents.receive(ctx).await? else {
        return Err(ToolError::Said("Give content or path.".into()));
    };
    let target = Target::New {
        name,
        profile_id: ctx.profile_id,
        chat_id: ctx.chat_id,
    };
    let files = ctx.tools.files();
    let made = files
        .save(&ctx.actor, target, contents, Author::Assistant)
        .await?;
    Ok(format!("Created {}", describe(&made)))
}

async fn update(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Uuid,
        name: Option<String>,
        #[serde(flatten)]
        contents: Contents,
    }
    let args: Args = arguments(args)?;
    let files = ctx.tools.files();
    let mut artifact = files.get(&ctx.actor, Some(view(ctx)), args.id).await?;
    let contents = args.contents.receive(ctx).await?;
    if contents.is_none() && args.name.is_none() {
        return Err(ToolError::Said("Give content, path, or name.".into()));
    }
    if let Some(name) = &args.name {
        artifact = files.rename(&ctx.actor, artifact.id, name).await?;
    }
    if let Some(contents) = contents {
        let target = Target::Existing(artifact.id);
        artifact = files
            .save(&ctx.actor, target, contents, Author::Assistant)
            .await?;
    }
    Ok(format!("Changed {}", describe(&artifact)))
}

async fn copy(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Uuid,
        version: Option<i32>,
        path: Option<String>,
    }
    let args: Args = arguments(args)?;
    let files = ctx.tools.files();
    let artifact = files.get(&ctx.actor, Some(view(ctx)), args.id).await?;
    let from = files.path(&ctx.actor, &artifact, args.version).await?;
    let to = args.path.unwrap_or_else(|| artifact.name.clone());
    let commands = ctx.tools.commands();
    let placed = commands.put_file(ctx, &from, &to).await?;
    Ok(format!("Copied to {placed}"))
}

async fn delete(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Uuid,
    }
    let id = arguments::<Args>(args)?.id;
    let files = ctx.tools.files();
    let artifact = files.get(&ctx.actor, Some(view(ctx)), id).await?;
    files.delete(&ctx.actor, id).await?;
    Ok(format!("Deleted {}", artifact.name))
}
