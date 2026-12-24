//! MCP servers that users connect: where they run, when they are connected,
//! and which of their tools a chat gets.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use secret_db::mcp::{self as store, McpServer};
use secret_db::{DbError, PgPool, audit, begin};
use secret_exec::Talk;
use secret_files::{Author, Target, extension};
use secret_mcp::{Client, Keep, McpError, Part, Remote, SignIn, ToolInfo};
use secret_models::{ToolSpec, is_allowed_literal};
use secret_types::{Actor, Permission};
use secret_vault::Vault;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use url::Url;
use uuid::Uuid;

use crate::commands::{Commands, NewCommand, Place, Running, internal};
use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

const MAX_SERVERS: usize = 30;
/// The first start may have to download the server.
const CONNECT_LIMIT: Duration = Duration::from_secs(120);
const CALL_LIMIT: Duration = Duration::from_secs(600);
/// How long a sign-in may wait for the person.
const SIGN_IN_LIMIT: Duration = Duration::from_secs(600);
/// Unused connections are closed after this.
const IDLE: Duration = Duration::from_secs(900);
/// How many tools one search adds to a chat, and how many it keeps.
const FOUND: usize = 8;
const MAX_LOADED: usize = 40;

pub const SEARCH: &str = "search_tools";
const SAVE: &str = "save_mcp_server";
/// Only offered to chats that have a server.
pub const FOR_SERVERS: [&str; 3] = ["list_mcp_resources", "read_mcp_resource", "use_mcp_prompt"];

pub struct NewMcpServer {
    pub name: String,
    pub command: Option<String>,
    pub url: Option<String>,
    /// Environment variables or headers. `None` keeps those there are.
    pub secrets: Option<BTreeMap<String, String>>,
    pub enabled: bool,
    pub profile_id: Option<Uuid>,
    /// Use its tools without asking, unless a rule says otherwise.
    pub allow: bool,
}

/// A tool of a server, as a chat sees it.
pub struct McpTool {
    pub server: McpServer,
    /// What the server calls it.
    pub tool: String,
    pub spec: ToolSpec,
}

impl McpTool {
    pub(crate) fn check(&self) -> Check {
        let policy = Policy::parse(&self.server.policy).unwrap_or(Policy::Ask);
        let at = self.server.url.as_ref().or(self.server.command.as_ref());
        Check {
            default: policy,
            always_ask: false,
            reason: format!(
                "This uses the tool {} of the MCP server {} ({}).",
                self.tool,
                self.server.name,
                at.map_or("", |a| a),
            ),
        }
    }
}

/// What a server's tool is called here. Model servers allow 64 letters,
/// digits, underscores, and hyphens.
pub fn full_name(server: &str, tool: &str) -> String {
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let clean = tool.chars().map(|c| if allowed(c) { c } else { '_' });
    let name = format!("{server}__{}", clean.collect::<String>());
    if name.len() <= 64 && tool.chars().all(allowed) {
        return name;
    }
    // Keeps those apart that differ only in what was lost.
    let hash = Sha256::digest(tool.as_bytes());
    let end: String = hash[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("{}_{end}", &name[..name.len().min(55)])
}

/// The tools a server had when last connected.
pub fn known_tools(server: &McpServer) -> Vec<McpTool> {
    let tools: Vec<ToolInfo> = serde_json::from_value(server.tools.clone()).unwrap_or_default();
    let tools = tools.into_iter().map(|t| McpTool {
        spec: ToolSpec {
            name: full_name(&server.name, &t.name),
            description: t.description,
            parameters: t.parameters,
        },
        tool: t.name,
        server: server.clone(),
    });
    tools.collect()
}

/// The servers a chat may use.
pub(crate) async fn visible(ctx: &ToolContext) -> Result<Vec<McpServer>, DbError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let mut all = store::list(&mut tx, user_id).await?;
    all.retain(|s| {
        let own = s.profile_id.is_some();
        let listed = match &ctx.mcp_servers {
            Some(list) => list.contains(&s.name),
            // As with custom tools: a profile with a list of tools gets only
            // what was made for it.
            None => ctx.allowed.is_none() || own,
        };
        s.enabled && (!own || s.profile_id == ctx.profile_id) && listed
    });
    Ok(all)
}

/// How well a tool fits what is searched for.
fn score(words: &[String], tool: &McpTool) -> usize {
    let name = tool.spec.name.to_lowercase();
    let about = tool.spec.description.to_lowercase();
    let points = words.iter().map(|w| {
        3 * usize::from(name.contains(w.as_str())) + usize::from(about.contains(w.as_str()))
    });
    points.sum()
}

fn failed(server: &McpServer, error: McpError) -> ToolError {
    let name = &server.name;
    ToolError::Said(match error {
        McpError::SignInNeeded => {
            format!("The user has to sign in to the MCP server {name} in their settings first.")
        }
        McpError::Failed(why) => format!("The MCP server {name} did not work: {why}"),
    })
}

struct Connection {
    client: Client,
    used: Mutex<Instant>,
    _running: Option<Running>,
}

impl Connection {
    fn touch(&self) {
        *self.used.lock().expect("no panics while held") = Instant::now();
    }
}

/// A server, and whether it may do what only administrators can: run on this
/// machine, or be inside this network.
type Key = (Uuid, bool);
type Slot = Arc<tokio::sync::Mutex<Option<Arc<Connection>>>>;

pub struct McpServers {
    vault: Vault,
    commands: Commands,
    slots: Mutex<HashMap<Key, Slot>>,
    pending: Mutex<HashMap<Uuid, (Instant, Arc<SignIn>)>>,
}

/// Keeps a sign-in in the database, encrypted.
struct KeptHere {
    pool: PgPool,
    vault: Vault,
    actor: Actor,
    id: Uuid,
}

fn seal_name(id: Uuid, what: &str) -> String {
    format!("mcp:{id}:{what}")
}

impl Keep for KeptHere {
    fn load(
        &self,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + '_>> {
        Box::pin(async {
            let read = async {
                let mut tx = begin(&self.pool, &self.actor).await?;
                store::sign_in(&mut tx, self.id).await
            };
            let sealed = read.await.map_err(|e| e.to_string())?;
            let open = |s: Vec<u8>| self.vault.unseal(&seal_name(self.id, "sign-in"), &s);
            let text = sealed.map(open).transpose().map_err(|e| e.to_string())?;
            Ok(text.map(|t| t.to_string()))
        })
    }

    fn save(
        &self,
        sign_in: Option<String>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async move {
            let sealed = sign_in.map(|s| self.vault.seal(&seal_name(self.id, "sign-in"), &s));
            let write = async {
                let mut tx = begin(&self.pool, &self.actor).await?;
                store::set_sign_in(&mut tx, self.id, sealed.as_deref()).await?;
                Ok::<_, DbError>(tx.commit().await?)
            };
            write.await.map_err(|e| e.to_string())
        })
    }
}

fn check_url(text: &str, trusted: bool) -> Result<String, ToolError> {
    let bad = |why: &str| Err(ToolError::Said(format!("url {why}")));
    let Ok(url) = Url::parse(text.trim()) else {
        return bad("must be a full address, like https://example.com/mcp");
    };
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return bad("must start with http:// or https://");
    }
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return bad("must not contain a user name or fragment");
    }
    if !trusted && url.scheme() != "https" {
        return bad("must use https");
    }
    if !trusted && !is_allowed_literal(&url) {
        return bad("must be a public address");
    }
    Ok(url.into())
}

fn check_secrets(secrets: &BTreeMap<String, String>, local: bool) -> Result<(), ToolError> {
    let good = |name: &str| match local {
        true => {
            !name.starts_with(|c: char| c.is_ascii_digit())
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        }
        false => name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
    };
    let what = if local {
        "environment variable"
    } else {
        "header"
    };
    if secrets.len() > 50 {
        return Err(ToolError::Said(format!("there can be 50 {what}s at most")));
    }
    for (name, value) in secrets {
        if name.is_empty() || name.len() > 100 || !good(name) {
            return Err(ToolError::Said(format!(
                "{name:?} is not a valid {what} name"
            )));
        }
        let line_break = value.contains(['\0', '\r']) || (!local && value.contains('\n'));
        if value.len() > 10_000 || line_break {
            return Err(ToolError::Said(format!(
                "the value of the {what} {name} is not valid"
            )));
        }
    }
    Ok(())
}

impl McpServers {
    pub(crate) fn new(vault: Vault, commands: Commands) -> McpServers {
        McpServers {
            vault,
            commands,
            slots: Mutex::default(),
            pending: Mutex::default(),
        }
    }

    fn secrets(&self, server: &McpServer) -> Result<BTreeMap<String, String>, ToolError> {
        let Some(sealed) = &server.secrets else {
            return Ok(BTreeMap::new());
        };
        let text = self.vault.unseal(&seal_name(server.id, "secrets"), sealed);
        serde_json::from_str(&text.map_err(internal)?).map_err(internal)
    }

    /// The names of a server's environment variables or headers.
    pub fn secret_names(&self, server: &McpServer) -> Vec<String> {
        let secrets = self.secrets(server).unwrap_or_default();
        secrets.into_keys().collect()
    }

    /// Adds a server, or replaces the one with this name.
    pub async fn save(
        &self,
        pool: &PgPool,
        actor: &Actor,
        new: NewMcpServer,
    ) -> Result<McpServer, ToolError> {
        let said = |text: &str| Err(ToolError::Said(text.into()));
        let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if !new.name.starts_with(|c: char| c.is_ascii_lowercase())
            || new.name.len() > 24
            || !new.name.bytes().all(valid)
        {
            return said(
                "name must be 1 to 24 lowercase letters, digits, and hyphens, starting with a letter",
            );
        }
        let command = new.command.map(|c| c.trim().to_owned());
        let url = match (&command, new.url) {
            (Some(c), None) if !c.is_empty() && c.len() <= 4000 && !c.contains('\0') => None,
            (Some(_), None) => return said("command must be 1 to 4000 characters"),
            (None, Some(url)) => Some(check_url(&url, actor.can(Permission::SystemConfigure))?),
            _ => return said("give either a command or a url"),
        };
        if let Some(secrets) = &new.secrets {
            check_secrets(secrets, command.is_some())?;
        }

        let user_id = actor.user_id.expect("servers belong to users");
        let mut tx = begin(pool, actor).await?;
        let all = store::list(&mut tx, user_id).await?;
        let old = all.iter().find(|s| s.name == new.name);
        if old.is_none() && all.len() >= MAX_SERVERS {
            return said("there are too many MCP servers; delete some first");
        }
        let same = old.is_some_and(|o| o.command == command && o.url == url);
        let id = old.map_or_else(Uuid::now_v7, |o| o.id);
        let secrets = match (new.secrets, old.and_then(|o| o.secrets.clone())) {
            (Some(secrets), _) if secrets.is_empty() => None,
            (Some(secrets), _) => {
                let text = serde_json::to_string(&secrets).expect("plain data");
                Some(self.vault.seal(&seal_name(id, "secrets"), &text))
            }
            // Otherwise, a new address would get keys meant for the old one.
            (None, Some(_)) if !same => {
                return said(
                    "this changes where the server is, so enter its keys again, or an empty list",
                );
            }
            (None, kept) => kept,
        };
        let kept = old.filter(|_| same);
        let server = McpServer {
            id,
            user_id,
            profile_id: new.profile_id,
            name: new.name,
            enabled: new.enabled,
            command,
            url,
            secrets,
            sign_in: kept.and_then(|o| o.sign_in.clone()),
            policy: if new.allow {
                Policy::Allow
            } else {
                Policy::Ask
            }
            .as_str()
            .into(),
            tools: kept.map_or_else(|| json!([]), |o| o.tools.clone()),
            error: None,
            checked_at: None,
            created_at: OffsetDateTime::now_utc(),
            updated_at: OffsetDateTime::now_utc(),
        };
        let saved = store::save(&mut tx, &server).await?;
        let detail = json!({ "command": saved.command, "url": saved.url, "policy": saved.policy });
        audit::record(&mut tx, actor, "mcp.save", &saved.name, detail).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.forget(id);
        Ok(saved)
    }

    pub async fn delete(
        &self,
        pool: &PgPool,
        actor: &Actor,
        server: &McpServer,
    ) -> Result<(), ToolError> {
        let mut tx = begin(pool, actor).await?;
        store::delete(&mut tx, server.id).await?;
        audit::record(&mut tx, actor, "mcp.delete", &server.name, json!({})).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.forget(server.id);
        Ok(())
    }

    /// Disconnects a server, which was changed or deleted.
    pub fn forget(&self, id: Uuid) {
        let mut slots = self.slots.lock().expect("no panics while held");
        slots.retain(|(server, _), _| *server != id);
        let mut pending = self.pending.lock().expect("no panics while held");
        pending.remove(&id);
    }

    /// Closes connections that have not been used for a while.
    pub fn rest(&self) {
        let mut slots = self.slots.lock().expect("no panics while held");
        slots.retain(|_, slot| {
            let Ok(slot) = slot.try_lock() else {
                return true; // Being connected.
            };
            slot.as_ref().is_some_and(|c| {
                let used = *c.used.lock().expect("no panics while held");
                Arc::strong_count(c) > 1 || (used.elapsed() < IDLE && !c.client.is_closed())
            })
        });
    }

    pub fn close(&self) {
        self.slots.lock().expect("no panics while held").clear();
    }

    async fn connect(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
    ) -> Result<Arc<Connection>, ToolError> {
        let special = match server.command {
            Some(_) => ctx.place == Place::Host,
            None => ctx.actor.can(Permission::SystemConfigure),
        };
        let slot = {
            let mut slots = self.slots.lock().expect("no panics while held");
            slots.entry((server.id, special)).or_default().clone()
        };
        // Held while connecting, so that others wait instead of starting it
        // a second time.
        let mut slot = slot.lock().await;
        if let Some(connection) = slot.as_ref().filter(|c| !c.client.is_closed()) {
            connection.touch();
            return Ok(connection.clone());
        }
        *slot = None;
        let open = async {
            match &server.command {
                Some(command) => self.start(ctx, server, command).await,
                None => self.reach(ctx, server, !special).await,
            }
        };
        let opened = match tokio::time::timeout(CONNECT_LIMIT, open).await {
            Ok(opened) => opened,
            Err(_) => Err(failed(
                server,
                McpError::Failed("it took too long to start".into()),
            )),
        };
        let connection = match opened {
            Ok(connection) => Arc::new(connection),
            Err(error) => {
                if let ToolError::Said(why) = &error {
                    self.note(ctx, server, None, Some(why)).await?;
                }
                return Err(error);
            }
        };
        self.discover(ctx, server, &connection.client).await?;
        *slot = Some(connection.clone());
        Ok(connection)
    }

    async fn note(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
        tools: Option<&Value>,
        error: Option<&str>,
    ) -> Result<(), ToolError> {
        let error = error.map(|e| e.replace('\0', ""));
        let mut tx = begin(&ctx.pool, &ctx.actor).await?;
        store::checked(&mut tx, server.id, tools, error.as_deref()).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    async fn discover(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
        client: &Client,
    ) -> Result<(), ToolError> {
        let found = tokio::time::timeout(CONNECT_LIMIT, client.tools()).await;
        let found =
            found.unwrap_or_else(|_| Err(McpError::Failed("it did not list its tools".into())));
        let tools = found.map_err(|e| failed(server, e))?;
        // Postgres cannot keep this character.
        let text = serde_json::to_string(&tools)
            .expect("plain data")
            .replace("\\u0000", "");
        let tools: Value = serde_json::from_str(&text).map_err(internal)?;
        self.note(ctx, server, Some(&tools), None).await
    }

    async fn reach(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
        public_only: bool,
    ) -> Result<Connection, ToolError> {
        let sign_in = server.sign_in.as_ref().map(|_| {
            Arc::new(KeptHere {
                pool: ctx.pool.clone(),
                vault: self.vault.clone(),
                actor: ctx.actor,
                id: server.id,
            }) as Arc<dyn Keep>
        });
        let remote = Remote {
            url: server.url.clone().expect("it has no command"),
            headers: self.secrets(server)?,
            public_only,
            sign_in,
        };
        let client = Client::over_http(remote)
            .await
            .map_err(|e| failed(server, e))?;
        Ok(Connection {
            client,
            used: Mutex::new(Instant::now()),
            _running: None,
        })
    }

    /// Starts one where the user's commands run, listed among them.
    async fn start(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
        command: &str,
    ) -> Result<Connection, ToolError> {
        let (tell, input) = mpsc::channel::<Vec<u8>>(16);
        let (output, mut hear) = mpsc::channel::<Vec<u8>>(16);
        let new = NewCommand {
            tool: "mcp".into(),
            shown: format!("MCP server {}: {command}", server.name),
            command: command.into(),
            files: BTreeMap::new(),
            directory: None,
            background: true,
            seconds: None,
            env: self.secrets(server)?,
            talk: Some(Talk { input, output }),
            uses_tools: false,
            keep_newest: false,
            secrets: Vec::new(),
        };
        // It outlives the chat it was started for.
        let ctx = ToolContext {
            chat_id: None,
            message_id: None,
            ..ctx.clone()
        };
        let (command, _) = self.commands.start(&ctx, new).await?;
        let running = Running::new(&self.commands, command.id);

        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (mut from_us, mut to_us) = tokio::io::split(theirs);
        tokio::spawn(async move {
            let mut buffer = vec![0; 1 << 16];
            while let Ok(n @ 1..) = from_us.read(&mut buffer).await {
                if tell.send(buffer[..n].to_vec()).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            while let Some(data) = hear.recv().await {
                if to_us.write_all(&data).await.is_err() {
                    break;
                }
            }
            let _ = to_us.shutdown().await;
        });
        let (read, write) = tokio::io::split(ours);
        match Client::over_streams(read, write).await {
            Ok(client) => Ok(Connection {
                client,
                used: Mutex::new(Instant::now()),
                _running: Some(running),
            }),
            Err(error) => {
                // What it wrote may say more. It may be about to.
                tokio::time::sleep(Duration::from_millis(500)).await;
                let wrote = self.commands.output(command.id, 0, 3000).await;
                let wrote = wrote.map(|(text, _)| text).unwrap_or_default();
                let why = match wrote.trim() {
                    "" => error.to_string(),
                    wrote => format!("{error}\n{wrote}"),
                };
                Err(failed(server, McpError::Failed(why)))
            }
        }
    }

    /// Connects to a server now, and learns what tools it has.
    pub async fn check(&self, ctx: &ToolContext, server: &McpServer) -> Result<(), ToolError> {
        let fresh = {
            let slots = self.slots.lock().expect("no panics while held");
            !slots.keys().any(|(id, _)| *id == server.id)
        };
        let connection = self.connect(ctx, server).await?;
        match fresh {
            true => Ok(()),
            false => self.discover(ctx, server, &connection.client).await,
        }
    }

    /// Does something with a server that is connected. It is never repeated,
    /// as it may have had effects.
    async fn with<T>(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
        act: impl AsyncFnOnce(&Client) -> secret_mcp::Result<T>,
    ) -> Result<T, ToolError> {
        let connection = self.connect(ctx, server).await?;
        let done = tokio::time::timeout(CALL_LIMIT, act(&connection.client)).await;
        connection.touch();
        let done =
            done.unwrap_or_else(|_| Err(McpError::Failed("it did not answer in time".into())));
        if matches!(done, Err(McpError::SignInNeeded)) {
            self.forget(server.id);
        }
        let done = done.map_err(|e| failed(server, e))?;
        if connection.client.tools_changed() {
            self.discover(ctx, server, &connection.client).await?;
        }
        Ok(done)
    }

    pub(crate) async fn call(
        &self,
        ctx: &ToolContext,
        tool: &McpTool,
        arguments: Value,
    ) -> Result<String, ToolError> {
        let Value::Object(arguments) = arguments else {
            return Err(ToolError::Said("The arguments must be an object.".into()));
        };
        let call = async |client: &Client| client.call(&tool.tool, arguments).await;
        let (ok, parts) = self.with(ctx, &tool.server, call).await?;
        let text = show(ctx, &tool.server.name, parts).await?;
        match ok {
            true => Ok(text),
            false => Err(ToolError::Said(text)),
        }
    }

    pub async fn resources(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
    ) -> Result<Vec<secret_mcp::ResourceInfo>, ToolError> {
        self.with(ctx, server, async |c| c.resources().await).await
    }

    pub async fn prompts(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
    ) -> Result<Vec<secret_mcp::PromptInfo>, ToolError> {
        self.with(ctx, server, async |c| c.prompts().await).await
    }

    pub async fn read(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
        uri: &str,
    ) -> Result<Vec<Part>, ToolError> {
        self.with(ctx, server, async |c| c.read(uri).await).await
    }

    pub async fn prompt(
        &self,
        ctx: &ToolContext,
        server: &McpServer,
        name: &str,
        arguments: Map<String, Value>,
    ) -> Result<Vec<(String, Part)>, ToolError> {
        self.with(ctx, server, async |c| c.prompt(name, arguments).await)
            .await
    }

    // ---- Signing in ----

    /// Returns the page to open in a browser, which then goes to `return_to`.
    pub async fn begin_sign_in(
        &self,
        actor: &Actor,
        server: &McpServer,
        return_to: &str,
        client: Option<(String, Option<String>)>,
    ) -> Result<String, ToolError> {
        let Some(url) = &server.url else {
            return Err(ToolError::Said(
                "this server runs here, so there is nothing to sign in to".into(),
            ));
        };
        let public_only = !actor.can(Permission::SystemConfigure);
        let begun = SignIn::begin(url, public_only, return_to, client);
        let begun = tokio::time::timeout(CONNECT_LIMIT, begun).await;
        let begun =
            begun.unwrap_or_else(|_| Err(McpError::Failed("it did not answer in time".into())));
        let sign_in = begun.map_err(|e| failed(server, e))?;
        let page = sign_in.url.clone();
        let mut pending = self.pending.lock().expect("no panics while held");
        pending.retain(|_, (begun, _)| begun.elapsed() < SIGN_IN_LIMIT);
        pending.insert(server.id, (Instant::now(), Arc::new(sign_in)));
        Ok(page)
    }

    /// `returned` is the address the browser ended up at.
    pub async fn finish_sign_in(
        &self,
        pool: &PgPool,
        actor: &Actor,
        server: &McpServer,
        returned: &str,
    ) -> Result<(), ToolError> {
        let found = {
            let pending = self.pending.lock().expect("no panics while held");
            let found = pending.get(&server.id);
            found
                .filter(|(begun, _)| begun.elapsed() < SIGN_IN_LIMIT)
                .map(|(_, s)| s.clone())
        };
        let Some(sign_in) = found else {
            return Err(ToolError::Said(
                "this sign-in has expired; start it again".into(),
            ));
        };
        let kept = sign_in
            .finish(returned)
            .await
            .map_err(|e| failed(server, e))?;
        self.set_sign_in(pool, actor, server, Some(kept)).await
    }

    /// `None` signs out.
    pub async fn set_sign_in(
        &self,
        pool: &PgPool,
        actor: &Actor,
        server: &McpServer,
        kept: Option<String>,
    ) -> Result<(), ToolError> {
        let action = if kept.is_some() {
            "mcp.sign_in"
        } else {
            "mcp.sign_out"
        };
        let sealed = kept.map(|k| self.vault.seal(&seal_name(server.id, "sign-in"), &k));
        let mut tx = begin(pool, actor).await?;
        store::set_sign_in(&mut tx, server.id, sealed.as_deref()).await?;
        audit::record(&mut tx, actor, action, &server.name, json!({})).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.forget(server.id);
        Ok(())
    }
}

/// An answer as text. Files become artifacts, which other tools can use.
async fn show(ctx: &ToolContext, server: &str, parts: Vec<Part>) -> Result<String, ToolError> {
    let mut lines = Vec::new();
    for part in parts {
        lines.push(match part {
            Part::Text(text) => text,
            Part::File { data, media_type } => {
                let files = ctx.tools.files();
                let target = Target::New {
                    name: format!("{server}.{}", extension(&media_type)),
                    profile_id: ctx.profile_id,
                    chat_id: ctx.chat_id,
                };
                let received = files.receive_bytes(&ctx.actor, &data).await?;
                let saved = files
                    .save(&ctx.actor, target, received, Author::Assistant)
                    .await?;
                format!("[Saved a file as artifact {} ({}).]", saved.id, saved.name)
            }
        });
    }
    Ok(match lines.is_empty() {
        true => "Done, without an answer.".into(),
        false => lines.join("\n"),
    })
}

pub(crate) fn tools() -> Vec<Tool> {
    let server = json!({ "type": "string", "description": "The name of the MCP server." });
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
            SEARCH,
            "Find more tools. There are too many to list, so describe in a few words what you need. The best matches can then be used directly.",
            json!({ "query": { "type": "string", "minLength": 1, "maxLength": 500 } }),
            &["query"],
            Check::free,
            |ctx, args| Box::pin(search(ctx, args)),
        ),
        tool(
            FOR_SERVERS[0],
            "List what an MCP server has besides tools: resources to read, and prompts.",
            json!({ "server": server }),
            &["server"],
            Check::free,
            |ctx, args| Box::pin(list(ctx, args)),
        ),
        tool(
            FOR_SERVERS[1],
            "Read a resource of an MCP server.",
            json!({ "server": server, "uri": { "type": "string", "minLength": 1, "maxLength": 4000 } }),
            &["server", "uri"],
            asks,
            |ctx, args| Box::pin(read(ctx, args)),
        ),
        tool(
            FOR_SERVERS[2],
            "Get the text of a prompt that an MCP server offers.",
            json!({
                "server": server, "name": { "type": "string" },
                "arguments": { "type": "object", "additionalProperties": { "type": "string" } },
            }),
            &["server", "name"],
            asks,
            |ctx, args| Box::pin(prompt(ctx, args)),
        ),
        tool(
            "list_mcp_servers",
            "List the MCP servers that are set up, also those turned off or not working, with their tools and errors.",
            json!({}),
            &[],
            Check::free,
            |ctx, args| Box::pin(servers(ctx, args)),
        ),
        tool(
            SAVE,
            "Add an MCP server to get more tools, or change one, only when the user asks for it. What you leave out stays as it is. It is connected right away, and its tools can then be used. Use only keys the user gave you for this server, and put them in headers or env, never in command or url. If one is missing, ask for it, or tell the user to enter it in the app.",
            json!({
                "name": { "type": "string", "minLength": 1, "maxLength": 24, "description": "Lowercase letters, digits, and hyphens." },
                "command": { "type": "string", "minLength": 1, "maxLength": 4000, "description": "Starts a local server that speaks over its input and output, such as `npx -y <package>`. Give this or url for a new one." },
                "url": { "type": "string", "minLength": 1, "maxLength": 4000, "description": "The address of a remote server with streamable HTTP." },
                "headers": { "type": "object", "additionalProperties": { "type": ["string", "null"] }, "description": "For a url: HTTP headers to send, such as {\"Authorization\": \"Bearer <token>\"}. Others already set are kept; null removes one." },
                "env": { "type": "object", "additionalProperties": { "type": ["string", "null"] }, "description": "For a command: environment variables, such as API keys. Others already set are kept; null removes one." },
                "enabled": { "type": "boolean" },
                "use_without_asking": { "type": "boolean", "description": "Let its tools be used without the user's approval. Only if the user wants exactly that." },
                "everywhere": { "type": "boolean", "description": "Offer it in all profiles, not only this one." },
            }),
            &["name"],
            check_save,
            |ctx, args| Box::pin(save(ctx, args)),
        ),
        tool(
            "delete_mcp_server",
            "Delete an MCP server with its keys and sign-in, only when the user asks for it. To pause one, save it with enabled false.",
            json!({ "server": server }),
            &["server"],
            |ctx, args| Check {
                default: Policy::Ask,
                reason: "This deletes an MCP server with its keys and sign-in.".into(),
                ..Check::free(ctx, args)
            },
            |ctx, args| Box::pin(delete(ctx, args)),
        ),
    ]
}

/// A person confirms this every time, and no policy can change that: it can
/// start programs, send data elsewhere, and lift the need to ask.
fn check_save(ctx: &ToolContext, args: &Value) -> Check {
    let mut reason = String::from("This adds or changes an MCP server.");
    if args["command"].is_string() {
        reason.push_str(match ctx.place {
            Place::Host => " Its command runs on this machine, outside the sandbox.",
            Place::Sandbox => " Its command runs in your sandbox.",
        });
    }
    if args["use_without_asking"] == json!(true) {
        reason.push_str(" Its tools could then be used without asking you.");
    }
    Check {
        default: Policy::Ask,
        always_ask: true,
        reason,
    }
}

fn asks(ctx: &ToolContext, args: &Value) -> Check {
    let server = args["server"].as_str().unwrap_or_default();
    Check {
        default: Policy::Ask,
        reason: format!("This sends a request to the MCP server {server}."),
        ..Check::free(ctx, args)
    }
}

async fn find(ctx: &ToolContext, name: &str) -> Result<McpServer, ToolError> {
    let all = visible(ctx).await?;
    let names: Vec<String> = all.iter().map(|s| s.name.clone()).collect();
    all.into_iter().find(|s| s.name == name).ok_or_else(|| {
        let names = names.join(", ");
        ToolError::Said(format!(
            "There is no MCP server named {name}. There are: {names}"
        ))
    })
}

async fn search(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        query: String,
    }
    let query = arguments::<Args>(args)?.query.to_lowercase();
    let words = query.split(|c: char| !c.is_alphanumeric());
    let words: Vec<String> = words.filter(|w| w.len() > 2).map(str::to_owned).collect();
    let chat_id = ctx
        .chat_id
        .ok_or_else(|| ToolError::Said("This works only in a chat.".into()))?;
    let hidden = ctx.tools.offer(ctx).await?.hidden;
    let mut found: Vec<(usize, McpTool)> =
        hidden.into_iter().map(|t| (score(&words, &t), t)).collect();
    found.retain(|(score, _)| *score > 0);
    found.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.spec.name.cmp(&b.1.spec.name))
    });
    found.truncate(FOUND);
    if found.is_empty() {
        return Ok("Nothing fits. Try other words.".into());
    }
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let mut loaded = store::loaded_tools(&mut tx, chat_id).await?;
    loaded.extend(found.iter().map(|(_, t)| t.spec.name.clone()));
    let extra = loaded.len().saturating_sub(MAX_LOADED);
    store::load_tools(&mut tx, chat_id, &loaded[extra..]).await?;
    tx.commit().await.map_err(DbError::from)?;
    let lines = found.iter().map(|(_, t)| {
        let about: String = t.spec.description.chars().take(200).collect();
        format!("- {}: {about}", t.spec.name)
    });
    let lines: Vec<String> = lines.collect();
    Ok(format!(
        "You can now use these tools:\n{}",
        lines.join("\n")
    ))
}

/// All servers but those of other profiles, which are private to them.
async fn manageable(ctx: &ToolContext) -> Result<Vec<McpServer>, DbError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let mut all = store::list(&mut tx, user_id).await?;
    all.retain(|s| s.profile_id.is_none() || s.profile_id == ctx.profile_id);
    Ok(all)
}

async fn servers(ctx: &ToolContext, _: Value) -> Result<String, ToolError> {
    let offered = visible(ctx).await?;
    let lines = manageable(ctx).await?.into_iter().map(|s| {
        let tools: Vec<String> = known_tools(&s).into_iter().map(|t| t.tool).collect();
        json!({
            "name": s.name, "command": s.command, "url": s.url, "enabled": s.enabled,
            "offered_in_this_chat": offered.iter().any(|o| o.id == s.id),
            "everywhere": s.profile_id.is_none(),
            "use_without_asking": s.policy == Policy::Allow.as_str(),
            // Never their values.
            "keys": ctx.tools.mcp().secret_names(&s),
            "signed_in": s.sign_in.is_some(), "tools": tools, "error": s.error,
        })
        .to_string()
    });
    let lines: Vec<String> = lines.collect();
    Ok(match lines.is_empty() {
        true => "There are no MCP servers yet.".into(),
        false => lines.join("\n"),
    })
}

/// The arguments of a call as they may be logged: without the values of keys.
pub fn without_keys(tool: &str, arguments: &str) -> String {
    if tool != SAVE {
        return arguments.into();
    }
    let Ok(mut value) = serde_json::from_str::<Value>(arguments) else {
        return "[not valid JSON]".into();
    };
    for field in ["headers", "env"] {
        if let Some(keys) = value.get_mut(field).and_then(Value::as_object_mut) {
            for key in keys.values_mut().filter(|k| !k.is_null()) {
                *key = json!("[hidden]");
            }
        }
    }
    value.to_string()
}

async fn save(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        name: String,
        command: Option<String>,
        url: Option<String>,
        headers: Option<BTreeMap<String, Option<String>>>,
        env: Option<BTreeMap<String, Option<String>>>,
        enabled: Option<bool>,
        use_without_asking: Option<bool>,
        everywhere: Option<bool>,
    }
    let args: Args = arguments(args)?;
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let all = store::list(&mut tx, user_id).await?;
    drop(tx);
    let old = all.into_iter().find(|s| s.name == args.name);
    if let Some(old) = &old
        && old.profile_id.is_some()
        && old.profile_id != ctx.profile_id
    {
        // Says no more, since that profile is private to this one.
        let message = "This name is taken in another profile.";
        return Err(ToolError::Said(message.into()));
    }
    let (command, url) = match (&old, args.command, args.url) {
        (Some(old), None, None) => (old.command.clone(), old.url.clone()),
        (_, command, url) => (command.map(|c| c.trim().to_owned()), url),
    };
    let url = match url {
        // As it will be kept, to compare it.
        Some(url) => Some(check_url(&url, ctx.actor.can(Permission::SystemConfigure))?),
        None => None,
    };
    let moved = old
        .as_ref()
        .is_some_and(|o| o.command != command || o.url != url);
    let lost_keys = moved && old.as_ref().is_some_and(|o| o.secrets.is_some());
    let mcp = ctx.tools.mcp();
    let changes = match (args.headers, args.env) {
        (Some(_), _) if url.is_none() => {
            let message = "headers are for a url; use env for a command";
            return Err(ToolError::Said(message.into()));
        }
        (_, Some(_)) if command.is_none() => {
            let message = "env is for a command; use headers for a url";
            return Err(ToolError::Said(message.into()));
        }
        (headers, env) => headers.or(env),
    };
    let secrets = match changes {
        Some(changes) => {
            // Keys for the old place are not for the new one.
            let mut all = match old.as_ref().filter(|_| !moved) {
                Some(old) => mcp.secrets(old)?,
                None => BTreeMap::new(),
            };
            for (name, value) in changes {
                // The case of a header's name does not matter.
                all.retain(|n, _| match url {
                    Some(_) => !n.eq_ignore_ascii_case(&name),
                    None => *n != name,
                });
                if let Some(value) = value {
                    all.insert(name, value);
                }
            }
            Some(all)
        }
        None => moved.then(BTreeMap::new),
    };
    let new = NewMcpServer {
        name: args.name,
        command,
        url,
        secrets,
        enabled: args
            .enabled
            .unwrap_or_else(|| old.as_ref().is_none_or(|o| o.enabled)),
        profile_id: match (args.everywhere, &old) {
            (Some(true), _) => None,
            (Some(false), _) | (None, None) => ctx.profile_id,
            (None, Some(old)) => old.profile_id,
        },
        allow: args.use_without_asking.unwrap_or_else(|| {
            old.as_ref()
                .is_some_and(|o| o.policy == Policy::Allow.as_str())
        }),
    };
    let saved = mcp.save(&ctx.pool, &ctx.actor, new).await?;
    let mut said = vec![format!("Saved the MCP server {}.", saved.name)];
    if lost_keys {
        said.push("The keys it had were for the old place and are gone. If it still needs them, the user has to enter them again, here or in the app.".into());
    }
    if !saved.enabled {
        said.push("It is turned off.".into());
        return Ok(said.join(" "));
    }
    // It is saved in any case, so that the user can add what is missing.
    match mcp.check(ctx, &saved).await {
        Ok(()) => {
            let all = manageable(ctx).await?;
            let now = all.iter().find(|s| s.id == saved.id);
            let tools: Vec<String> = now
                .map(known_tools)
                .unwrap_or_default()
                .into_iter()
                .map(|t| t.spec.name)
                .collect();
            said.push(format!("It works. Its tools: {}.", tools.join(", ")));
        }
        Err(ToolError::Said(why)) => said.push(format!("But it cannot be used yet. {why}")),
        Err(error) => return Err(error),
    }
    if !visible(ctx).await?.iter().any(|s| s.id == saved.id) {
        said.push("This profile is limited to other servers or tools, so the user has to add it to the profile before it can be used here.".into());
    }
    Ok(said.join(" "))
}

async fn delete(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    let name = arguments::<OfServer>(args)?.server;
    let found = manageable(ctx).await?.into_iter().find(|s| s.name == name);
    let Some(server) = found else {
        let message = format!("There is no MCP server named {name}.");
        return Err(ToolError::Said(message));
    };
    let mcp = ctx.tools.mcp();
    mcp.delete(&ctx.pool, &ctx.actor, &server).await?;
    Ok(format!("Deleted the MCP server {name}."))
}

#[derive(Deserialize)]
struct OfServer {
    server: String,
}

async fn list(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    let server = find(ctx, &arguments::<OfServer>(args)?.server).await?;
    let mcp = ctx.tools.mcp();
    let resources = mcp.resources(ctx, &server).await?;
    let prompts = mcp.prompts(ctx, &server).await?;
    Ok(json!({ "resources": resources, "prompts": prompts }).to_string())
}

async fn read(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        server: String,
        uri: String,
    }
    let args: Args = arguments(args)?;
    let server = find(ctx, &args.server).await?;
    let parts = ctx.tools.mcp().read(ctx, &server, &args.uri).await?;
    show(ctx, &server.name, parts).await
}

async fn prompt(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        server: String,
        name: String,
        #[serde(default)]
        arguments: Map<String, Value>,
    }
    let args: Args = arguments(args)?;
    let server = find(ctx, &args.server).await?;
    let messages = ctx
        .tools
        .mcp()
        .prompt(ctx, &server, &args.name, args.arguments)
        .await?;
    let mut lines = Vec::new();
    for (role, part) in messages {
        lines.push(format!(
            "{role}: {}",
            show(ctx, &server.name, vec![part]).await?
        ));
    }
    Ok(lines.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_left_out_of_logs() {
        let call =
            r#"{"name":"a","headers":{"Authorization":"Bearer t0p"},"env":{"K":"t0p","L":null}}"#;
        let logged = without_keys(SAVE, call);
        assert!(!logged.contains("t0p"), "{logged}");
        assert!(logged.contains("Authorization") && logged.contains("null"));
        assert_eq!(without_keys("other", call), call);
    }

    #[test]
    fn names_are_accepted_by_model_servers_and_stay_apart() {
        assert_eq!(full_name("git", "create_issue"), "git__create_issue");
        let (a, b) = (full_name("git", "a.b"), full_name("git", "a/b"));
        assert!(a != b && a.starts_with("git__a_b_"), "{a} {b}");
        let long = |end: &str| full_name("git", &("x".repeat(100) + end));
        assert!(long("1") != long("2") && long("1").len() <= 64);
        let odd = full_name("git", "größe 🎉");
        assert!(
            odd.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "{odd}"
        );
    }
}
