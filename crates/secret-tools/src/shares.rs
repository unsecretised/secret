//! Links that show a file or a chat to everyone who has them.

use argon2::Argon2;
use secret_db::shares::{self as store, Share};
use secret_db::{DbError, PgPool, audit, begin, begin_system};
use secret_files::View;
use secret_settings::{SettingsService, keys};
use secret_types::Actor;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::commands::internal;
use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

/// Followed by a secret.
pub const PATH: &str = "/s/";
const MAX_SHARES: usize = 1000;
const SALT: usize = 16;
/// How long a link of the assistant works, unless it says otherwise.
const DAYS: i64 = 7;

/// What a link shows.
pub enum Shown {
    File {
        id: Uuid,
        version: i32,
    },
    /// What the user has chosen, copied.
    Chat {
        id: Uuid,
        content: Value,
    },
}

pub struct NewShare {
    pub name: String,
    pub shown: Shown,
    pub password: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
    pub max_uses: Option<i32>,
}

fn said(text: impl Into<String>) -> ToolError {
    ToolError::Said(text.into())
}

/// Slow on purpose, so only a few at a time.
async fn stretch(password: &str, salt: [u8; SALT]) -> Result<Vec<u8>, ToolError> {
    static PLACES: Semaphore = Semaphore::const_new(2);
    let _place = PLACES.acquire().await.map_err(internal)?;
    let password = password.to_owned();
    let work = tokio::task::spawn_blocking(move || {
        let mut out = [0; 32];
        let done = Argon2::default().hash_password_into(password.as_bytes(), &salt, &mut out);
        done.map(|()| [salt.as_slice(), &out].concat())
    });
    work.await.map_err(internal)?.map_err(internal)
}

/// Returns the share, and its address, which is not kept.
pub async fn create(
    pool: &PgPool,
    settings: &SettingsService,
    actor: &Actor,
    new: NewShare,
) -> Result<(Share, String), ToolError> {
    let user_id = actor.user_id.expect("shares belong to users");
    let setting = async |key| settings.system(key).await.map_err(internal);
    if setting(keys::SHARING).await? != json!(true) {
        return Err(said("sharing is turned off on this server"));
    }
    if new
        .expires_at
        .is_some_and(|at| at <= OffsetDateTime::now_utc())
    {
        return Err(said("expires_at must be in the future"));
    }
    if new.max_uses.is_some_and(|n| n < 1) {
        return Err(said("max_uses must be at least 1"));
    }
    let password = match &new.password {
        Some(p) if !(8..=200).contains(&p.chars().count()) => {
            return Err(said("password must be 8 to 200 characters"));
        }
        Some(p) => {
            let mut salt = [0; SALT];
            getrandom::fill(&mut salt).map_err(internal)?;
            Some(stretch(p, salt).await?)
        }
        None => None,
    };
    let token = crate::webhooks::token();
    let mut share = Share {
        id: Uuid::now_v7(),
        user_id,
        token_hash: Sha256::digest(token.as_bytes()).to_vec(),
        name: new.name,
        artifact_id: None,
        artifact_version: None,
        chat_id: None,
        content: None,
        password,
        expires_at: new.expires_at,
        max_uses: new.max_uses,
        uses: 0,
        created_at: OffsetDateTime::now_utc(),
    };
    match new.shown {
        Shown::File { id, version } => {
            share.artifact_id = Some(id);
            share.artifact_version = Some(version);
        }
        Shown::Chat { id, content } => {
            share.chat_id = Some(id);
            share.content = Some(content);
        }
    }
    let mut tx = begin(pool, actor).await?;
    if store::list(&mut tx, user_id).await?.len() >= MAX_SHARES {
        return Err(said("there are too many shares; delete some first"));
    }
    store::insert(&mut tx, &share).await?;
    let detail = json!({
        "artifact_id": share.artifact_id, "chat_id": share.chat_id, "expires_at": share.expires_at,
        "password": share.password.is_some(), "max_uses": share.max_uses,
    });
    audit::record(
        &mut tx,
        actor,
        "share.create",
        &share.id.to_string(),
        detail,
    )
    .await?;
    tx.commit().await.map_err(DbError::from)?;
    let base = setting(keys::PUBLIC_URL).await?;
    let base = base.as_str().expect("validated as text");
    Ok((share, format!("{base}{PATH}{token}")))
}

/// What a link leads to, if it still works.
pub async fn find(
    pool: &PgPool,
    settings: &SettingsService,
    token: &str,
) -> Result<Option<Share>, ToolError> {
    let on = settings.system(keys::SHARING).await.map_err(internal)?;
    if on != json!(true) {
        return Ok(None);
    }
    let mut tx = begin_system(pool).await?;
    let hash = Sha256::digest(token.as_bytes());
    Ok(store::by_token(&mut tx, &hash).await?)
}

pub async fn is_password(share: &Share, given: &str) -> Result<bool, ToolError> {
    let Some(kept) = &share.password else {
        return Ok(true);
    };
    let salt = kept.first_chunk().ok_or_else(|| internal("no salt"))?;
    // Longer ones cannot be right, and would only cost time.
    Ok(given.len() <= 1000 && stretch(given, *salt).await? == *kept)
}

pub async fn delete(pool: &PgPool, actor: &Actor, id: Uuid) -> Result<(), ToolError> {
    let user_id = actor.user_id.expect("shares belong to users");
    let mut tx = begin(pool, actor).await?;
    if !store::delete(&mut tx, user_id, id).await? {
        return Err(said("There is no such share."));
    }
    audit::record(&mut tx, actor, "share.delete", &id.to_string(), json!({})).await?;
    Ok(tx.commit().await.map_err(DbError::from)?)
}

pub(crate) fn tools() -> Vec<Tool> {
    let id = json!({ "type": "string", "format": "uuid" });
    vec![
        Tool {
            name: "share_file",
            description: "Make a link that lets everyone who has it download one of the user's artifacts. Only if the user asked for one.",
            properties: json!({
                "artifact_id": id,
                "name": { "type": "string", "description": "The artifact's name, so that the user sees what is shared." },
                "days": { "type": "integer", "minimum": 1, "maximum": 365, "description": "How long it works. Defaults to 7." },
                "max_uses": { "type": "integer", "minimum": 1 },
            }),
            required: &["artifact_id", "name"],
            uses_memory: false,
            runs_code: false,
            check: |_, _| Check {
                default: Policy::Ask,
                always_ask: true,
                reason: "Everyone who gets the link could download this file.".into(),
            },
            run: |ctx, args| Box::pin(share_file(ctx, args)),
        },
        Tool {
            name: "list_shares",
            description: "List the links the user has made to files and chats, and how often they were used.",
            properties: json!({}),
            required: &[],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(list_shares(ctx, args)),
        },
        Tool {
            name: "delete_share",
            description: "Make a link stop working. What it shows stays.",
            properties: json!({ "id": id }),
            required: &["id"],
            uses_memory: false,
            runs_code: false,
            check: |_, _| Check {
                default: Policy::Ask,
                always_ask: false,
                reason: "The link would stop working for everyone.".into(),
            },
            run: |ctx, args| Box::pin(delete_share(ctx, args)),
        },
    ]
}

async fn share_file(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        artifact_id: Uuid,
        name: String,
        days: Option<i64>,
        max_uses: Option<i32>,
    }
    let args: Args = arguments(args)?;
    let view = View {
        profile_id: ctx.profile_id,
        global: ctx.space.global,
    };
    let files = ctx.tools.files();
    let artifact = files.get(&ctx.actor, Some(view), args.artifact_id).await?;
    // The user approved the name they were shown.
    if artifact.name != args.name {
        let why = format!(
            "This artifact is named {:?}, not {:?}.",
            artifact.name, args.name
        );
        return Err(said(why));
    }
    let days = args.days.unwrap_or(DAYS).clamp(1, 365);
    let new = NewShare {
        name: artifact.name,
        shown: Shown::File {
            id: artifact.id,
            version: artifact.version,
        },
        password: None,
        expires_at: Some(OffsetDateTime::now_utc() + time::Duration::days(days)),
        max_uses: args.max_uses,
    };
    let (_, url) = create(&ctx.pool, &ctx.settings, &ctx.actor, new).await?;
    Ok(format!(
        "{url}\nIt works for {days} days and shows the file as it is now."
    ))
}

async fn list_shares(ctx: &ToolContext, _: Value) -> Result<String, ToolError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let all = store::list(&mut tx, user_id).await?;
    let lines: Vec<String> = all
        .iter()
        .take(100)
        .map(|s| {
            json!({
                "id": s.id, "name": s.name, "kind": if s.content.is_some() { "chat" } else { "file" },
                "expires_at": s.expires_at.map(|t| t.to_string()), "password": s.password.is_some(),
                "uses": s.uses, "max_uses": s.max_uses,
            })
            .to_string()
        })
        .collect();
    Ok(match lines.is_empty() {
        true => "There are none.".into(),
        false => lines.join("\n"),
    })
}

async fn delete_share(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Uuid,
    }
    let args: Args = arguments(args)?;
    delete(&ctx.pool, &ctx.actor, args.id).await?;
    Ok("Deleted.".into())
}
