//! Running Secret in the background, starting at login.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};

use crate::database::{Database, home};

/// The operating system's way of keeping a program running.
pub trait ServiceManager {
    fn is_installed(&self) -> bool;
    /// Installs and starts the service. Replaces an earlier installation.
    fn install(&self, db: &Database) -> anyhow::Result<()>;
    fn uninstall(&self) -> anyhow::Result<()>;
    /// Until the next login, or until it is started.
    fn stop(&self) -> anyhow::Result<()>;
    fn start(&self) -> anyhow::Result<()>;
    fn log_file(&self) -> PathBuf;
    /// Whether what the service runs may use Calendar and Reminders. With
    /// `ask`, the system asks the person at the screen first.
    fn mac_access(&self, ask: bool) -> anyhow::Result<String>;
}

pub fn manager() -> anyhow::Result<Box<dyn ServiceManager>> {
    if cfg!(target_os = "macos") {
        let home = home()?;
        Ok(Box::new(LaunchAgent {
            label: "secret-harness.server".into(),
            folder: home.join("Library/LaunchAgents"),
            log: home.join("Library/Logs/Secret/server.log"),
        }))
    } else {
        bail!("running as a background service is only supported on macOS so far")
    }
}

struct LaunchAgent {
    label: String,
    folder: PathBuf,
    log: PathBuf,
}

impl LaunchAgent {
    fn plist_path(&self) -> PathBuf {
        self.folder.join(format!("{}.plist", self.label))
    }

    fn plist(&self, program: &Path, config: &Path) -> String {
        let text = |path: &Path| escape(&path.to_string_lossy());
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>{label}</string>
    <key>ProgramArguments</key>
    <array><string>{program}</string><string>serve</string></array>
    <key>EnvironmentVariables</key>
    <dict><key>SECRET_CONFIG</key><string>{config}</string></dict>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
    <key>ThrottleInterval</key><integer>10</integer>
    <key>StandardOutPath</key><string>{log}</string>
    <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
            label = escape(&self.label),
            program = text(program),
            config = text(config),
            log = text(&self.log),
        )
    }

    fn domain() -> anyhow::Result<String> {
        let output = Command::new("id").arg("-u").output()?;
        Ok(format!("gui/{}", String::from_utf8(output.stdout)?.trim()))
    }

    /// Stops the service if it is loaded.
    fn unload(&self) -> anyhow::Result<()> {
        let target = format!("{}/{}", Self::domain()?, self.label);
        let loaded = || {
            let output = Command::new("launchctl").args(["print", &target]).output();
            output.is_ok_and(|o| o.status.success())
        };
        if !loaded() {
            return Ok(());
        }
        launchctl(&["bootout", &target])?;
        // Unloading continues after the command returns.
        for _ in 0..50 {
            if !loaded() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        bail!("the running service did not stop")
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn launchctl(args: &[&str]) -> anyhow::Result<()> {
    let output = Command::new("launchctl").args(args).output()?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("launchctl {} failed: {}", args[0], error.trim());
    }
    Ok(())
}

impl ServiceManager for LaunchAgent {
    fn is_installed(&self) -> bool {
        self.plist_path().exists()
    }

    fn install(&self, db: &Database) -> anyhow::Result<()> {
        // The service does not see this terminal's environment, so whatever
        // database is in use now has to be written down.
        db.save()?;
        let program = std::env::current_exe()?.canonicalize()?;
        let config = std::path::absolute(db.config_path())?;
        fs::create_dir_all(&self.folder)?;
        fs::create_dir_all(self.log.parent().context("the log path has no folder")?)?;
        fs::write(self.plist_path(), self.plist(&program, &config))?;
        self.start()
    }

    fn uninstall(&self) -> anyhow::Result<()> {
        self.unload()?;
        match fs::remove_file(self.plist_path()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    fn stop(&self) -> anyhow::Result<()> {
        self.unload()
    }

    fn start(&self) -> anyhow::Result<()> {
        if !self.is_installed() {
            bail!("the service is not installed; run `secret service install`");
        }
        self.unload()?;
        let path = self.plist_path();
        launchctl(&["bootstrap", &Self::domain()?, &path.to_string_lossy()])
    }

    fn log_file(&self) -> PathBuf {
        self.log.clone()
    }

    fn mac_access(&self, ask: bool) -> anyhow::Result<String> {
        Ok(crate::mac::of_service(ask)?.to_string())
    }
}

/// Runs this program once as a background service, and returns what it
/// prints. It then acts with the service's macOS permissions.
pub fn run_once(label: &str, args: &[&str], limit: Duration) -> anyhow::Result<String> {
    if !cfg!(target_os = "macos") {
        bail!("this is only for macOS");
    }
    let folder = std::env::temp_dir().join(format!("secret-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&folder)?;
    let (plist, out) = (folder.join("job.plist"), folder.join("out"));
    let text = |s: &str| format!("<string>{}</string>", escape(s));
    let program = std::env::current_exe()?.canonicalize()?;
    let mut words = text(&program.to_string_lossy());
    words.extend(args.iter().map(|a| text(a)));
    let job = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
         <key>Label</key>{}<key>ProgramArguments</key><array>{words}</array>\
         <key>RunAtLoad</key><true/><key>StandardOutPath</key>{out}<key>StandardErrorPath</key>{out}\
         </dict></plist>",
        text(label),
        out = text(&out.to_string_lossy()),
    );
    let result = (|| {
        fs::write(&plist, job)?;
        let domain = LaunchAgent::domain()?;
        let target = format!("{domain}/{label}");
        // Left over if an earlier one was interrupted.
        let _ = Command::new("launchctl")
            .args(["bootout", &target])
            .output();
        launchctl(&["bootstrap", &domain, &plist.to_string_lossy()])?;
        let started = Instant::now();
        let mut printed = String::new();
        while started.elapsed() < limit && !printed.ends_with('\n') {
            std::thread::sleep(Duration::from_millis(100));
            printed = fs::read_to_string(&out).unwrap_or_default();
        }
        let _ = Command::new("launchctl")
            .args(["bootout", &target])
            .output();
        Ok(printed)
    })();
    let _ = fs::remove_dir_all(&folder);
    result
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn the_launch_agent_is_valid_even_with_odd_paths() {
        let agent = LaunchAgent {
            label: "test".into(),
            folder: "/unused".into(),
            log: "/tmp/a & b/<log>".into(),
        };
        let file = std::env::temp_dir().join(format!("{}.plist", uuid::Uuid::new_v4()));
        fs::write(
            &file,
            agent.plist(Path::new("/x & y/secret"), Path::new("/c")),
        )
        .unwrap();
        let read = |key: &str| {
            let output = Command::new("plutil")
                .args(["-extract", key, "raw", "-o", "-"])
                .arg(&file)
                .output()
                .unwrap();
            assert!(output.status.success(), "{key}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        assert_eq!(read("ProgramArguments.0"), "/x & y/secret");
        assert_eq!(read("StandardErrorPath"), "/tmp/a & b/<log>");
        fs::remove_file(file).unwrap();
    }
}
