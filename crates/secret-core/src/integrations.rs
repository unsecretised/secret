//! Programs and services of others that Secret works with, and whether each
//! can be used.

use secret_db::mcp::McpServer;
use secret_db::{DbError, audit, begin};
use secret_settings::SettingsService;
use secret_tools::{
    NewMcpServer, Place, Programs, ToolError, Tunnel, calendar, claude_code, programs, reminders,
    tangled, tunnel,
};
use secret_types::{Actor, Permission};
use serde_json::{Value, json};

use crate::approvals::explain;
use crate::engine::Engine;
use crate::{CoreError, Result};

/// Its MCP server has this name, and one of these addresses.
const GITHUB: &str = "github";
const GITHUB_PROGRAM: &str = "github-mcp-server";
const GITHUB_URL: &str = "https://api.githubcopilot.com/mcp/";

pub struct Integration {
    pub name: &'static str,
    /// It is set up on this machine, and this user may use it.
    pub available: bool,
    /// This user has connected an account. `None` if there is nothing to
    /// connect.
    pub connected: Option<bool>,
    /// What is missing, or how it is used.
    pub detail: String,
}

/// Whether it is one that Secret made, and not the user's own.
fn is_ours(server: &McpServer) -> bool {
    let command = server.command.as_deref().unwrap_or_default();
    server.url.as_deref() == Some(GITHUB_URL) || command.ends_with("/github-mcp-server' stdio")
}

/// Looks at each program again. Tools that need one that does not work
/// are not offered until it does.
pub async fn check_programs(programs: &Programs, settings: &SettingsService) {
    let missing = |name: &str| match programs.find(name) {
        Some(_) => None,
        None => Some(format!("{name} is not installed")),
    };
    programs.set_off(tangled::PROGRAM, missing(tangled::PROGRAM));
    let mut claude = missing(claude_code::PROGRAM);
    if claude.is_none() {
        claude = match claude_is_signed_in(programs).await {
            Some(true) => None,
            Some(false) => Some("Claude Code is not signed in; run `claude auth login`".into()),
            None => Some("Claude Code did not say whether it is signed in".into()),
        };
    }
    programs.set_off(claude_code::PROGRAM, claude);
    let mut off = missing(tunnel::PROGRAM);
    if off.is_none() {
        off = match Tunnel::new(settings).await {
            Ok(tunnel) if tunnel.has_config() => None,
            _ => Some("the file in the setting tunnel.config is not there".into()),
        };
    }
    programs.set_off(tunnel::PROGRAM, off);
}

async fn claude_is_signed_in(programs: &Programs) -> Option<bool> {
    let mut command = programs.command(claude_code::PROGRAM).ok()?;
    command.args(["auth", "status"]);
    let said = programs::run(command, "", 20).await.ok()?;
    let status: Value = serde_json::from_str(&said.out).ok()?;
    status["loggedIn"].as_bool()
}

impl Engine {
    /// Finishes or takes back a change of the tunnel that was cut off.
    pub(crate) async fn settle_tunnel(&self) {
        let (tools, settings) = (&self.0.tools, &self.0.settings);
        match tunnel::settle(tools.programs(), settings, tools.commands().data()).await {
            Ok(None) => {}
            Ok(Some(what)) => tracing::warn!("a change of the tunnel was cut off: {what}"),
            Err(error) => {
                let why = match error {
                    ToolError::Said(why) => why,
                    ToolError::Internal(error) => error.to_string(),
                };
                tracing::error!(
                    why,
                    "could not look after a change of the tunnel that was cut off"
                );
            }
        }
    }

    /// See [`check_programs`].
    pub async fn check_programs(&self) {
        check_programs(self.tools().programs(), &self.0.settings).await;
    }

    pub async fn integrations(&self, actor: &Actor) -> Result<Vec<Integration>> {
        self.check_programs().await;
        let programs = self.tools().programs();
        let on_host = self.context(actor, None).await?.place == Place::Host;
        let servers = self.mcp_servers(actor).await?;
        let github = servers.iter().find(|s| s.name == GITHUB);
        let connected = self.tools().tangled().is_connected(actor);
        let or = |why: Option<String>, detail: &str| (why.is_none(), why.unwrap_or(detail.into()));
        let not_here = "only for people whose code runs on this machine";

        let mut all = Vec::new();
        let mut add = |name, connected, (available, detail)| {
            all.push(Integration {
                name,
                available,
                connected,
                detail,
            });
        };
        let local = on_host && programs.find(GITHUB_PROGRAM).is_some();
        let how = if local {
            "uses github-mcp-server on this machine"
        } else {
            "uses GitHub's own MCP server"
        };
        let how = match github.and_then(|s| s.error.as_ref()) {
            Some(error) => format!("does not work: {error}"),
            None => how.into(),
        };
        add(GITHUB, Some(github.is_some()), (true, how));
        let how = match (connected, on_host) {
            (true, _) => "uses your own account",
            (false, true) => "uses the account of this machine, if it is signed in there",
            (false, false) => "can read public issues; connect your account to change any",
        };
        add(
            "tangled",
            Some(connected),
            or(programs.why_off(tangled::PROGRAM), how),
        );
        let why = match on_host {
            true => programs.why_off(claude_code::PROGRAM),
            false => Some(not_here.into()),
        };
        add(
            "claude_code",
            None,
            or(why, "uses the Claude account of this machine"),
        );
        let why = match on_host {
            true => calendar::problem(programs).await,
            false => Some(not_here.into()),
        };
        add("calendar", None, or(why, "uses the calendars of this Mac"));
        let why = match on_host {
            true => reminders::problem(programs).await,
            false => Some(not_here.into()),
        };
        add("reminders", None, or(why, "uses the reminders of this Mac"));
        let admin = on_host && actor.can(Permission::SystemConfigure);
        let why = match admin {
            true => programs.why_off(tunnel::PROGRAM),
            false => Some("only for admins whose code runs on this machine".into()),
        };
        let up = why.is_none()
            && match Tunnel::new(&self.0.settings).await {
                Ok(tunnel) => tunnel.is_up().await,
                Err(_) => false,
            };
        let how = if up {
            "the tunnel is up"
        } else {
            "the tunnel is not up"
        };
        add("cloudflare_tunnel", None, or(why, how));
        let push = self.push_status().await?;
        let why = Some(push.missing).filter(|m| !m.is_empty());
        let why = why.map(|m| format!("missing: {}", m.join(", ")));
        add("push", None, or(why, "is set up"));
        Ok(all)
    }

    /// With a personal access token. Whoever may use this machine gets the
    /// program on it, others GitHub's own server.
    pub async fn connect_github(&self, actor: &Actor, token: &str) -> Result<McpServer> {
        let token = token.trim();
        if token.len() < 20 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(CoreError::Invalid(
                "token must be a GitHub personal access token".into(),
            ));
        }
        let servers = self.mcp_servers(actor).await?;
        if servers.iter().any(|s| s.name == GITHUB && !is_ours(s)) {
            let text = "you already have an MCP server named github; delete or rename it first";
            return Err(CoreError::Invalid(text.into()));
        }
        let on_host = self.context(actor, None).await?.place == Place::Host;
        let program = self.tools().programs().find(GITHUB_PROGRAM);
        let program = program.filter(|p| on_host && !p.to_string_lossy().contains('\''));
        let (command, url, secret) = match program {
            Some(path) => (
                Some(format!("'{}' stdio", path.display())),
                None,
                ("GITHUB_PERSONAL_ACCESS_TOKEN", token.to_owned()),
            ),
            None => (
                None,
                Some(GITHUB_URL.to_owned()),
                ("Authorization", format!("Bearer {token}")),
            ),
        };
        let new = NewMcpServer {
            name: GITHUB.into(),
            command,
            url,
            secrets: Some([(secret.0.to_owned(), secret.1)].into()),
            enabled: true,
            profile_id: None,
            allow: false,
        };
        self.save_mcp_server(actor, new).await?;
        self.check_mcp_server(actor, GITHUB).await
    }

    pub async fn disconnect_github(&self, actor: &Actor) -> Result<()> {
        let server = self.mcp_server(actor, GITHUB).await;
        match server {
            Ok(server) if is_ours(&server) => self.delete_mcp_server(actor, GITHUB).await,
            _ => Err(CoreError::NotFound("GitHub account")),
        }
    }

    /// Returns where to sign in.
    pub async fn begin_tangled_sign_in(&self, actor: &Actor, handle: &str) -> Result<String> {
        let begun = self.tools().tangled().begin_sign_in(actor, handle).await;
        begun.map_err(explain)
    }

    pub async fn finish_tangled_sign_in(&self, actor: &Actor, address: &str) -> Result<()> {
        let done = self.tools().tangled().finish_sign_in(actor, address).await;
        done.map_err(explain)?;
        self.note_tangled(actor, "tangled.connect").await
    }

    pub async fn disconnect_tangled(&self, actor: &Actor) -> Result<()> {
        if !self.tools().tangled().is_connected(actor) {
            return Err(CoreError::NotFound("Tangled account"));
        }
        let done = self.tools().tangled().sign_out(actor).await;
        done.map_err(explain)?;
        self.note_tangled(actor, "tangled.disconnect").await
    }

    async fn note_tangled(&self, actor: &Actor, what: &str) -> Result<()> {
        let mut tx = begin(&self.0.pool, actor).await?;
        audit::record(&mut tx, actor, what, "", json!({})).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }
}
