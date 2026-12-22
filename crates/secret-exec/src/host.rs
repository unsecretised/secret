//! Running commands on this machine, as the user the server runs as.

use std::path::PathBuf;

use tokio::process::Command;

use crate::run::{Exit, Io, Job, run};
use crate::{RUNNER, Result};

/// Not contained in any way.
#[derive(Debug, Clone)]
pub struct Host {
    python: PathBuf,
}

impl Default for Host {
    fn default() -> Host {
        // Part of macOS's developer tools, and there on most Linux systems.
        // Only for the runner; commands find Python through their own PATH.
        Host {
            python: "/usr/bin/python3".into(),
        }
    }
}

impl Host {
    /// The user's login shell. It decides how commands must be written.
    pub fn shell(&self) -> String {
        let ask = "import os, pwd; print(pwd.getpwuid(os.getuid()).pw_shell)";
        let output = std::process::Command::new(&self.python)
            .args(["-I", "-c", ask])
            .output();
        let shell = output.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        shell
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".into())
    }

    pub async fn run(&self, job: &Job, io: Io<'_>) -> Result<Exit> {
        let mut program = Command::new(&self.python);
        program.args(["-I", "-c", RUNNER]);
        // The server's own variables may hold passwords. The login shell sets
        // up everything else.
        program.env_clear();
        for name in ["HOME", "USER", "LOGNAME", "TMPDIR", "LANG", "SSH_AUTH_SOCK"] {
            if let Some(value) = std::env::var_os(name) {
                program.env(name, value);
            }
        }
        program.env(
            "PATH",
            "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        );
        // So that Ctrl+C in the server's terminal does not reach it first.
        program.process_group(0);
        run(program, job, io).await
    }
}
