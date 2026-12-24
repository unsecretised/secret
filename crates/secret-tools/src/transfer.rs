//! Moving files between artifacts and where commands run. In a sandbox this
//! goes through the same channel as commands, since nothing is shared with it.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use secret_exec::{Io, Job, Reply, Services};
use secret_files::Received;
use tokio::sync::watch;
use uuid::Uuid;

use crate::commands::{Commands, Place, internal, make_folder};
use crate::{ToolContext, ToolError};

/// The largest file put into a sandbox. It is held in memory on the way.
const MAX_PUT: u64 = 100 << 20;

struct Nothing;

impl Services for Nothing {
    fn call(&self, _: String, _: String) -> Reply<'_> {
        Box::pin(async { (false, "not available".into()) })
    }
}

/// Removes a temporary file when dropped.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn said(path: &str, error: io::Error) -> ToolError {
    ToolError::Said(match error.kind() {
        io::ErrorKind::NotFound => format!("There is no file {path}."),
        _ => format!("Could not use {path}: {error}"),
    })
}

impl Commands {
    /// Whether a path on this machine is in the user's own folder, also after
    /// following links.
    pub fn is_own_path(&self, ctx: &ToolContext, path: &str) -> bool {
        let user_id = ctx.actor.user_id.expect("files belong to users");
        let own = self.host_path(user_id, None);
        let full = self.host_path(user_id, Some(path));
        let climbs = full.components().any(|c| c.as_os_str() == "..");
        let Ok(own_real) = own.canonicalize() else {
            // Nothing has been put there yet, so there are no links either.
            return !climbs && full.starts_with(&own);
        };
        // The part that exists already decides where the rest will be. A link
        // to nowhere counts as existing.
        let existing = full.ancestors().find(|p| p.symlink_metadata().is_ok());
        let real = existing.and_then(|p| p.canonicalize().ok());
        !climbs && real.is_some_and(|p| p.starts_with(own_real))
    }

    /// Takes in a file from where commands run.
    pub async fn take_file(&self, ctx: &ToolContext, path: &str) -> Result<Received, ToolError> {
        let user_id = ctx.actor.user_id.expect("files belong to users");
        let files = ctx.tools.files();
        if ctx.place == Place::Host {
            let full = self.host_path(user_id, Some(path));
            // Opening a pipe would wait forever.
            let info = tokio::fs::metadata(&full).await;
            if !info.map_err(|e| said(path, e))?.is_file() {
                return Err(ToolError::Said(format!("{path} is not a file.")));
            }
            return Ok(files.receive_file(&ctx.actor, &full).await?);
        }
        let limit = files.max_bytes().await?;
        let temporary = Temporary(self.output_path(Uuid::now_v7()));
        let command =
            "if [ -f \"$SECRET_PATH\" ]; then exec cat -- \"$SECRET_PATH\"; else exit 44; fi";
        let exit = self
            .transfer(ctx, path, command, BTreeMap::new(), &temporary.0, limit)
            .await?;
        if exit.output_cut {
            let limit = limit >> 20;
            return Err(ToolError::Said(format!(
                "{path} is larger than {limit} MB."
            )));
        }
        match exit.code {
            Some(0) => Ok(files.receive_file(&ctx.actor, &temporary.0).await?),
            Some(44) => Err(ToolError::Said(format!("There is no file {path}."))),
            _ => Err(ToolError::Said(format!("Could not read {path}."))),
        }
    }

    /// Puts a file where commands run. Returns its path there.
    pub async fn put_file(
        &self,
        ctx: &ToolContext,
        from: &Path,
        path: &str,
    ) -> Result<String, ToolError> {
        let user_id = ctx.actor.user_id.expect("files belong to users");
        if ctx.place == Place::Host {
            let full = self.host_path(user_id, Some(path));
            if let Some(folder) = full.parent() {
                make_folder(folder).map_err(|e| said(path, e))?;
            }
            tokio::fs::copy(from, &full)
                .await
                .map_err(|e| said(path, e))?;
            return Ok(full.to_string_lossy().into_owned());
        }
        let size = tokio::fs::metadata(from).await.map_err(internal)?.len();
        if size > MAX_PUT {
            let limit = MAX_PUT >> 20;
            let message = format!("Files over {limit} MB cannot be copied into the sandbox.");
            return Err(ToolError::Said(message));
        }
        let contents = tokio::fs::read(from).await.map_err(internal)?;
        let files = BTreeMap::from([("data".to_owned(), BASE64_STANDARD.encode(contents))]);
        let command = "mkdir -p -- \"$(dirname -- \"$SECRET_PATH\")\" && base64 -d < \"$SECRET_FILES/data\" > \"$SECRET_PATH\" && realpath -- \"$SECRET_PATH\"";
        let temporary = Temporary(self.output_path(Uuid::now_v7()));
        let exit = self
            .transfer(ctx, path, command, files, &temporary.0, 10_000)
            .await?;
        let said = tokio::fs::read_to_string(&temporary.0).await;
        let said = said.unwrap_or_default().trim().to_owned();
        match exit.code {
            Some(0) => Ok(said),
            _ => Err(ToolError::Said(format!("Could not write {path}. {said}"))),
        }
    }

    async fn transfer(
        &self,
        ctx: &ToolContext,
        path: &str,
        command: &str,
        files: BTreeMap<String, String>,
        output: &Path,
        limit: u64,
    ) -> Result<secret_exec::Exit, ToolError> {
        let user_id = ctx.actor.user_id.expect("files belong to users");
        let path = match path.strip_prefix('~') {
            Some(rest) => format!("/home/agent{rest}"),
            None => path.to_owned(),
        };
        let job = Job {
            command: command.into(),
            directory: None,
            env: BTreeMap::from([("SECRET_PATH".to_owned(), path)]),
            files,
            time_limit: Duration::from_secs(120),
            internet: false,
            talks: false,
            keep_newest: false,
            hide: Vec::new(),
        };
        make_folder(output.parent().expect("has a folder")).map_err(internal)?;
        let (_keep, stop) = watch::channel(false);
        let io = Io {
            services: Arc::new(Nothing),
            output,
            limit,
            stop,
            talk: None,
        };
        let exit = self.in_sandbox(user_id, &job, io).await?;
        match exit.error {
            Some(error) => Err(ToolError::Said(error)),
            None => Ok(exit),
        }
    }
}
