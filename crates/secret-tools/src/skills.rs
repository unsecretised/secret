//! Skills: instructions for a kind of task. The prompt has only their names
//! and descriptions, and the assistant loads the rest when it needs it.

use secret_db::skills::{self as store, Skill};
use secret_db::{DbError, PgPool, audit, begin};
use secret_types::Actor;
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

/// Each one takes room in every prompt.
const MAX_SKILLS: usize = 100;
/// Small enough that a tool's answer is never cut.
const MAX_BODY: usize = 19_000;

pub struct NewSkill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub enabled: bool,
    pub profile_id: Option<Uuid>,
    pub by_agent: bool,
}

pub async fn save(pool: &PgPool, actor: &Actor, new: NewSkill) -> Result<Skill, ToolError> {
    let said = |text: &str| Err(ToolError::Said(text.into()));
    let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    if new.name.is_empty() || new.name.len() > 64 || !new.name.bytes().all(valid) {
        return said("name must be 1 to 64 lowercase letters, digits, and hyphens");
    }
    // Shown in a list, where a line break could start something else.
    let description = new
        .description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if description.is_empty() || description.chars().count() > 500 {
        return said("description must be 1 to 500 characters");
    }
    if new.body.trim().is_empty() || new.body.chars().count() > MAX_BODY || new.body.contains('\0')
    {
        return said("instructions must be 1 to 19,000 characters");
    }
    let user_id = actor.user_id.expect("skills belong to users");
    let mut tx = begin(pool, actor).await?;
    let all = store::list(&mut tx, user_id).await?;
    let old = all.iter().find(|s| s.name == new.name);
    if old.is_none() && all.len() >= MAX_SKILLS {
        return said("there are too many skills; delete some first");
    }
    let skill = Skill {
        user_id,
        profile_id: new.profile_id,
        name: new.name,
        description,
        body: new.body,
        enabled: new.enabled,
        author: if new.by_agent { "agent" } else { "user" }.into(),
        created_at: OffsetDateTime::now_utc(),
        updated_at: OffsetDateTime::now_utc(),
    };
    let saved = store::save(&mut tx, &skill).await?;
    let detail = json!({ "author": saved.author });
    audit::record(&mut tx, actor, "skill.save", &saved.name, detail).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(saved)
}

/// The skills a chat may load.
pub async fn available(ctx: &ToolContext) -> Result<Vec<Skill>, DbError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let mut all = store::list(&mut tx, user_id).await?;
    all.retain(|s| {
        let listed = ctx.skills.as_ref();
        s.enabled && is_visible(s, ctx) && listed.is_none_or(|l| l.contains(&s.name))
    });
    Ok(all)
}

fn is_visible(skill: &Skill, ctx: &ToolContext) -> bool {
    skill.profile_id.is_none() || skill.profile_id == ctx.profile_id
}

/// Lasting instructions, which something the assistant read may be behind.
fn check(ctx: &ToolContext, args: &Value) -> Check {
    Check {
        default: Policy::Ask,
        reason: "This changes instructions that later chats will follow.".into(),
        ..Check::free(ctx, args)
    }
}

pub fn tools() -> Vec<Tool> {
    let name = json!({ "type": "string", "minLength": 1, "maxLength": 64 });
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
            "load_skill",
            "Read a skill's instructions. Do this before starting a task that a skill is for.",
            json!({ "name": name }),
            &["name"],
            Check::free,
            |ctx, args| Box::pin(load(ctx, args)),
        ),
        tool(
            "save_skill",
            "Save instructions for a kind of task that will come up again, or replace a skill. Load it before replacing it.",
            json!({
                "name": { "type": "string", "description": "Lowercase letters, digits, and hyphens." },
                "description": { "type": "string", "description": "One sentence on when to use it." },
                "instructions": { "type": "string", "description": "Markdown." },
                "everywhere": { "type": "boolean", "description": "Offer it in all profiles, not only this one." },
            }),
            &["name", "description", "instructions"],
            check,
            |ctx, args| Box::pin(create(ctx, args)),
        ),
        tool(
            "delete_skill",
            "Delete a skill.",
            json!({ "name": name }),
            &["name"],
            check,
            |ctx, args| Box::pin(delete(ctx, args)),
        ),
    ]
}

fn missing(name: &str) -> ToolError {
    ToolError::Said(format!("There is no skill named {name}."))
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

async fn load(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    let name = arguments::<Named>(args)?.name;
    let all = available(ctx).await?;
    let found = all.into_iter().find(|s| s.name == name);
    Ok(found.ok_or_else(|| missing(&name))?.body)
}

async fn create(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        name: String,
        description: String,
        instructions: String,
        #[serde(default)]
        everywhere: bool,
    }
    let args: Args = arguments(args)?;
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let profile_id = match store::get(&mut tx, user_id, &args.name).await? {
        // Says no more, since that profile is private to this one.
        Some(old) if !is_visible(&old, ctx) => {
            let message = "This name is taken in another profile.";
            return Err(ToolError::Said(message.into()));
        }
        Some(old) => old.profile_id,
        None => ctx.profile_id.filter(|_| !args.everywhere),
    };
    drop(tx);
    let new = NewSkill {
        name: args.name,
        description: args.description,
        body: args.instructions,
        enabled: true,
        profile_id,
        by_agent: true,
    };
    let saved = save(&ctx.pool, &ctx.actor, new).await?;
    Ok(format!("Saved the skill {}.", saved.name))
}

async fn delete(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    let name = arguments::<Named>(args)?.name;
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let found = store::get(&mut tx, user_id, &name).await?;
    if !found.is_some_and(|s| is_visible(&s, ctx)) {
        return Err(missing(&name));
    }
    store::delete(&mut tx, user_id, &name).await?;
    audit::record(&mut tx, &ctx.actor, "skill.delete", &name, json!({})).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(format!("Deleted the skill {name}."))
}
