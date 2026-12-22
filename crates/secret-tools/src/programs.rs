//! Programs of others on this machine that Secret uses by itself, always with
//! arguments of its own making and never through a shell.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::ToolError;
use crate::commands::internal;

/// More output than this is cut off.
const MAX_OUTPUT: u64 = 1 << 20;

/// Where the programs are, and which of them cannot be used.
#[derive(Clone)]
pub struct Programs(pub(crate) Arc<Inner>);

pub(crate) struct Inner {
    folders: Vec<PathBuf>,
    /// As of the last check, and why.
    off: Mutex<HashMap<&'static str, String>>,
    /// Held while the tunnel is changed.
    pub(crate) tunnel: tokio::sync::Mutex<()>,
}

/// What a program had to say.
pub struct Said {
    pub ok: bool,
    pub out: String,
    pub err: String,
}

impl Said {
    /// Its output, or its complaint as an error.
    pub fn or_complain(self, name: &str) -> Result<String, ToolError> {
        if self.ok {
            return Ok(self.out);
        }
        let text = if self.err.trim().is_empty() {
            &self.out
        } else {
            &self.err
        };
        let text: String = text.trim().chars().take(2000).collect();
        Err(ToolError::Said(format!("{name} says: {text}")))
    }
}

impl Programs {
    /// Those in the folder `programs` of `data` come first, for whoever wants
    /// to use another version.
    pub fn new(data: &Path) -> Programs {
        let own = std::env::home_dir().map(|home| home.join(".local/bin"));
        let usual = [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ];
        let folders = [data.join("programs")].into_iter().chain(own);
        Programs(Arc::new(Inner {
            folders: folders.chain(usual.map(PathBuf::from)).collect(),
            off: Mutex::default(),
            tunnel: tokio::sync::Mutex::default(),
        }))
    }

    pub fn find(&self, name: &str) -> Option<PathBuf> {
        let mut paths = self.0.folders.iter().map(|folder| folder.join(name));
        paths.find(|path| path.is_file())
    }

    /// Whether it is there and was fine when last checked.
    pub fn works(&self, name: &str) -> bool {
        let off = self.0.off.lock().expect("no panics while held");
        !off.contains_key(name) && self.find(name).is_some()
    }

    /// Why it is off, as of the last check.
    pub fn why_off(&self, name: &str) -> Option<String> {
        let off = self.0.off.lock().expect("no panics while held");
        off.get(name).cloned()
    }

    /// Says why a program cannot be used, or that it can.
    pub fn set_off(&self, name: &'static str, why: Option<String>) {
        let mut off = self.0.off.lock().expect("no panics while held");
        match why {
            Some(why) => {
                if off.insert(name, why.clone()).as_ref() != Some(&why) {
                    tracing::info!(program = name, why, "tools that need this are off");
                }
            }
            None => {
                off.remove(name);
            }
        }
    }

    /// Ready to be given arguments. The server's own variables may hold
    /// passwords, so it gets only a few.
    pub fn command(&self, name: &str) -> Result<Command, ToolError> {
        let path = self.find(name);
        let path = path.ok_or_else(|| ToolError::Said(format!("{name} is not installed")))?;
        let mut command = Command::new(path);
        command.env_clear();
        for name in ["HOME", "USER", "LOGNAME", "TMPDIR", "LANG"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let folders = self.0.folders.iter().skip(1);
        command.env("PATH", std::env::join_paths(folders).map_err(internal)?);
        command.env("NO_COLOR", "1").current_dir("/");
        command.kill_on_drop(true).process_group(0);
        Ok(command)
    }
}

async fn read(from: Option<impl AsyncRead + Unpin>) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    if let Some(from) = from {
        from.take(MAX_OUTPUT).read_to_end(&mut bytes).await?;
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Runs it to its end, but not for longer than `seconds`.
pub async fn run(mut command: Command, input: &str, seconds: u64) -> Result<Said, ToolError> {
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(internal)?;
    let (stdin, out, err) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let write = async {
        if let Some(mut stdin) = stdin {
            // It may not want to know.
            let _ = stdin.write_all(input.as_bytes()).await;
        }
    };
    let all = async {
        let ((), out, err) = tokio::join!(write, read(out), read(err));
        let ok = child.wait().await?.success();
        Ok::<_, std::io::Error>(Said {
            ok,
            out: out?,
            err: err?,
        })
    };
    match tokio::time::timeout(Duration::from_secs(seconds), all).await {
        Ok(said) => said.map_err(internal),
        Err(_) => Err(ToolError::Said(format!(
            "It did not finish within {seconds} seconds. It may have taken effect."
        ))),
    }
}
