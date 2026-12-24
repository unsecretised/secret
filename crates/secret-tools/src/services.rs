//! Programs that Secret keeps running for a user, where their commands run.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use secret_db::services::{self as store, Service};
use secret_db::{DbError, PgPool, audit, begin, begin_system, lock};
use secret_exec::{Io, Job};
use secret_settings::{SettingsService, keys};
use secret_types::Actor;
use secret_vault::Vault;
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::sync::watch;
use uuid::Uuid;

use crate::commands::{NewCommand, Nothing, Place, Running, internal};
use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

const MAX_SERVICES: usize = 10;
const HEALTH_LIMIT: Duration = Duration::from_secs(10);
/// So many bad answers in a row, and it is started again.
const BAD_ANSWERS: usize = 3;
/// After running this long, earlier failures are forgotten.
const STABLE: Duration = Duration::from_secs(600);
const LONGEST_WAIT: u64 = 300;
/// As good as no limit.
const YEAR: u64 = 365 * 24 * 3600;
/// Of its log, shown to the model.
const SHOWN: u64 = 12_000;

pub struct NewService {
    /// Replaces this one.
    pub id: Option<Uuid>,
    pub name: String,
    pub command: String,
    pub directory: Option<String>,
    /// `None` keeps those there are.
    pub env: Option<BTreeMap<String, String>>,
    pub needs_port: bool,
    pub health_path: Option<String>,
    pub restart: String,
    pub enabled: bool,
    pub profile_id: Option<Uuid>,
}

fn said(text: impl Into<String>) -> ToolError {
    ToolError::Said(text.into())
}

fn seal_name(id: Uuid) -> String {
    format!("service:{id}")
}

fn open_env(vault: &Vault, service: &Service) -> Result<BTreeMap<String, String>, ToolError> {
    let Some(sealed) = &service.env else {
        return Ok(BTreeMap::new());
    };
    let text = vault.unseal(&seal_name(service.id), sealed);
    serde_json::from_str(&text.map_err(internal)?).map_err(internal)
}

pub fn env_names(vault: &Vault, service: &Service) -> Vec<String> {
    let env = open_env(vault, service).unwrap_or_default();
    env.into_keys().collect()
}

fn is_free(port: i32) -> bool {
    let Ok(port) = u16::try_from(port) else {
        return false;
    };
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

pub async fn save(
    pool: &PgPool,
    settings: &SettingsService,
    vault: &Vault,
    actor: &Actor,
    new: NewService,
) -> Result<Service, ToolError> {
    let user_id = actor.user_id.expect("services belong to users");
    let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    if new.name.is_empty() || new.name.len() > 64 || !new.name.bytes().all(valid) {
        return Err(said(
            "name must be 1 to 64 lowercase letters, digits, and hyphens",
        ));
    }
    if new.command.trim().is_empty() || new.command.len() > 100_000 || new.command.contains('\0') {
        return Err(said("command must be 1 to 100,000 characters"));
    }
    if new
        .directory
        .as_ref()
        .is_some_and(|d| d.is_empty() || d.contains('\0'))
    {
        return Err(said("directory is not valid"));
    }
    if !["always", "on_failure", "never"].contains(&new.restart.as_str()) {
        return Err(said("restart must be always, on_failure, or never"));
    }
    if let Some(path) = &new.health_path {
        let good = path.starts_with('/') && path.len() <= 500;
        if !good || !path.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(said("health_path must be a path like /health"));
        }
        if !new.needs_port {
            return Err(said("health_path needs a port"));
        }
    }
    if let Some(env) = &new.env {
        for (name, value) in env {
            let good = !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !good || name == "PORT" || value.contains('\0') || value.len() > 10_000 {
                return Err(said(format!(
                    "{name:?} is not a valid environment variable"
                )));
            }
        }
    }
    let first = settings.system(keys::FIRST_PORT).await.map_err(internal)?;
    let first = first.as_i64().expect("validated as an integer") as i32;

    let mut tx = begin(pool, actor).await?;
    // Two must not get the same port.
    lock(&mut tx, "service ports").await?;
    // Those of others too.
    let taken = store::ports(&mut *begin_system(pool).await?).await?;
    let all = store::list(&mut tx, user_id).await?;
    let old = match new.id {
        Some(id) => {
            let found = all.iter().find(|s| s.id == id);
            Some(found.ok_or_else(|| said("there is no such service"))?)
        }
        None if all.len() >= MAX_SERVICES => {
            return Err(said(format!(
                "there can be {MAX_SERVICES} services; delete some first"
            )));
        }
        None => None,
    };
    let id = old.map_or_else(Uuid::now_v7, |s| s.id);
    if all.iter().any(|s| s.name == new.name && s.id != id) {
        return Err(said("there is a service with this name already"));
    }
    let port = match (new.needs_port, old.and_then(|s| s.port)) {
        (false, _) => None,
        (true, Some(port)) => Some(port),
        (true, None) => {
            let mut ports = first..first + 1000;
            let free = ports.find(|p| !taken.contains(p) && is_free(*p));
            Some(free.ok_or_else(|| said("there is no free port"))?)
        }
    };
    let env = match new.env {
        None => old.and_then(|s| s.env.clone()),
        Some(env) if env.is_empty() => None,
        Some(env) => {
            let text = serde_json::to_string(&env).expect("plain data");
            Some(vault.seal(&seal_name(id), &text))
        }
    };
    let service = Service {
        id,
        user_id,
        profile_id: new.profile_id,
        name: new.name,
        command: new.command,
        directory: new.directory,
        env,
        port,
        health_path: new.health_path,
        restart: new.restart,
        enabled: new.enabled,
        permissions: actor.permissions.names(),
        state: "stopped".into(),
        error: None,
        restarts: 0,
        command_id: None,
        created_at: OffsetDateTime::now_utc(),
        updated_at: OffsetDateTime::now_utc(),
    };
    let saved = store::save(&mut tx, &service).await?;
    let detail = json!({ "command": saved.command, "enabled": saved.enabled });
    audit::record(&mut tx, actor, "service.save", &saved.name, detail).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(saved)
}

/// How a service came to be not running.
enum End {
    /// Someone asked for it.
    Asked,
    /// It failed, or not, and with what words.
    Itself { failed: bool, why: String },
}

/// Runs a service, and starts it again as it wants, until `stop` is true or
/// it is over.
pub async fn supervise(ctx: ToolContext, service: Service, mut stop: watch::Receiver<bool>) {
    let mut restarts = 0;
    let mut quick = 0u32;
    loop {
        let started = Instant::now();
        let end = match run_once(&ctx, &service, restarts, &mut stop).await {
            Ok(end) => end,
            Err(ToolError::Said(why)) => End::Itself { failed: true, why },
            Err(ToolError::Internal(error)) => {
                tracing::error!(%error, service = %service.name, "a service could not be started");
                let why = "it could not be started".into();
                End::Itself { failed: true, why }
            }
        };
        let (failed, why) = match end {
            End::Asked => return note(&ctx, &service, "stopped", None, restarts, None).await,
            End::Itself { failed, why } => (failed, why),
        };
        let again = match service.restart.as_str() {
            "always" => true,
            "on_failure" => failed,
            _ => false,
        };
        if !again {
            let state = if failed { "failed" } else { "stopped" };
            return note(&ctx, &service, state, Some(&why), restarts, None).await;
        }
        quick = if started.elapsed() > STABLE {
            0
        } else {
            quick + 1
        };
        restarts += 1;
        note(&ctx, &service, "waiting", Some(&why), restarts, None).await;
        let seconds = (1u64 << quick.min(9).saturating_sub(1)).min(LONGEST_WAIT);
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(seconds)) => {}
            () = asked_to_stop(&mut stop) => {
                return note(&ctx, &service, "stopped", None, restarts, None).await;
            }
        }
    }
}

/// Also if nobody is left who could ask.
async fn asked_to_stop(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

async fn note(
    ctx: &ToolContext,
    service: &Service,
    state: &str,
    why: Option<&str>,
    restarts: i32,
    command_id: Option<Uuid>,
) {
    let why = why.map(|w| w.replace('\0', ""));
    let write = async {
        let mut tx = begin_system(&ctx.pool).await?;
        store::set_state(
            &mut tx,
            service.id,
            state,
            why.as_deref(),
            restarts,
            command_id,
        )
        .await?;
        Ok::<_, DbError>(tx.commit().await?)
    };
    if let Err(error) = write.await {
        tracing::error!(%error, service = %service.name, "could not note the state of a service");
    }
}

async fn run_once(
    ctx: &ToolContext,
    service: &Service,
    restarts: i32,
    stop: &mut watch::Receiver<bool>,
) -> Result<End, ToolError> {
    let mut env = open_env(ctx.tools.vault(), service)?;
    if let Some(port) = service.port {
        env.insert("PORT".into(), port.to_string());
    }
    let new = NewCommand {
        tool: "service".into(),
        shown: format!("Service {}: {}", service.name, service.command),
        command: service.command.clone(),
        files: BTreeMap::new(),
        directory: service.directory.clone(),
        background: true,
        seconds: Some(YEAR),
        keep_newest: true,
        secrets: Vec::new(),
        env,
        talk: None,
        uses_tools: true,
    };
    let every = ctx.settings.system(keys::HEALTH_SECONDS).await;
    let every = every.map_err(internal)?.as_u64();
    let every = Duration::from_secs(every.expect("validated as an integer"));
    let commands = ctx.tools.commands();
    let (command, mut done) = commands.start(ctx, new).await?;
    let running = Running::new(commands, command.id);
    note(ctx, service, "running", None, restarts, Some(command.id)).await;
    let sick = async {
        let Some(path) = &service.health_path else {
            return std::future::pending().await;
        };
        let mut bad = 0;
        loop {
            tokio::time::sleep(every).await;
            bad = match is_healthy(ctx, service.port.unwrap_or(0), path).await {
                true => 0,
                false => bad + 1,
            };
            if bad >= BAD_ANSWERS {
                return;
            }
        }
    };
    let asked = tokio::select! {
        ended = &mut done => {
            let ended = ended.map_err(internal)?;
            let failed = ended.state != "ended" || ended.exit_code != Some(0);
            let why = match (ended.exit_code, ended.signal) {
                (Some(code), _) => format!("it ended with exit code {code}"),
                (_, Some(signal)) => format!("it was ended by signal {signal}"),
                _ => ended.error.unwrap_or_else(|| "it was stopped".into()),
            };
            return Ok(End::Itself { failed, why });
        }
        _ = sick => false,
        () = asked_to_stop(stop) => true,
    };
    drop(running); // Stops it.
    // Its port must be free before anything else uses it.
    let _ = tokio::time::timeout(Duration::from_secs(20), done).await;
    Ok(match asked {
        true => End::Asked,
        false => End::Itself {
            failed: true,
            why: format!(
                "it did not answer well at {}",
                service.health_path.as_deref().unwrap_or("")
            ),
        },
    })
}

/// Asks from where it runs, since nothing reaches into a sandbox.
async fn is_healthy(ctx: &ToolContext, port: i32, path: &str) -> bool {
    const ASK: &str = "import os, urllib.request as r\n\
        o = r.build_opener(r.ProxyHandler({}))\n\
        o.open(os.environ['SECRET_URL'], timeout=8).close()";
    let url = format!("http://127.0.0.1:{port}{path}");
    let ask = async {
        if ctx.place == Place::Host {
            let client = reqwest::Client::builder().no_proxy().build().ok()?;
            let answer = client.get(url).send().await.ok()?;
            return answer.status().is_success().then_some(());
        }
        let env = [
            ("SECRET_URL".to_owned(), url),
            ("SECRET_ASK".to_owned(), ASK.to_owned()),
        ];
        let job = Job {
            command: "python3 -c \"$SECRET_ASK\"".into(),
            directory: None,
            env: env.into(),
            files: BTreeMap::new(),
            time_limit: HEALTH_LIMIT,
            internet: false,
            talks: false,
            keep_newest: false,
            hide: Vec::new(),
        };
        let (_keep, stop) = watch::channel(false);
        let nowhere = std::path::Path::new("/dev/null");
        let io = Io {
            services: Arc::new(Nothing),
            output: nowhere,
            limit: 0,
            stop,
            talk: None,
        };
        let user_id = ctx.actor.user_id?;
        let exit = ctx
            .tools
            .commands()
            .in_sandbox(user_id, &job, io)
            .await
            .ok()?;
        (exit.code == Some(0)).then_some(())
    };
    let answer = tokio::time::timeout(HEALTH_LIMIT + Duration::from_secs(5), ask).await;
    matches!(answer, Ok(Some(())))
}

/// `start` (again, if it runs), `stop`, or `delete`.
pub async fn manage(pool: &PgPool, actor: &Actor, id: Uuid, action: &str) -> Result<(), ToolError> {
    let user_id = actor.user_id.expect("services belong to users");
    let mut tx = begin(pool, actor).await?;
    let all = store::list(&mut tx, user_id).await?;
    let service = all.iter().find(|s| s.id == id);
    let service = service.ok_or_else(|| said("There is no such service."))?;
    match action {
        "start" => store::enable(&mut tx, id, true).await?,
        "stop" => store::enable(&mut tx, id, false).await?,
        "delete" => {
            store::delete(&mut tx, user_id, id).await?;
        }
        _ => return Err(said("There is no such action.")),
    }
    let what = format!("service.{action}");
    audit::record(&mut tx, actor, &what, &service.name, json!({})).await?;
    Ok(tx.commit().await.map_err(DbError::from)?)
}

pub(crate) fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "list_services",
            description: "List the user's services: programs that Secret keeps running, and how they are.",
            properties: json!({}),
            required: &[],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(list(ctx, args)),
        },
        Tool {
            name: "save_service",
            description: "Keep a program running, also after restarts. For servers and bots, not for single tasks. Write its files first with run_command. Saving starts it, or starts it again.",
            properties: json!({
                "id": { "type": "string", "format": "uuid", "description": "To change one. What you leave out stays." },
                "name": { "type": "string", "description": "Lowercase letters, digits, and hyphens." },
                "command": { "type": "string", "description": "For the shell. It must stay in the foreground." },
                "directory": { "type": "string" },
                "needs_port": { "type": "boolean", "description": "It gets a port of its own in $PORT. It should listen on 127.0.0.1." },
                "health_path": { "type": "string", "description": "Such as /health. If it does not answer there, it is started again." },
                "restart": { "enum": ["always", "on_failure", "never"] },
            }),
            required: &["name"],
            uses_memory: false,
            runs_code: true,
            check: |ctx, _| Check {
                default: Policy::Ask,
                always_ask: ctx.place == Place::Host,
                reason: match ctx.place {
                    Place::Host => "This would keep running on this machine, outside the sandbox.",
                    Place::Sandbox => "This would keep running in your sandbox.",
                }
                .into(),
            },
            run: |ctx, args| Box::pin(save_tool(ctx, args)),
        },
        Tool {
            name: "manage_service",
            description: "Start a service (again), stop it, delete it, or read the end of its log.",
            properties: json!({ "name": { "type": "string" }, "action": { "enum": ["start", "stop", "delete", "log"] } }),
            required: &["name", "action"],
            uses_memory: false,
            runs_code: false,
            check: |ctx, args| match args["action"].as_str() {
                Some("log") => Check::free(ctx, args),
                _ => Check {
                    default: Policy::Ask,
                    always_ask: false,
                    reason: "This changes one of your services.".into(),
                },
            },
            run: |ctx, args| Box::pin(manage_tool(ctx, args)),
        },
    ]
}

async fn visible(ctx: &ToolContext) -> Result<Vec<Service>, ToolError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let mut all = store::list(&mut tx, user_id).await?;
    all.retain(|s| s.profile_id == ctx.profile_id || (s.profile_id.is_none() && ctx.space.global));
    Ok(all)
}

async fn find(ctx: &ToolContext, id: Uuid) -> Result<Service, ToolError> {
    let found = visible(ctx).await?.into_iter().find(|s| s.id == id);
    found.ok_or_else(|| said("There is no such service."))
}

fn describe(s: &Service) -> String {
    json!({
        "id": s.id, "name": s.name, "command": s.command, "directory": s.directory, "port": s.port,
        "health_path": s.health_path, "restart": s.restart, "enabled": s.enabled, "state": s.state,
        "error": s.error, "restarts": s.restarts,
    })
    .to_string()
}

async fn list(ctx: &ToolContext, _: Value) -> Result<String, ToolError> {
    let all: Vec<String> = visible(ctx).await?.iter().map(describe).collect();
    Ok(match all.is_empty() {
        true => "There are none.".into(),
        false => all.join("\n"),
    })
}

async fn save_tool(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Option<Uuid>,
        name: String,
        command: Option<String>,
        directory: Option<String>,
        needs_port: Option<bool>,
        health_path: Option<String>,
        restart: Option<String>,
    }
    let args: Args = arguments(args)?;
    let old = match args.id {
        Some(id) => Some(find(ctx, id).await?),
        None => None,
    };
    let old = old.as_ref();
    let command = args.command.or_else(|| Some(old?.command.clone()));
    let new = NewService {
        id: args.id,
        name: args.name,
        command: command.ok_or_else(|| said("command is missing."))?,
        directory: args.directory.or_else(|| old?.directory.clone()),
        env: None,
        needs_port: args
            .needs_port
            .unwrap_or_else(|| old.is_some_and(|s| s.port.is_some())),
        health_path: args.health_path.or_else(|| old?.health_path.clone()),
        restart: args
            .restart
            .unwrap_or_else(|| old.map_or("always".into(), |s| s.restart.clone())),
        enabled: true,
        profile_id: old.map_or(ctx.profile_id, |s| s.profile_id),
    };
    let saved = save(&ctx.pool, &ctx.settings, ctx.tools.vault(), &ctx.actor, new).await?;
    ctx.tools.services_changed().notify_one();
    let port = saved
        .port
        .map_or(String::new(), |p| format!(" Its port is {p}."));
    Ok(format!(
        "Saved as {} and starting.{port} Look at list_services in a moment to see if it stays up.",
        saved.id
    ))
}

async fn manage_tool(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        // Not its id, which would tell the user nothing when asked.
        name: String,
        action: String,
    }
    let args: Args = arguments(args)?;
    let found = visible(ctx)
        .await?
        .into_iter()
        .find(|s| s.name == args.name);
    let service = found.ok_or_else(|| said("There is no such service."))?;
    if args.action == "log" {
        let Some(id) = service.command_id else {
            return Ok("It has not run yet.".into());
        };
        let log = ctx.tools.commands().tail(id, SHOWN).await;
        return log.map_err(internal);
    }
    manage(&ctx.pool, &ctx.actor, service.id, &args.action).await?;
    ctx.tools.services_changed().notify_one();
    Ok("Done.".into())
}
