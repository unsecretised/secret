//! One virtual machine for each user, through Apple's `container`.
//!
//! It has no network interface, no privileges, a read-only system, and one
//! disk of its own. Nothing of this machine is shared with it. The only way
//! out is the runner's channel, which Secret controls.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::process::Command;
use uuid::Uuid;

use crate::run::{Exit, Io, Job, run};
use crate::{ExecError, RUNNER, Result};

/// How the image that Secret builds itself is called in the settings.
pub const BUILT_IN: &str = "built-in";
const RECIPE: &str = include_str!("../image/Dockerfile");

/// What `container` calls an image. A new recipe gets a new name.
fn full_name(image: &str) -> String {
    if image != BUILT_IN {
        return image.to_owned();
    }
    let hash = Sha256::digest(RECIPE.as_bytes());
    let tag: String = hash[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!("localhost/secret-sandbox:{tag}")
}

/// Where users keep their files.
const HOME: &str = "/home/agent";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub image: String,
    pub memory_mb: i64,
    pub cpus: i64,
    pub processes: i64,
    /// Fixed when a user's disk is made.
    pub disk_gb: i64,
}

struct Machine {
    /// Held while it is started or removed.
    door: Arc<tokio::sync::Mutex<bool>>,
    jobs: usize,
    last_used: Instant,
}

pub struct SandboxState {
    pub running: bool,
    pub jobs: usize,
}

/// Cheap to clone.
#[derive(Clone)]
pub struct Sandboxes(Arc<Inner>);

struct Inner {
    /// Starts every name, so that two installations stay apart.
    prefix: String,
    machines: Mutex<HashMap<Uuid, Machine>>,
}

/// Counts a job until it is dropped.
struct Visit(Arc<Inner>, Uuid);

impl Drop for Visit {
    fn drop(&mut self) {
        let mut machines = self.0.machines.lock().expect("no panics while held");
        if let Some(machine) = machines.get_mut(&self.1) {
            machine.jobs -= 1;
            machine.last_used = Instant::now();
        }
    }
}

async fn container(arguments: &[&str], limit: Duration) -> Result<String> {
    let run = Command::new("container")
        .args(arguments)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .output();
    let missing = "the sandbox needs Apple's container tool; run `brew install container`, then `secret sandbox setup`";
    let output = match tokio::time::timeout(limit, run).await {
        Err(_) => return Err(ExecError::Unavailable("the sandbox did not respond".into())),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ExecError::Unavailable(missing.into()));
        }
        Ok(output) => output?,
    };
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let why = String::from_utf8_lossy(&output.stderr);
    Err(ExecError::Unavailable(format!(
        "the sandbox failed: {}",
        why.trim()
    )))
}

const SHORT: Duration = Duration::from_secs(30);

impl Sandboxes {
    /// `place` identifies this installation, such as its data folder.
    pub fn new(place: &str) -> Sandboxes {
        let hash = Sha256::digest(place.as_bytes());
        let id: String = hash[..4].iter().map(|b| format!("{b:02x}")).collect();
        Sandboxes(Arc::new(Inner {
            prefix: format!("secret-{id}-"),
            machines: Mutex::default(),
        }))
    }

    fn name(&self, user_id: Uuid) -> String {
        format!("{}{}", self.0.prefix, user_id.simple())
    }

    /// Why sandboxes cannot be used right now, if so.
    pub async fn check(image: &str) -> Result<()> {
        if container(&["system", "status"], SHORT).await.is_err() {
            // After the Mac restarts, for example.
            container(&["system", "start", "--disable-kernel-install"], SHORT).await?;
        }
        container(&["image", "inspect", &full_name(image)], SHORT)
            .await
            .map_err(|_| {
                let what = format!(
                    "the sandbox image {image} is not there yet; run `secret sandbox setup`"
                );
                ExecError::Unavailable(what)
            })?;
        Ok(())
    }

    /// Only the built-in image is known to have one.
    pub fn has_browser(image: &str) -> bool {
        image == BUILT_IN
    }

    /// Prepares this machine for sandboxes. Downloads about a gigabyte the
    /// first time.
    pub async fn set_up(image: &str) -> Result<()> {
        let hour = Duration::from_secs(3600);
        container(&["system", "start", "--enable-kernel-install"], hour).await?;
        if image == BUILT_IN {
            return Self::build().await;
        }
        let platform = format!(
            "linux/{}",
            std::env::consts::ARCH.replace("aarch64", "arm64")
        );
        container(
            &[
                "image",
                "pull",
                "--platform",
                &platform,
                "--progress",
                "none",
                image,
            ],
            hour,
        )
        .await?;
        Ok(())
    }

    async fn build() -> Result<()> {
        let hour = Duration::from_secs(3600);
        let folder = tempfile::tempdir()?;
        std::fs::write(folder.path().join("Dockerfile"), RECIPE)?;
        let folder = folder.path().to_string_lossy();
        let name = full_name(BUILT_IN);
        // It has a machine of its own, which would stay. Not ours to stop if
        // it was there before.
        let before = container(&["ls", "-q"], SHORT).await?;
        let built = container(
            &[
                "build",
                "--pull",
                "--progress",
                "plain",
                "-t",
                &name,
                &folder,
            ],
            hour,
        )
        .await;
        if !before.lines().any(|n| n == "buildkit") {
            let _ = container(&["builder", "stop"], SHORT).await;
        }
        built.map(|_| ())
    }

    fn visit(&self, user_id: Uuid) -> (Visit, Arc<tokio::sync::Mutex<bool>>) {
        let mut machines = self.0.machines.lock().expect("no panics while held");
        let machine = machines.entry(user_id).or_insert_with(|| Machine {
            door: Arc::default(),
            jobs: 0,
            last_used: Instant::now(),
        });
        machine.jobs += 1;
        (Visit(self.0.clone(), user_id), machine.door.clone())
    }

    async fn start(&self, user_id: Uuid, limits: &Limits) -> Result<()> {
        Self::check(&limits.image).await?;
        let name = self.name(user_id);
        let image = full_name(&limits.image);
        // Left by a server that crashed.
        let _ = container(&["rm", "-f", &name], SHORT).await;
        let disk = format!("{name}:{HOME}");
        if container(&["volume", "inspect", &name], SHORT)
            .await
            .is_err()
        {
            let size = format!("{}G", limits.disk_gb);
            container(&["volume", "create", "-s", &size, &name], SHORT).await?;
            // A new disk belongs to root, and nothing later has the right to
            // change that.
            let give = [
                "run",
                "--rm",
                "--progress",
                "none",
                "--network",
                "none",
                "-v",
                &disk,
            ];
            let give = [&give[..], &[image.as_str(), "chown", "1000:1000", HOME]].concat();
            if let Err(error) = container(&give, SHORT * 2).await {
                let _ = container(&["volume", "rm", &name], SHORT).await;
                return Err(error);
            }
        }
        let memory = format!("{}M", limits.memory_mb);
        let cpus = limits.cpus.to_string();
        let processes = format!("nproc={0}:{0}", limits.processes);
        #[rustfmt::skip]
        let arguments = [
            "run", "--detach", "--rm", "--init", "--progress", "none", "--name", &name,
            "--network", "none", "--no-dns", "--cap-drop", "ALL", "--read-only",
            "--user", "1000:1000", "--workdir", HOME, "--tmpfs", "/tmp", "-v", &disk,
            "--memory", &memory, "--cpus", &cpus,
            "--ulimit", &processes, "--ulimit", "nofile=4096:4096", "--ulimit", "core=0:0",
            &image, "sleep", "infinity",
        ];
        container(&arguments, SHORT * 2).await?;
        Ok(())
    }

    /// Runs a job in the user's own machine, starting it if necessary. Never
    /// falls back to running it anywhere else.
    pub async fn run(&self, user_id: Uuid, limits: &Limits, job: &Job, io: Io<'_>) -> Result<Exit> {
        let (_visit, door) = self.visit(user_id);
        let name = self.name(user_id);
        {
            let mut running = door.lock().await;
            // It may have died, for example of too little memory.
            if *running {
                *running = container(&["exec", &name, "true"], SHORT).await.is_ok();
            }
            if !*running {
                self.start(user_id, limits).await?;
                *running = true;
            }
        }
        let mut program = Command::new("container");
        let home = format!("HOME={HOME}");
        program.args(["exec", "-i", "-e", &home, "-w", HOME, &name]);
        program.args(["/usr/bin/env", "python3", "-I", "-c", RUNNER]);
        program.process_group(0);
        run(program, job, io).await
    }

    pub async fn state(&self, user_id: Uuid) -> SandboxState {
        let found = {
            let machines = self.0.machines.lock().expect("no panics while held");
            machines.get(&user_id).map(|m| (m.door.clone(), m.jobs))
        };
        match found {
            None => SandboxState {
                running: false,
                jobs: 0,
            },
            Some((door, jobs)) => SandboxState {
                running: *door.lock().await,
                jobs,
            },
        }
    }

    /// Stops a user's machine and whatever runs in it. With `erase`, also
    /// deletes its files.
    pub async fn stop(&self, user_id: Uuid, erase: bool) -> Result<()> {
        let (_visit, door) = self.visit(user_id);
        let mut running = door.lock().await;
        let name = self.name(user_id);
        if *running || erase {
            let _ = container(&["rm", "-f", &name], SHORT).await;
            *running = false;
        }
        if erase
            && container(&["volume", "inspect", &name], SHORT)
                .await
                .is_ok()
        {
            container(&["volume", "rm", &name], SHORT).await?;
        }
        Ok(())
    }

    /// Stops machines that have had nothing to do for `idle`.
    pub async fn rest(&self, idle: Duration) {
        let machines: Vec<(Uuid, Arc<tokio::sync::Mutex<bool>>)> = {
            let machines = self.0.machines.lock().expect("no panics while held");
            let resting = machines
                .iter()
                .filter(|(_, m)| m.jobs == 0 && m.last_used.elapsed() >= idle);
            resting.map(|(id, m)| (*id, m.door.clone())).collect()
        };
        for (user_id, door) in machines {
            let mut running = door.lock().await;
            let busy = {
                let machines = self.0.machines.lock().expect("no panics while held");
                machines.get(&user_id).is_none_or(|m| m.jobs > 0)
            };
            if *running && !busy {
                let _ = container(&["rm", "-f", &self.name(user_id)], SHORT).await;
                *running = false;
            }
        }
    }

    /// Removes machines left by a crash. Disks are only ever deleted when
    /// asked to, since they hold users' files.
    pub async fn remove_leftovers(&self) {
        // Not installed or not running: then there is nothing to remove.
        let Ok(machines) = container(&["ls", "-a", "-q"], SHORT).await else {
            return;
        };
        for name in machines.lines().filter(|n| n.starts_with(&self.0.prefix)) {
            let in_use = {
                let machines = self.0.machines.lock().expect("no panics while held");
                machines.keys().any(|id| self.name(*id) == name)
            };
            if !in_use {
                let _ = container(&["rm", "-f", name], SHORT).await;
            }
        }
    }

    pub async fn stop_all(&self) {
        let ids: Vec<Uuid> = {
            let machines = self.0.machines.lock().expect("no panics while held");
            machines.keys().copied().collect()
        };
        for id in ids {
            let _ = self.stop(id, false).await;
        }
    }
}
