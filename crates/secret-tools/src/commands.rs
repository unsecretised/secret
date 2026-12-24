//! Running code for a chat, and keeping track of it.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use secret_db::execution::{self as store, Command};
use secret_db::{DbError, PgPool, audit, begin, begin_system};
use secret_exec::{
    Exit, Host, Io, Job, Limits, Reply, SDK, SandboxState, Sandboxes, Services, Talk,
};
use secret_settings::{Context, Effective, SettingsService, keys};
use secret_types::{Actor, Permission};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::sync::{Notify, oneshot, watch};
use uuid::Uuid;

use crate::{ToolContext, ToolError, secrets};

/// Commands one user may have going at the same time.
const MAX_RUNNING: usize = 20;
/// Bytes of output shown to the model at once.
pub const SHOWN: u64 = 12_000;

/// Where code runs. There is no third option: if the sandbox does not work,
/// nothing runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// On this machine, with everything the server's user can do.
    Host,
    Sandbox,
}

impl Place {
    pub fn as_str(self) -> &'static str {
        match self {
            Place::Host => "host",
            Place::Sandbox => "sandbox",
        }
    }

    /// Decided by the user's permission and wish, never by the assistant.
    pub fn of(actor: &Actor, use_sandbox: bool) -> Place {
        if actor.can(Permission::HostExecute) && !use_sandbox {
            Place::Host
        } else {
            Place::Sandbox
        }
    }
}

/// Something to run.
pub struct NewCommand {
    pub tool: String,
    /// What people are shown.
    pub shown: String,
    /// What the shell is given.
    pub command: String,
    pub files: BTreeMap<String, String>,
    pub directory: Option<String>,
    pub background: bool,
    /// `None` for the setting.
    pub seconds: Option<u64>,
    /// See [`Job::keep_newest`].
    pub keep_newest: bool,
    pub env: BTreeMap<String, String>,
    /// Names of the user's secrets, which it gets as environment variables.
    pub secrets: Vec<String>,
    /// The command is spoken with. It cannot use tools itself.
    pub talk: Option<Talk>,
    /// The command may use the tools of the chat.
    pub uses_tools: bool,
}

/// Cheap to clone.
#[derive(Clone)]
pub struct Commands(Arc<Inner>);

struct Inner {
    pool: PgPool,
    settings: SettingsService,
    data: PathBuf,
    host: Host,
    shell: OnceLock<String>,
    sandboxes: Sandboxes,
    running: Mutex<HashMap<Uuid, Entry>>,
    /// A command ended, or a chat became free to hear about one.
    changed: Notify,
    closing: AtomicBool,
}

/// Stops a command that is spoken with when it is dropped.
pub(crate) struct Running(Commands, Uuid);

impl Running {
    pub(crate) fn new(commands: &Commands, id: Uuid) -> Running {
        Running(commands.clone(), id)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.signal_stop(|id, _| id == self.1);
    }
}

pub(crate) struct Entry {
    user_id: Uuid,
    chat_id: Option<Uuid>,
    stop: watch::Sender<bool>,
}

/// Lets code use tools, with the rights of the chat it runs for.
struct Sdk(ToolContext);

impl Services for Sdk {
    fn call(&self, tool: String, arguments: String) -> Reply<'_> {
        Box::pin(async move {
            let outcome = self
                .0
                .tools
                .call_from_code(&self.0, &tool, &arguments)
                .await;
            (outcome.ok, outcome.content)
        })
    }
}

pub(crate) struct Nothing;

impl Services for Nothing {
    fn call(&self, _: String, _: String) -> Reply<'_> {
        Box::pin(async { (false, "Tools cannot be used from here.".into()) })
    }
}

/// Stops a command when dropped, unless told not to.
struct StopOnDrop<'a>(&'a Commands, Uuid);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.signal_stop(|id, _| id == self.1);
    }
}

pub(crate) fn internal(error: impl std::fmt::Display) -> ToolError {
    ToolError::Internal(error.to_string())
}

pub(crate) fn make_folder(path: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

impl Commands {
    pub fn new(pool: PgPool, settings: SettingsService, data: PathBuf) -> Commands {
        let sandboxes = Sandboxes::new(&data.to_string_lossy());
        Commands(Arc::new(Inner {
            pool,
            settings,
            data,
            host: Host::default(),
            shell: OnceLock::new(),
            sandboxes,
            running: Mutex::default(),
            changed: Notify::new(),
            closing: AtomicBool::new(false),
        }))
    }

    /// The shell that commands on this machine are written for.
    pub async fn host_shell(&self) -> String {
        if let Some(shell) = self.0.shell.get() {
            return shell.clone();
        }
        let host = self.0.host.clone();
        let shell = tokio::task::spawn_blocking(move || host.shell()).await;
        let shell = shell.unwrap_or_else(|_| "/bin/sh".into());
        self.0.shell.get_or_init(|| shell).clone()
    }

    pub(crate) fn output_path(&self, id: Uuid) -> PathBuf {
        self.0.data.join("commands").join(id.to_string())
    }

    /// Where everything outside the database is.
    pub fn data(&self) -> &Path {
        &self.0.data
    }

    fn user_folder(&self, user_id: Uuid) -> PathBuf {
        self.0.data.join("users").join(user_id.to_string())
    }

    /// A path on this machine as commands would understand it. `None` is the
    /// folder where they start.
    pub(crate) fn host_path(&self, user_id: Uuid, path: Option<&str>) -> PathBuf {
        let files = self.user_folder(user_id).join("files");
        let home = std::env::home_dir().unwrap_or_else(|| files.clone());
        match path {
            None => files,
            Some("~") => home,
            Some(path) => match path.strip_prefix("~/") {
                Some(rest) => home.join(rest),
                None => files.join(path), // Stays as it is if absolute.
            },
        }
    }

    /// Runs a small job of Secret's own, which is not listed as a command.
    pub(crate) async fn in_sandbox(
        &self,
        user_id: Uuid,
        job: &Job,
        io: Io<'_>,
    ) -> Result<Exit, ToolError> {
        let everyone = Context::default();
        let settings = self.0.settings.get_all(&Actor::SERVER, &everyone);
        let limits = limits(&settings.await.map_err(internal)?);
        let exit = self.0.sandboxes.run(user_id, &limits, job, io).await;
        exit.map_err(|e| ToolError::Said(e.to_string()))
    }

    /// Runs something to its end, or starts it if it is for the background.
    /// If this is dropped while it waits, the command is stopped.
    pub async fn run(&self, ctx: &ToolContext, new: NewCommand) -> Result<Command, ToolError> {
        let background = new.background;
        let (command, done) = self.start(ctx, new).await?;
        if background {
            return Ok(command);
        }
        let _stop = StopOnDrop(self, command.id);
        done.await.map_err(internal)
    }

    pub(crate) async fn start(
        &self,
        ctx: &ToolContext,
        new: NewCommand,
    ) -> Result<(Command, oneshot::Receiver<Command>), ToolError> {
        let user_id = ctx.actor.user_id.expect("commands belong to users");
        let everyone = Context::default();
        let settings = self.0.settings.get_all(&Actor::SERVER, &everyone);
        let settings = settings.await.map_err(internal)?;
        let number = |key: &str| {
            settings[key]
                .value
                .as_u64()
                .expect("validated as an integer")
        };
        let time_limit = match (new.background, new.seconds) {
            (_, Some(seconds)) => seconds,
            (true, None) => number(keys::BACKGROUND_LIMIT) * 60,
            (false, None) => number(keys::TIME_LIMIT),
        };
        let limits = limits(&settings);
        let output_limit = number(keys::MAX_OUTPUT) << 20;

        let folder = self.user_folder(user_id);
        let secrets = secrets::open(ctx, &new.secrets).await?;
        let hide = secrets.values().cloned().collect();
        let mut env = new.env;
        env.extend(secrets);
        let directory = match ctx.place {
            Place::Host => {
                let files = folder.join("files");
                make_folder(&files).map_err(internal)?;
                env.insert(
                    "SECRET_VENV".into(),
                    folder.join("python").to_string_lossy().into_owned(),
                );
                let path = self.host_path(user_id, new.directory.as_deref());
                Some(path.to_string_lossy().into_owned())
            }
            Place::Sandbox => {
                env.insert("SECRET_VENV".into(), "/home/agent/.venv".into());
                new.directory.map(|d| match d.strip_prefix('~') {
                    Some(rest) => format!("/home/agent{rest}"),
                    None => d,
                })
            }
        };
        let mut files = new.files;
        files.insert("secret.py".into(), SDK.into());
        let job = Job {
            command: new.command,
            directory,
            env,
            files,
            time_limit: Duration::from_secs(time_limit),
            internet: settings[keys::SANDBOX_INTERNET].value == json!(true)
                && ctx.place == Place::Sandbox,
            talks: new.talk.is_some(),
            keep_newest: new.keep_newest,
            hide,
        };

        let command = Command {
            id: Uuid::now_v7(),
            user_id,
            chat_id: ctx.chat_id,
            tool: new.tool,
            command: new.shown.replace('\0', ""),
            place: ctx.place.as_str().into(),
            background: new.background,
            state: "running".into(),
            exit_code: None,
            signal: None,
            error: None,
            output_bytes: 0,
            output_cut: false,
            permissions: ctx.actor.permissions.names(),
            started_at: OffsetDateTime::now_utc(),
            finished_at: None,
        };
        let path = self.output_path(command.id);
        make_folder(path.parent().expect("has a folder")).map_err(internal)?;
        let (stop, stopping) = watch::channel(false);
        {
            let mut running = self.0.running.lock().expect("no panics while held");
            // Checked under the lock, so that nothing starts after shutting
            // down has stopped the rest.
            if self.0.closing.load(Ordering::SeqCst) {
                return Err(ToolError::Said("Secret is shutting down.".into()));
            }
            if running.values().filter(|r| r.user_id == user_id).count() >= MAX_RUNNING {
                let message =
                    format!("{MAX_RUNNING} commands are already running. Stop one first.");
                return Err(ToolError::Said(message));
            }
            let entry = Entry {
                user_id,
                chat_id: ctx.chat_id,
                stop,
            };
            running.insert(command.id, entry);
        }
        if let Err(error) = self.record(ctx, &command, &new.secrets).await {
            self.forget(command.id);
            return Err(error.into());
        }

        let (tell, done) = oneshot::channel();
        let (this, ctx, mut ended) = (self.clone(), ctx.clone(), command.clone());
        tokio::spawn(async move {
            let services: Arc<dyn Services> = match new.uses_tools && new.talk.is_none() {
                true => Arc::new(Sdk(ctx.clone())),
                false => Arc::new(Nothing),
            };
            let io = Io {
                services,
                output: &path,
                limit: output_limit,
                stop: stopping,
                talk: new.talk,
            };
            let exit = match ctx.place {
                Place::Host => this.0.host.run(&job, io).await,
                Place::Sandbox => this.0.sandboxes.run(user_id, &limits, &job, io).await,
            };
            let closing = this.0.closing.load(Ordering::SeqCst);
            fill(&mut ended, exit.map_err(|e| e.to_string()), closing);
            if let Ok(file) = std::fs::metadata(&path) {
                ended.output_bytes = file.len() as i64;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            // Otherwise it would count as running until the next start.
            while let Err(error) = this.save(&ended).await {
                tracing::error!(%error, "could not save how a command ended; trying again");
                if this.0.closing.load(Ordering::SeqCst) {
                    break; // Marked as interrupted at the next start.
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            this.forget(ended.id);
            // Fails if nobody waits for it, which is normal.
            let _ = tell.send(ended);
            this.wake();
        });
        Ok((command, done))
    }

    async fn record(
        &self,
        ctx: &ToolContext,
        command: &Command,
        secrets: &[String],
    ) -> Result<(), DbError> {
        let mut tx = begin(&self.0.pool, &ctx.actor).await?;
        store::add_command(&mut tx, command).await?;
        if ctx.place == Place::Host {
            let text: String = command.command.chars().take(4000).collect();
            let mut detail =
                json!({ "tool": command.tool, "command": text, "chat_id": ctx.chat_id });
            if !secrets.is_empty() {
                detail["secrets"] = json!(secrets);
            }
            audit::record(
                &mut tx,
                &ctx.actor,
                "host.execute",
                &command.id.to_string(),
                detail,
            )
            .await?;
        }
        Ok(tx.commit().await?)
    }

    async fn save(&self, command: &Command) -> Result<(), DbError> {
        let mut tx = begin_system(&self.0.pool).await?;
        store::end_command(&mut tx, command).await?;
        Ok(tx.commit().await?)
    }

    fn forget(&self, id: Uuid) {
        self.0
            .running
            .lock()
            .expect("no panics while held")
            .remove(&id);
    }

    pub(crate) fn signal_stop(&self, which: impl Fn(Uuid, &Entry) -> bool) {
        let running = self.0.running.lock().expect("no panics while held");
        for (_, r) in running.iter().filter(|(id, r)| which(**id, r)) {
            r.stop.send_replace(true);
        }
    }

    pub fn stop_chat(&self, chat_id: Uuid) {
        self.signal_stop(|_, r| r.chat_id == Some(chat_id));
    }

    pub fn stop_user(&self, user_id: Uuid) {
        self.signal_stop(|_, r| r.user_id == user_id);
    }

    /// Waits until [`wake`](Self::wake) is called or a command ends.
    pub async fn changed(&self) {
        self.0.changed.notified().await;
    }

    pub fn wake(&self) {
        self.0.changed.notify_one();
    }

    pub async fn get(&self, actor: &Actor, id: Uuid) -> Result<Option<Command>, DbError> {
        let user_id = actor.user_id.expect("commands belong to users");
        let mut tx = begin(&self.0.pool, actor).await?;
        store::command(&mut tx, user_id, id).await
    }

    pub async fn list(
        &self,
        actor: &Actor,
        chat_id: Option<Uuid>,
        running: Option<bool>,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Command>, DbError> {
        let user_id = actor.user_id.expect("commands belong to users");
        let mut tx = begin(&self.0.pool, actor).await?;
        store::commands(&mut tx, user_id, chat_id, running, before, limit).await
    }

    /// Stops a command, and waits a little so that the result says how it
    /// ended. The caller must have checked whose it is.
    pub async fn stop(&self, actor: &Actor, id: Uuid) -> Result<Option<Command>, DbError> {
        let running = |c: &Option<Command>| c.as_ref().is_some_and(|c| c.state == "running");
        let mut command = self.get(actor, id).await?;
        if running(&command) {
            self.signal_stop(|other, _| other == id);
            for _ in 0..50 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                command = self.get(actor, id).await?;
                if !running(&command) {
                    break;
                }
            }
        }
        Ok(command)
    }

    /// Part of the output, and where the next part starts. Works while it is
    /// still running. Output that is gone reads as empty.
    pub async fn output(
        &self,
        id: Uuid,
        offset: u64,
        limit: u64,
    ) -> std::io::Result<(String, Option<u64>)> {
        match secret_exec::page(&self.output_path(id), offset, limit).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((String::new(), None)),
            other => other,
        }
    }

    /// The newest output, up to `limit` bytes.
    pub async fn tail(&self, id: Uuid, limit: u64) -> std::io::Result<String> {
        secret_exec::tail(&self.output_path(id), limit).await
    }

    /// How a command went, for the model.
    pub async fn describe(&self, command: &Command) -> String {
        let shown = secret_exec::excerpt(&self.output_path(command.id), SHOWN).await;
        let (mut text, cut) = shown.map(|e| (e.text, e.cut)).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if cut {
            let id = command.id;
            text.push_str(&format!(
                "[Shortened. The rest can be read with read_command and id {id}.]\n"
            ));
        }
        if command.output_cut {
            text.push_str("[There was more output than is saved.]\n");
        }
        text + &ending(command)
    }

    pub async fn sandbox(&self, user_id: Uuid) -> SandboxState {
        self.0.sandboxes.state(user_id).await
    }

    /// Stops a user's sandbox and all that runs in it, and deletes its files
    /// if asked to.
    pub async fn reset_sandbox(&self, user_id: Uuid, erase: bool) -> secret_exec::Result<()> {
        self.0.sandboxes.stop(user_id, erase).await
    }

    pub async fn rest(&self, idle: Duration) {
        self.0.sandboxes.rest(idle).await;
    }

    /// Settles what an earlier server left. Nothing is run again.
    pub async fn recover(&self) -> Result<(), DbError> {
        let mut tx = begin_system(&self.0.pool).await?;
        let count = store::interrupt_commands(&mut tx).await?;
        tx.commit().await?;
        if count > 0 {
            tracing::info!(count, "commands were interrupted by the last shutdown");
        }
        Ok(())
    }

    /// Virtual machines that a crash left behind.
    pub async fn remove_leftovers(&self) {
        self.0.sandboxes.remove_leftovers().await;
    }

    pub async fn clean_up(&self) -> Result<(), DbError> {
        let days = self.0.settings.system(keys::KEEP_COMMANDS).await;
        let days = days.ok().and_then(|d| d.as_i64()).unwrap_or(30);
        let mut tx = begin_system(&self.0.pool).await?;
        let old = store::forget_commands(&mut tx, days).await?;
        tx.commit().await?;
        for id in old {
            let path = self.output_path(id);
            let _ = tokio::fs::remove_file(secret_exec::older(&path)).await;
            let _ = tokio::fs::remove_file(path).await;
        }
        Ok(())
    }

    /// Removes everything a deleted user had outside the database.
    pub async fn forget_user(&self, user_id: Uuid, commands: &[Uuid]) {
        self.stop_user(user_id);
        if let Err(error) = self.0.sandboxes.stop(user_id, true).await {
            tracing::warn!(%error, %user_id, "could not delete a user's sandbox");
        }
        let _ = tokio::fs::remove_dir_all(self.user_folder(user_id)).await;
        for id in commands {
            let path = self.output_path(*id);
            let _ = tokio::fs::remove_file(secret_exec::older(&path)).await;
            let _ = tokio::fs::remove_file(path).await;
        }
    }

    /// From now on, whatever ends was interrupted.
    pub fn close(&self) {
        self.0.closing.store(true, Ordering::SeqCst);
    }

    /// Ends everything. Call [`close`](Self::close) first.
    pub async fn shut_down(&self) {
        self.signal_stop(|_, _| true);
        for _ in 0..80 {
            if self
                .0
                .running
                .lock()
                .expect("no panics while held")
                .is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.0.sandboxes.stop_all().await;
    }
}

fn limits(settings: &HashMap<&'static str, Effective>) -> Limits {
    let number = |key: &str| {
        settings[key]
            .value
            .as_i64()
            .expect("validated as an integer")
    };
    let image = settings[keys::SANDBOX_IMAGE].value.as_str();
    Limits {
        image: image.expect("validated").into(),
        memory_mb: number(keys::SANDBOX_MEMORY),
        cpus: number(keys::SANDBOX_CPUS),
        processes: number(keys::SANDBOX_PROCESSES),
        disk_gb: number(keys::SANDBOX_DISK),
    }
}

fn fill(command: &mut Command, exit: Result<Exit, String>, closing: bool) {
    command.finished_at = Some(OffsetDateTime::now_utc());
    let state = match exit {
        Err(error) => {
            command.error = Some(error.replace('\0', ""));
            if closing { "interrupted" } else { "failed" }
        }
        Ok(exit) => {
            command.exit_code = exit.code;
            command.signal = exit.signal;
            command.output_cut = exit.output_cut;
            command.error = exit.error;
            match (exit.stopped, exit.timed_out) {
                (true, _) if closing => "interrupted",
                (true, _) => "stopped",
                (_, true) => "timed_out",
                _ if command.error.is_some() => "failed",
                _ => "ended",
            }
        }
    };
    command.state = state.into();
}

fn ending(c: &Command) -> String {
    let error = c.error.as_deref().unwrap_or("unknown reason");
    match c.state.as_str() {
        "running" => "[Still running.]".into(),
        "stopped" => "[Stopped before it ended.]".into(),
        "timed_out" => {
            "[Stopped because it took too long. Use the background for long work.]".into()
        }
        "interrupted" => {
            "[Interrupted because Secret stopped. It may have taken effect in part.]".into()
        }
        "failed" => format!("[Could not run: {error}]"),
        _ => match (c.exit_code, c.signal) {
            (Some(code), _) => format!("[Exit code {code}]"),
            (_, Some(9)) => "[Killed, possibly because it used too much memory.]".into(),
            (_, signal) => format!("[Ended by signal {}]", signal.unwrap_or(0)),
        },
    }
}

/// For lists shown to the model.
pub fn one_line(c: &Command) -> Value {
    json!({
        "id": c.id, "command": c.command.chars().take(200).collect::<String>(),
        "background": c.background, "state": c.state, "exit_code": c.exit_code,
        "output_bytes": c.output_bytes,
    })
}
