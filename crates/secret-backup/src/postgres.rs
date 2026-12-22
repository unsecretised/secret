//! Postgres's own programs.

use std::path::{Path, PathBuf};
use std::process::Command;

use url::Url;

use crate::{BackupError, Result};

/// Homebrew does not put every version of Postgres on the path. The newest
/// one is right, as it can also read older servers.
fn find(name: &str) -> Result<PathBuf> {
    let mut versions: Vec<(u32, PathBuf)> =
        ["/opt/homebrew/opt", "/usr/local/opt", "/usr/lib/postgresql"]
            .iter()
            .filter_map(|folder| std::fs::read_dir(folder).ok())
            .flatten()
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                let name = path.file_name()?.to_str()?;
                let version = name
                    .strip_prefix("postgresql@")
                    .unwrap_or(name)
                    .parse()
                    .ok()?;
                Some((version, path.join("bin")))
            })
            .collect();
    versions.sort_unstable_by(|a, b| b.cmp(a));
    let usual = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from);
    let mut all = versions.into_iter().map(|(_, folder)| folder).chain(usual);
    let found = all.find_map(|folder| Some(folder.join(name)).filter(|p| p.is_file()));
    found.ok_or_else(|| BackupError::Refused(format!("{name} is missing; it comes with Postgres")))
}

/// Its password goes into the environment, as everyone can see arguments.
fn command(name: &str, url: &str) -> Result<Command> {
    let wrong = |_| BackupError::Refused("the database URL is not valid".into());
    let mut url = Url::parse(url).map_err(wrong)?;
    let mut command = Command::new(find(name)?);
    if let Some(password) = url.password() {
        // In a URL it may be written with percent signs.
        let query = format!("p={}", password.replace('+', "%2B"));
        if let Some((_, password)) = url::form_urlencoded::parse(query.as_bytes()).next() {
            command.env("PGPASSWORD", password.as_ref());
        }
        let _ = url.set_password(None);
    }
    command.arg("--no-password").arg(format!("--dbname={url}"));
    Ok(command)
}

fn run(name: &str, mut command: Command) -> Result<()> {
    let output = command.output()?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stderr);
    let text: String = text.trim().chars().take(1500).collect();
    Err(BackupError::Refused(format!("{name} failed: {text}")))
}

/// Everything as it was at one moment.
pub fn dump(url: &str, file: &Path) -> Result<()> {
    let mut command = command("pg_dump", url)?;
    command
        .args(["--format=custom", "--no-owner", "--compress=1", "--file"])
        .arg(file);
    run("pg_dump", command)
}

/// Fills an empty database, as the owner of what is in it.
pub fn restore(url: &str, file: &Path) -> Result<()> {
    let mut command = command("pg_restore", url)?;
    // Comments are only on pgvector, which belongs to an administrator.
    command.args([
        "--exit-on-error",
        "--single-transaction",
        "--no-owner",
        "--no-comments",
    ]);
    command.arg(file);
    run("pg_restore", command)
}
