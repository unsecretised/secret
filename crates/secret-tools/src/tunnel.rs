//! The configuration of this machine's Cloudflare Tunnel. A change is checked,
//! put in place, and taken back if the tunnel does not come up again.

use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use secret_db::{DbError, audit, begin};
use secret_settings::{SettingsService, keys};
use secret_types::Permission;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::commands::{internal, make_folder};
use crate::programs::{self, Programs};
use crate::{Check, Place, Policy, Tool, ToolContext, ToolError, arguments};

pub const PROGRAM: &str = "cloudflared";
pub(crate) const NAMES: [&str; 2] = ["read_tunnel", "edit_tunnel"];

fn said(text: impl Into<String>) -> ToolError {
    ToolError::Said(text.into())
}

/// Only for those who may change this machine anyway.
pub(crate) fn may_use(ctx: &ToolContext) -> bool {
    ctx.place == Place::Host && ctx.actor.can(Permission::SystemConfigure)
}

/// Where everything is.
#[derive(Clone)]
pub struct Tunnel {
    config: PathBuf,
    agent: String,
    health: String,
    /// How many seconds it may take to come up.
    patience: u64,
}

impl Tunnel {
    pub async fn new(settings: &SettingsService) -> Result<Tunnel, ToolError> {
        let get = async |key| settings.system(key).await.map_err(internal);
        let text = |value: Value| value.as_str().expect("validated as text").to_owned();
        let config = text(get(keys::TUNNEL_CONFIG).await?);
        let config = match (config.strip_prefix("~/"), std::env::home_dir()) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => config.into(),
        };
        Ok(Tunnel {
            config,
            agent: text(get(keys::TUNNEL_AGENT).await?),
            health: format!("http://127.0.0.1:{}/ready", get(keys::TUNNEL_PORT).await?),
            patience: get(keys::TUNNEL_PATIENCE)
                .await?
                .as_u64()
                .expect("validated as an integer"),
        })
    }

    pub fn has_config(&self) -> bool {
        self.config.is_file()
    }

    pub async fn is_up(&self) -> bool {
        let client = reqwest::Client::builder().no_proxy();
        let Ok(client) = client.timeout(Duration::from_secs(3)).build() else {
            return false;
        };
        let answer = client.get(&self.health).send().await;
        answer.is_ok_and(|a| a.status().is_success())
    }

    fn read(&self) -> Result<String, ToolError> {
        let text = std::fs::read_to_string(&self.config);
        text.map_err(|e| said(format!("{} cannot be read: {e}", self.config.display())))
    }

    async fn check(&self, programs: &Programs, config: &Path) -> Result<(), ToolError> {
        let mut command = programs.command(PROGRAM)?;
        command.args(["tunnel", "--config"]).arg(config);
        command.args(["ingress", "validate"]);
        let said = programs::run(command, "", 30).await?;
        said.or_complain("cloudflared").map(drop)
    }

    /// Starts it again, and says whether it came up.
    async fn restart(&self, programs: &Programs) -> Result<(), ToolError> {
        let me = std::fs::metadata(self.config.parent().unwrap_or(&self.config));
        let me = std::os::unix::fs::MetadataExt::uid(&me.map_err(internal)?);
        let mut command = programs.command("launchctl")?;
        command.args(["kickstart", "-k", &format!("gui/{me}/{}", self.agent)]);
        let said = programs::run(command, "", 30).await?;
        said.or_complain("launchctl")?;
        // Not only for a moment.
        let mut good = 0;
        for _ in 0..self.patience {
            tokio::time::sleep(Duration::from_secs(1)).await;
            good = if self.is_up().await { good + 1 } else { 0 };
            if good == 3 {
                return Ok(());
            }
        }
        Err(self::said(format!(
            "the tunnel was not up again after {} seconds",
            self.patience
        )))
    }

    /// Replaces the file at once, so that no one ever reads half of it.
    fn write(&self, text: &str) -> std::io::Result<()> {
        let mode = std::fs::metadata(&self.config)?.permissions().mode();
        let new = self.config.with_extension("secret-new");
        let _ = std::fs::remove_file(&new);
        let options = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new);
        let mut file = options?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        std::fs::rename(new, &self.config)
    }
}

/// Why it did not come up again.
fn reason(error: ToolError) -> String {
    match error {
        ToolError::Said(why) => why,
        ToolError::Internal(error) => {
            tracing::error!(%error, "could not restart the tunnel");
            "it could not be restarted".into()
        }
    }
}

/// Noted while a change is made, for the next start if this one ends here.
#[derive(Serialize, Deserialize)]
struct Pending {
    config: PathBuf,
    /// What was there before.
    backup: PathBuf,
    old: String,
    new: String,
}

const PENDING: &str = "tunnel/pending.json";

/// If a change was cut off, sees it through, or takes it back if the tunnel
/// does not work with it. Returns what was done.
pub async fn settle(
    programs: &Programs,
    settings: &SettingsService,
    data: &Path,
) -> Result<Option<String>, ToolError> {
    let path = data.join(PENDING);
    let _one = programs.0.tunnel.lock().await;
    let text = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        text => text.map_err(internal)?,
    };
    let pending: Pending = serde_json::from_slice(&text).map_err(internal)?;
    let mut tunnel = Tunnel::new(settings).await?;
    tunnel.config = pending.config;
    let now = version(&tunnel.read()?);
    let done = if now == pending.new {
        // It may still run with the old one.
        match tunnel.restart(programs).await {
            Ok(()) => "it is in place, and the tunnel is up".to_owned(),
            Err(error) => {
                let why = reason(error);
                let old = std::fs::read_to_string(&pending.backup).map_err(internal)?;
                tunnel.write(&old).map_err(internal)?;
                match tunnel.restart(programs).await {
                    Ok(()) => format!("it was undone, because {why}; the tunnel is up as before"),
                    Err(_) => {
                        format!("it was undone, because {why}, but the tunnel is still not up")
                    }
                }
            }
        }
    } else if now == pending.old {
        // It may have been on its way back.
        let up = tunnel.is_up().await || tunnel.restart(programs).await.is_ok();
        format!(
            "the old configuration is in place, and the tunnel is {}",
            if up { "up" } else { "not up" }
        )
    } else {
        "someone has changed the configuration since, so it was left as it is".to_owned()
    };
    std::fs::remove_file(path).map_err(internal)?;
    Ok(Some(done))
}

fn version(text: &str) -> String {
    let hash = Sha256::digest(text.as_bytes());
    hash.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// Lines that are not part of a list or a comment, such as which tunnel it is
/// and where its key is.
fn fixed(text: &str) -> Vec<&str> {
    let lines = text.lines().map(str::trim_end);
    lines
        .filter(|l| !l.is_empty() && !l.starts_with([' ', '\t', '-', '#']))
        .collect()
}

pub(crate) fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: NAMES[0],
            description: "Read the configuration of this machine's Cloudflare Tunnel, which says which host names lead to which local services, and whether the tunnel is up.",
            properties: json!({}),
            required: &[],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(read(ctx, args)),
        },
        Tool {
            name: NAMES[1],
            description: "Change which host names of this machine's Cloudflare Tunnel lead where, by replacing text in its configuration. Read it first. The last rule must stay the one for everything else. The change is checked, and undone if the tunnel does not come up again.",
            properties: json!({
                "version": { "type": "string", "description": "From read_tunnel." },
                "old_text": { "type": "string", "minLength": 1, "description": "Must be there exactly once." },
                "new_text": { "type": "string" },
                "new_host_names": {
                    "type": "array", "maxItems": 10, "description": "Host names to add to Cloudflare's DNS, leading to this tunnel.",
                    "items": { "type": "string", "pattern": "^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$" },
                },
            }),
            required: &["version", "old_text", "new_text"],
            uses_memory: false,
            runs_code: false,
            check: |_, _| {
                Check {
                default: Policy::Ask,
                always_ask: true,
                reason: "This replaces old_text with new_text in the configuration of your Cloudflare Tunnel and restarts it. All sites behind it, maybe Secret too, are away for some seconds. A new rule can make a local service public.".into(),
            }
            },
            run: |ctx, args| Box::pin(edit(ctx, args)),
        },
    ]
}

async fn read(ctx: &ToolContext, _: Value) -> Result<String, ToolError> {
    if !may_use(ctx) {
        return Err(said("Only admins can see this."));
    }
    let tunnel = Tunnel::new(&ctx.settings).await?;
    let text = tunnel.read()?;
    let up = if tunnel.is_up().await { "up" } else { "not up" };
    let version = version(&text);
    Ok(format!(
        "The tunnel is {up}. Version {version} of its configuration:\n{text}"
    ))
}

#[derive(Deserialize)]
struct Edit {
    version: String,
    old_text: String,
    new_text: String,
    #[serde(default)]
    new_host_names: Vec<String>,
}

async fn edit(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    let args: Edit = arguments(args)?;
    if !may_use(ctx) {
        return Err(said("Only admins can do this."));
    }
    // Once begun, it goes on to its end, whatever becomes of the chat.
    let ctx = ctx.clone();
    let work = tokio::spawn(async move { apply(&ctx, args).await });
    work.await.map_err(internal)?
}

/// Goes back to `old` if the tunnel does not come up with `new`.
async fn put_in_place(
    programs: &Programs,
    tunnel: &Tunnel,
    old: &str,
    new: &str,
) -> Result<(), ToolError> {
    tunnel.write(new).map_err(internal)?;
    if let Err(error) = tunnel.restart(programs).await {
        let why = reason(error);
        tunnel.write(old).map_err(internal)?;
        return Err(said(match tunnel.restart(programs).await {
            Ok(()) => format!("The change was undone, because {why}. The tunnel is up as before."),
            Err(_) => format!(
                "The change was undone, because {why}. But the tunnel is still not up. The user must look at it."
            ),
        }));
    }
    Ok(())
}

async fn apply(ctx: &ToolContext, edit: Edit) -> Result<String, ToolError> {
    let programs = ctx.tools.programs();
    let _one = programs.0.tunnel.lock().await;
    let mut tunnel = Tunnel::new(&ctx.settings).await?;
    // If it is a link, the file it leads to is changed.
    tunnel.config = tunnel.config.canonicalize().map_err(internal)?;
    let old = tunnel.read()?;
    if version(&old) != edit.version {
        return Err(said(
            "The configuration has changed since you read it. Read it again.",
        ));
    }
    let count = old.matches(&edit.old_text).count();
    if count != 1 {
        return Err(said(format!("old_text is there {count} times, not once.")));
    }
    let new = old.replacen(&edit.old_text, &edit.new_text, 1);
    if fixed(&old) != fixed(&new) {
        return Err(said(
            "Only the rules can be changed, not which tunnel this is or any other option.",
        ));
    }
    let named = |host: &String| {
        let line = format!("hostname: {host}");
        new.lines()
            .any(|l| l.trim().trim_start_matches("- ") == line)
    };
    if let Some(host) = edit.new_host_names.iter().find(|h| !named(h)) {
        return Err(said(format!(
            "{host} is in new_host_names, but there is no rule for it."
        )));
    }
    if !tunnel.is_up().await {
        return Err(said(
            "The tunnel is not up now, so it could not be told whether the change works. Nothing was changed.",
        ));
    }

    let backups = ctx.tools.commands().data().join("tunnel");
    make_folder(&backups).map_err(internal)?;
    let candidate = backups.join("candidate.yml");
    std::fs::write(&candidate, &new).map_err(internal)?;
    let valid = tunnel.check(programs, &candidate).await;
    let _ = std::fs::remove_file(&candidate);
    valid?;
    let backup = backups.join(format!("{}.yml", Uuid::now_v7()));
    std::fs::write(&backup, &old).map_err(internal)?;

    let detail = json!({ "old_text": edit.old_text, "new_text": edit.new_text, "backup": backup, "new_host_names": edit.new_host_names });
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    audit::record(&mut tx, &ctx.actor, "tunnel.edit", &edit.version, detail).await?;
    tx.commit().await.map_err(DbError::from)?;

    let pending = Pending {
        config: tunnel.config.clone(),
        backup,
        old: version(&old),
        new: version(&new),
    };
    let note = ctx.tools.commands().data().join(PENDING);
    std::fs::write(&note, json!(pending).to_string()).map_err(internal)?;
    let result = put_in_place(programs, &tunnel, &old, &new).await;
    // Kept if even going back failed, so that the next start tries again.
    if !matches!(result, Err(ToolError::Internal(_))) {
        std::fs::remove_file(note).map_err(internal)?;
    }
    result?;

    let mut text = String::from("Done. The tunnel is up with the new configuration.");
    let id = new.lines().find_map(|l| l.strip_prefix("tunnel:"));
    let id = id
        .map(|id| id.trim().trim_matches(['"', '\'']))
        .unwrap_or_default();
    for host in &edit.new_host_names {
        let mut command = programs.command(PROGRAM)?;
        command.args(["tunnel", "route", "dns", id, host]);
        let added = programs::run(command, "", 60).await;
        match added.and_then(|said| said.or_complain("cloudflared")) {
            Ok(_) => text += &format!("\n{host} was added to the DNS."),
            Err(ToolError::Said(why)) => {
                text += &format!("\n{host} was not added to the DNS: {why}")
            }
            Err(ToolError::Internal(error)) => {
                tracing::error!(%error, "could not add a DNS record");
                text += &format!("\n{host} was not added to the DNS.");
            }
        }
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rules_can_change() {
        let config = "tunnel: a\ncredentials-file: /b\n\ningress:\n  - hostname: x.example.com\n    service: http://localhost:1\n  - service: http_status:404\n";
        let same = |new: &str| fixed(config) == fixed(new);
        assert!(same(&config.replace(":1", ":2")) && same(&format!("# hi\n{config}")));
        for (old, new) in [
            ("tunnel: a", "tunnel: c"),
            ("ingress:", "logfile: /x\ningress:"),
            ("/b", "/c"),
        ] {
            assert!(!same(&config.replace(old, new)), "{new}");
        }
    }
}
