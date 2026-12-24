//! Work handed to Claude Code, which does it in a folder of its own on this
//! machine.

use std::collections::BTreeMap;

use secret_settings::keys;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::commands::{NewCommand, internal, make_folder};
use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

pub const PROGRAM: &str = "claude";
pub(crate) const NAME: &str = "claude_code";

/// Without the variables of the login shell, which may hold passwords. Git
/// cannot read the user's own configuration in there, and Claude Code cannot
/// make a repository itself.
const START: &str = r#"[ -d .git ] || GIT_CONFIG_GLOBAL=/dev/null git init -q -b main
exec /usr/bin/env -i HOME="$HOME" USER="$USER" LOGNAME="$LOGNAME" TMPDIR="$TMPDIR" LANG="$LANG" PATH="$PATH" \
    GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 \
    GIT_AUTHOR_NAME="Claude Code" GIT_AUTHOR_EMAIL=noreply@anthropic.com \
    GIT_COMMITTER_NAME="Claude Code" GIT_COMMITTER_EMAIL=noreply@anthropic.com \
    "$CLAUDE_PROGRAM" -p --restricted --strict-mcp-config --tools "Bash,Read,Edit,Write,Glob,Grep" \
    --settings "$SECRET_FILES/settings.json" --permission-mode acceptEdits --permission-prompts none \
    --output-format text "$CLAUDE_SESSION" "$CLAUDE_SESSION_ID" < "$SECRET_FILES/task.md"
"#;

pub(crate) fn tools() -> Vec<Tool> {
    vec![Tool {
        name: NAME,
        description: "Hand a larger piece of programming to Claude Code, such as building a service. It works in the background, in a folder of its own with a Git repository, and cannot see this chat, so describe all it needs to know. You are told when it is done. Give `session` to go on with earlier work.",
        properties: json!({
            "task": { "type": "string", "minLength": 1, "maxLength": 100_000 },
            "session": { "type": "string", "format": "uuid", "description": "From an earlier call." },
        }),
        required: &["task"],
        uses_memory: false,
        runs_code: true,
        check: |_, _| {
            Check {
            default: Policy::Ask,
            always_ask: true,
            reason: "Claude Code would work on this on Secret's own machine, with the Claude account that is signed in there, and use up some of its limits. Its commands can only write to its own folder.".into(),
        }
        },
        run: |ctx, args| Box::pin(delegate(ctx, args)),
    }]
}

async fn delegate(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        task: String,
        session: Option<Uuid>,
    }
    let args: Args = arguments(args)?;
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let program = ctx.tools.programs().find(PROGRAM);
    let program = program.ok_or_else(|| ToolError::Said("Claude Code is not installed".into()))?;
    let commands = ctx.tools.commands();
    let session = args.session.unwrap_or_else(Uuid::new_v4);
    let name = format!("claude/{session}");
    let folder = commands.host_path(user_id, Some(&name));
    match args.session {
        Some(_) if !folder.is_dir() => {
            return Err(ToolError::Said("There is no such session.".into()));
        }
        Some(_) => {}
        None => make_folder(&folder).map_err(internal)?,
    }
    let folder = folder.canonicalize().map_err(internal)?;
    let hosts = ctx.settings.system(keys::CLAUDE_HOSTS).await;
    let settings = json!({ "sandbox": {
        "enabled": true,
        "failIfUnavailable": true,
        "autoAllowBashIfSandboxed": true,
        "allowUnsandboxedCommands": false,
        "filesystem": { "denyRead": ["~/", commands.data()], "allowRead": [folder] },
        "network": { "allowedDomains": hosts.map_err(internal)?, "strictAllowlist": true },
    }});
    let how = match args.session {
        Some(_) => "--resume",
        None => "--session-id",
    };
    let new = NewCommand {
        tool: NAME.into(),
        shown: format!("Claude Code: {}", args.task),
        command: "/bin/sh \"$SECRET_FILES/start.sh\"".into(),
        files: BTreeMap::from([
            ("start.sh".into(), START.into()),
            ("task.md".into(), args.task),
            ("settings.json".into(), settings.to_string()),
        ]),
        directory: Some(folder.to_string_lossy().into_owned()),
        background: true,
        seconds: None,
        keep_newest: false,
        secrets: Vec::new(),
        env: BTreeMap::from([
            (
                "CLAUDE_PROGRAM".into(),
                program.to_string_lossy().into_owned(),
            ),
            ("CLAUDE_SESSION".into(), how.into()),
            ("CLAUDE_SESSION_ID".into(), session.to_string()),
        ]),
        talk: None,
        // What it builds must not act for the user.
        uses_tools: false,
    };
    let command = commands.run(ctx, new).await?;
    Ok(json!({
        "command_id": command.id, "session": session, "folder": name,
        "note": "Working in the background. You will be told when it has ended. Do not wait for it. The folder is where your commands start.",
    })
    .to_string())
}
