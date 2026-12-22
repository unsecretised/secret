//! Tools for seeing and changing settings, so that users can just ask.

use secret_db::settings::Target;
use secret_settings::{Context, SettingsError};
use secret_types::Scope;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "find_settings",
            description: "Look up Secret's own settings: what they do, their values, and where they can be set.",
            properties: json!({ "query": { "type": "string", "description": "Words from the name or description. Leave out to list all names." } }),
            required: &[],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(find(ctx, args)),
        },
        Tool {
            name: "change_setting",
            description: "Change one of Secret's settings, only when the user asks for it. Look it up first.",
            properties: json!({
                "key": { "type": "string", "minLength": 1 },
                "value": { "description": "The new value. null returns to the default." },
                "scope": { "enum": ["system", "user", "profile", "chat"], "description": "Whom it applies to: everyone, this user, this profile, or this chat." },
            }),
            required: &["key", "value", "scope"],
            uses_memory: false,
            runs_code: false,
            check: check_change,
            run: |ctx, args| Box::pin(change(ctx, args)),
        },
    ]
}

/// Changes that affect security are confirmed by a person every time, and no
/// policy can change that.
fn check_change(ctx: &ToolContext, args: &Value) -> Check {
    let key = args["key"].as_str().unwrap_or_default();
    let security = ctx
        .settings
        .registry()
        .get(key)
        .is_some_and(|d| d.needs_confirmation);
    let everyone = args["scope"] == json!("system");
    let reason = match (security, everyone) {
        (true, _) => "This setting affects security.",
        (_, true) => "This setting applies to everyone.",
        _ => "This changes one of your settings.",
    };
    Check {
        default: if security || everyone {
            Policy::Ask
        } else {
            Policy::Allow
        },
        always_ask: security,
        reason: reason.into(),
    }
}

fn explain(error: SettingsError) -> ToolError {
    match error {
        SettingsError::Db(e) => e.into(),
        other => ToolError::Said(other.to_string()),
    }
}

async fn find(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        #[serde(default)]
        query: String,
    }
    let query = arguments::<Args>(args)?.query.to_lowercase();
    if !ctx.actor.can(secret_types::Permission::SettingsRead) {
        return Err(ToolError::Said("The user may not see settings.".into()));
    }
    let registry = ctx.settings.registry();
    if query.trim().is_empty() {
        return Ok(registry
            .iter()
            .map(|d| d.key)
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let context = Context {
        user: ctx.actor.user_id,
        profile: ctx.profile_id,
        chat: ctx.chat_id,
    };
    let values = ctx
        .settings
        .get_all(&ctx.actor, &context)
        .await
        .map_err(explain)?;
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found: Vec<(usize, String)> = Vec::new();
    for def in registry.iter() {
        let text = format!("{} {}", def.key, def.summary).to_lowercase();
        let hits = words.iter().filter(|w| text.contains(**w)).count();
        if hits > 0 {
            let line = json!({
                "key": def.key, "description": def.summary, "value": values[def.key].value,
                "set_at": values[def.key].source, "must_be": def.kind.describe(), "scopes": def.scopes,
            });
            found.push((hits, line.to_string()));
        }
    }
    found.sort_by_key(|(hits, _)| std::cmp::Reverse(*hits));
    let lines: Vec<String> = found.into_iter().take(10).map(|(_, line)| line).collect();
    Ok(if lines.is_empty() {
        "No setting matches. Try other words, or none to list all names.".into()
    } else {
        lines.join("\n")
    })
}

async fn change(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        key: String,
        #[serde(default)]
        value: Value,
        scope: Scope,
    }
    let args: Args = arguments(args)?;
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let missing = |what: &str| ToolError::Said(format!("There is no {what} here."));
    let target = match args.scope {
        Scope::System => Target::SYSTEM,
        Scope::User => Target::user(user_id),
        Scope::Profile => {
            Target::profile(ctx.profile_id.ok_or_else(|| missing("profile"))?, user_id)
        }
        Scope::Chat => Target::chat(ctx.chat_id.ok_or_else(|| missing("chat"))?, user_id),
    };
    let value = Some(args.value).filter(|v| !v.is_null());
    let applied = ctx
        .settings
        .set(&ctx.actor, &target, &args.key, value, ctx.confirmed)
        .await;
    let applied = applied.map_err(explain)?;
    Ok(match (applied.change_id, applied.needs_restart) {
        (None, _) => "It already had that value.",
        (_, true) => "Saved. It applies after Secret restarts.",
        _ => "Saved.",
    }
    .into())
}
