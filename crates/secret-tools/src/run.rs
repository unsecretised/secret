//! Tools that run code, and look after what is running.

use std::collections::BTreeMap;

use secret_db::execution::Command;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::commands::{NewCommand, Place, SHOWN, one_line};
use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

/// Makes the user's Python environment on first use. The same in both places.
const START: &str = r#"set -e
if ! [ -x "$SECRET_VENV/bin/pip" ]; then python3 -m venv "$SECRET_VENV"; fi
if [ -s "$SECRET_FILES/packages.txt" ]; then
    "$SECRET_VENV/bin/python3" -m pip install --quiet --disable-pip-version-check -r "$SECRET_FILES/packages.txt"
fi
exec "$SECRET_VENV/bin/python3" "$SECRET_FILES/main.py"
"#;

/// Calls the function of a custom tool.
const CALL: &str = r#"import json, os, tool
with open(os.path.join(os.environ["SECRET_FILES"], "arguments.json"), encoding="utf-8") as f:
    arguments = json.load(f)
result = tool.run(**arguments)
if result is not None:
    print(result if isinstance(result, str) else json.dumps(result, ensure_ascii=False, default=str))
"#;

/// Whether code may run without asking, by default.
pub fn check_code(ctx: &ToolContext, what: &str) -> Check {
    match ctx.place {
        Place::Host => Check {
            default: Policy::Ask,
            always_ask: false,
            reason: format!("{what} runs on this machine, outside the sandbox."),
        },
        Place::Sandbox => Check {
            default: Policy::Allow,
            always_ask: false,
            reason: format!("{what} runs in your sandbox."),
        },
    }
}

pub fn tools() -> Vec<Tool> {
    let id = json!({ "type": "string", "format": "uuid" });
    let background = json!({ "type": "boolean", "description": "Do not wait for it. You are told when it ends, so do not check on it in a loop." });
    let seconds = json!({ "type": "integer", "minimum": 1, "maximum": 3600, "description": "Stop it after this long. Not for the background." });
    let directory = json!({ "type": "string", "minLength": 1, "description": "Where to run it. Leave out for your own folder, which keeps its files between commands." });
    let secrets = crate::secrets::property();
    vec![
        Tool {
            name: "run_command",
            description: "Run a shell command and return its output and exit code. It gets no input, so avoid interactive programs.",
            properties: json!({
                "command": { "type": "string", "minLength": 1, "maxLength": 100_000 },
                "background": background, "timeout_seconds": seconds, "directory": directory, "secrets": secrets,
            }),
            required: &["command"],
            uses_memory: false,
            runs_code: true,
            check: |ctx, _| check_code(ctx, "This command"),
            run: |ctx, args| Box::pin(run_command(ctx, args)),
        },
        Tool {
            name: "run_python",
            description: "Run Python code and return what it prints. `import secret` gives your other tools as functions, such as secret.search_memory(query=\"...\"), which return text.",
            properties: json!({
                "code": { "type": "string", "minLength": 1, "maxLength": 1_000_000 },
                "packages": { "type": "array", "items": { "type": "string", "pattern": "^[A-Za-z0-9][^\\s]*$", "maxLength": 200 }, "description": "Packages from PyPI to install first. They stay installed." },
                "background": background, "timeout_seconds": seconds, "directory": directory, "secrets": secrets,
            }),
            required: &["code"],
            uses_memory: false,
            runs_code: true,
            check: |ctx, _| check_code(ctx, "This code"),
            run: |ctx, args| Box::pin(run_python(ctx, args)),
        },
        Tool {
            name: "list_commands",
            description: "List this chat's recent commands and whether they are still running.",
            properties: json!({}),
            required: &[],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, _| Box::pin(list(ctx)),
        },
        Tool {
            name: "read_command",
            description: "Read the output of one of this chat's commands, also while it runs.",
            properties: json!({
                "id": id,
                "offset": { "type": "integer", "minimum": 0, "description": "Start at this byte." },
            }),
            required: &["id"],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(read(ctx, args)),
        },
        Tool {
            name: "stop_command",
            description: "Stop one of this chat's background commands.",
            properties: json!({ "id": id }),
            required: &["id"],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(stop(ctx, args)),
        },
    ]
}

#[derive(Deserialize)]
struct How {
    #[serde(default)]
    background: bool,
    timeout_seconds: Option<u64>,
    directory: Option<String>,
    #[serde(default)]
    secrets: Vec<String>,
}

async fn finish(ctx: &ToolContext, new: NewCommand) -> Result<String, ToolError> {
    let commands = ctx.tools.commands();
    let command = commands.run(ctx, new).await?;
    if command.background {
        return Ok(format!(
            "Started in the background with id {}. You will be told when it ends.",
            command.id
        ));
    }
    let text = commands.describe(&command).await;
    // A nonzero exit code is an answer too, not a failure of the tool.
    match command.state.as_str() {
        "ended" => Ok(text),
        _ => Err(ToolError::Said(text)),
    }
}

async fn run_command(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        command: String,
        #[serde(flatten)]
        how: How,
    }
    let Args { command, how } = arguments(args)?;
    let new = NewCommand {
        tool: "run_command".into(),
        shown: command.clone(),
        command,
        files: BTreeMap::new(),
        directory: how.directory,
        background: how.background,
        // Things for the background have a limit of their own.
        seconds: how.timeout_seconds.filter(|_| !how.background),
        env: Default::default(),
        talk: None,
        uses_tools: true,
        keep_newest: false,
        secrets: how.secrets,
    };
    finish(ctx, new).await
}

async fn run_python(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        code: String,
        #[serde(default)]
        packages: Vec<String>,
        #[serde(flatten)]
        how: How,
    }
    let Args {
        code,
        packages,
        how,
    } = arguments(args)?;
    let new = NewCommand {
        tool: "run_python".into(),
        shown: code.clone(),
        command: "/bin/sh \"$SECRET_FILES/start.sh\"".into(),
        files: BTreeMap::from([
            ("start.sh".into(), START.into()),
            ("packages.txt".into(), packages.join("\n")),
            ("main.py".into(), code),
        ]),
        directory: how.directory,
        background: how.background,
        // Things for the background have a limit of their own.
        seconds: how.timeout_seconds.filter(|_| !how.background),
        env: Default::default(),
        talk: None,
        uses_tools: true,
        keep_newest: false,
        secrets: how.secrets,
    };
    finish(ctx, new).await
}

/// Runs a tool that a user or the assistant wrote.
pub async fn run_custom(
    ctx: &ToolContext,
    name: &str,
    code: &str,
    secrets: &[String],
    args: &Value,
) -> Result<String, ToolError> {
    let new = NewCommand {
        tool: name.into(),
        shown: format!("{name} {args}"),
        command: "/bin/sh \"$SECRET_FILES/start.sh\"".into(),
        files: BTreeMap::from([
            ("start.sh".into(), START.into()),
            ("main.py".into(), CALL.into()),
            ("tool.py".into(), code.into()),
            ("arguments.json".into(), args.to_string()),
        ]),
        directory: None,
        background: false,
        seconds: None,
        env: Default::default(),
        talk: None,
        uses_tools: true,
        keep_newest: false,
        secrets: secrets.to_vec(),
    };
    finish(ctx, new).await
}

/// Runs a webhook's code, and returns what it prints or returns.
pub(crate) async fn run_handler(
    ctx: &ToolContext,
    name: &str,
    code: &str,
    args: &Value,
) -> Result<String, ToolError> {
    let new = NewCommand {
        tool: "webhook".into(),
        shown: format!("Webhook {name}"),
        command: "/bin/sh \"$SECRET_FILES/start.sh\"".into(),
        files: BTreeMap::from([
            ("start.sh".into(), START.into()),
            ("main.py".into(), CALL.into()),
            ("tool.py".into(), code.into()),
            ("arguments.json".into(), args.to_string()),
        ]),
        directory: None,
        background: false,
        seconds: None,
        env: Default::default(),
        talk: None,
        uses_tools: true,
        keep_newest: false,
        secrets: Vec::new(),
    };
    let commands = ctx.tools.commands();
    let done = commands.run(ctx, new).await?;
    if done.state != "ended" || done.exit_code != Some(0) {
        return Err(ToolError::Said(commands.describe(&done).await));
    }
    let output = commands.output(done.id, 0, SHOWN).await;
    let (text, _) = output.map_err(|e| ToolError::Internal(e.to_string()))?;
    Ok(text.trim().to_owned())
}

async fn list(ctx: &ToolContext) -> Result<String, ToolError> {
    let commands = ctx.tools.commands();
    let found = commands
        .list(&ctx.actor, Some(chat(ctx)?), None, None, 20)
        .await?;
    if found.is_empty() {
        return Ok("This chat has not run any commands.".into());
    }
    let lines: Vec<String> = found.iter().map(|c| one_line(c).to_string()).collect();
    Ok(lines.join("\n"))
}

fn chat(ctx: &ToolContext) -> Result<Uuid, ToolError> {
    ctx.chat_id
        .ok_or_else(|| ToolError::Said("There is no chat here.".into()))
}

/// Only commands of this chat, since others may belong to other profiles.
async fn find(ctx: &ToolContext, id: Uuid) -> Result<Command, ToolError> {
    let chat_id = chat(ctx)?;
    let found = ctx.tools.commands().get(&ctx.actor, id).await?;
    found
        .filter(|c| c.chat_id == Some(chat_id))
        .ok_or_else(|| ToolError::Said("This chat has no command with that id.".into()))
}

async fn read(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Uuid,
        #[serde(default)]
        offset: u64,
    }
    let args: Args = arguments(args)?;
    let command = find(ctx, args.id).await?;
    let page = ctx
        .tools
        .commands()
        .output(command.id, args.offset, SHOWN)
        .await;
    let (text, next) = page.map_err(|e| ToolError::Internal(e.to_string()))?;
    let more = match next {
        Some(next) => format!("\n[More from offset {next}.]"),
        None => String::new(),
    };
    Ok(format!("{}\n{text}{more}", one_line(&command)))
}

async fn stop(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Uuid,
    }
    let id = find(ctx, arguments::<Args>(args)?.id).await?.id;
    let command = ctx.tools.commands().stop(&ctx.actor, id).await?;
    let state = command.map_or_else(|| "gone".into(), |c| c.state);
    Ok(format!("The command is now: {state}"))
}
