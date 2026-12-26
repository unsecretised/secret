//! `secret update`: another version in place of this one, with a way back.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use clap::Args;
use secret_db::bootstrap;
use secret_settings::{Registry, SettingsService, keys};
use sha2::{Digest, Sha256};

use crate::backup;
use crate::database::{DEFAULT_ADMIN_URL, Database};
use crate::service::ServiceManager;

#[derive(Args)]
pub struct UpdateArgs {
    /// The release archive (.tar.gz), or a program that you built
    file: PathBuf,
    /// Postgres URL of a role that may create databases
    #[arg(long, default_value = DEFAULT_ADMIN_URL)]
    admin_url: String,
}

/// If there is a file with its hash next to it, as with releases.
fn check_hash(file: &Path) -> anyhow::Result<bool> {
    let mut beside = file.as_os_str().to_owned();
    beside.push(".sha256");
    let expected = match fs::read_to_string(&beside) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let mut hash = Sha256::new();
    let mut read = File::open(file)?;
    let mut buffer = vec![0; 1 << 16];
    loop {
        match read.read(&mut buffer)? {
            0 => break,
            count => hash.update(&buffer[..count]),
        }
    }
    let hash: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if expected.split_whitespace().next() != Some(&hash) {
        bail!(
            "{} is not as it was released: its hash is another one",
            file.display()
        );
    }
    Ok(true)
}

/// Puts the program next to the one that is in use, under another name.
fn unpack(file: &Path, target: &Path) -> anyhow::Result<PathBuf> {
    let new = target.with_extension("new");
    let _ = fs::remove_file(&new);
    let options = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&new);
    let mut out = options.with_context(|| format!("could not write {}", new.display()))?;
    let mut start = [0; 2];
    let mut read =
        File::open(file).with_context(|| format!("could not open {}", file.display()))?;
    read.read_exact(&mut start).context("the file is empty")?;
    let read = File::open(file)?;
    if start == [0x1f, 0x8b] {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(read));
        for entry in archive.entries()? {
            let mut entry = entry?;
            if entry.header().entry_type().is_file() && entry.path()?.ends_with("secret") {
                io::copy(&mut entry, &mut out)?;
                out.sync_all()?;
                return Ok(new);
            }
        }
        let _ = fs::remove_file(&new);
        bail!("there is no program named secret in the archive");
    }
    io::copy(&mut io::BufReader::new(read), &mut out)?;
    out.sync_all()?;
    Ok(new)
}

fn ask(program: &Path, args: &[&str], db: &Database) -> anyhow::Result<String> {
    let output = Command::new(program)
        .args(args)
        .envs(db.environment())
        .output();
    let output = output.with_context(|| format!("could not run {}", program.display()))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!(
            "`secret {}` of the new version failed: {}",
            args.join(" "),
            error.trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Where the server on this machine is.
pub async fn address(settings: &SettingsService) -> anyhow::Result<String> {
    let ip: std::net::IpAddr = settings
        .system(keys::BIND_ADDRESS)
        .await?
        .as_str()
        .context("not a string")?
        .parse()?;
    let ip = match ip.is_unspecified() {
        true => "127.0.0.1".parse()?,
        false => ip,
    };
    let port = settings
        .system(keys::PORT)
        .await?
        .as_u64()
        .context("not a number")?;
    let address = std::net::SocketAddr::new(ip, u16::try_from(port)?);
    Ok(format!("http://{address}"))
}

pub async fn run(
    args: UpdateArgs,
    db: &Database,
    manager: &dyn ServiceManager,
) -> anyhow::Result<()> {
    let target = std::env::current_exe()?.canonicalize()?;
    if !check_hash(&args.file)? {
        println!("There is no .sha256 file next to it, so it is not checked.");
    }
    let new = unpack(&args.file, &target)?;
    let done = prepare_and_swap(&args, db, manager, &target, &new).await;
    let _ = fs::remove_file(&new);
    done
}

async fn prepare_and_swap(
    args: &UpdateArgs,
    db: &Database,
    manager: &dyn ServiceManager,
    target: &Path,
    new: &Path,
) -> anyhow::Result<()> {
    let version = ask(new, &["--version"], db)?;
    println!("Updating to {version}, from {}.", env!("CARGO_PKG_VERSION"));
    let pool = secret_db::connect(&db.app_url)
        .await
        .context("could not connect to Postgres; try `secret doctor`")?;
    if secret_db::pending_migrations(&pool).await? > 0 {
        bail!("the database needs an update; run `secret migrate`");
    }
    // Of the same pool, as Postgres copies the database only once all
    // connections to it are closed.
    let settings = SettingsService::new(pool.clone(), Arc::new(Registry::builtin()));
    let saved = backup::make(db, &pool, &settings, None).await;
    let saved = saved.context("could not make a backup first, so nothing was changed")?;
    match &saved {
        Some(made) => println!("Made a backup first: {}.", made.path.display()),
        None => println!("Backups are not set up, so only the database is copied."),
    }
    let url = address(&settings).await? + "/health/ready";
    pool.close().await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let healthy = async || {
        let answer = client.get(&url).send().await;
        answer.is_ok_and(|a| a.status().is_success())
    };
    let kept = swap(
        Swap {
            db,
            admin: &args.admin_url,
            manager,
            target,
            new,
            patience: Duration::from_secs(60),
        },
        healthy,
    )
    .await?;
    match kept {
        Some(name) if saved.is_some() => bootstrap::drop_database(&args.admin_url, &name).await?,
        Some(name) => println!("The old database is kept as {name}. Delete it once you are sure."),
        None => {}
    }
    println!(
        "Done. The version before is kept as {}.",
        previous(target).display()
    );
    if !manager.is_installed() {
        println!("Start Secret as usual.");
    }
    Ok(())
}

fn previous(target: &Path) -> PathBuf {
    target.with_extension("previous")
}

struct Swap<'a> {
    db: &'a Database,
    admin: &'a str,
    manager: &'a dyn ServiceManager,
    /// The program in use, and the one to take its place.
    target: &'a Path,
    new: &'a Path,
    /// How long it may take to start.
    patience: Duration,
}

/// Puts the new version in place and starts it. If it does not work, all is
/// as before. Returns the name of a copy of the old database, if it had to be
/// changed.
async fn swap(s: Swap<'_>, healthy: impl AsyncFn() -> bool) -> anyhow::Result<Option<String>> {
    let service = s.manager.is_installed();
    if service {
        s.manager.stop()?;
    }
    let mut copy = None;
    let mut swapped = false;
    let result = async {
        // A server that was started by hand, or is still finishing.
        let mut claim = secret_db::claim_server(&s.db.app_url).await?;
        for _ in 0..60 {
            if claim.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            claim = secret_db::claim_server(&s.db.app_url).await?;
        }
        if claim.is_none() {
            bail!("a Secret server that is not the background service is running; stop it first");
        }
        drop(claim);
        if ask(s.new, &["migrate", "--pending"], s.db)? != "0" {
            let name = s.db.name()?;
            let stamp = jiff::Timestamp::now().strftime("%Y%m%d%H%M%S");
            let old = format!("{name}_old_{stamp}");
            let copied = bootstrap::copy_database(s.admin, &name, &old).await;
            copied.context("could not copy the database")?;
            copy = Some(old);
        }
        fs::copy(s.target, previous(s.target)).context("could not keep the old version")?;
        fs::rename(s.new, s.target)?;
        swapped = true;
        ask(s.target, &["migrate"], s.db)?;
        if service {
            s.manager.start()?;
            wait(s.patience, healthy).await?;
        }
        Ok(())
    };
    let Err(error) = result.await else {
        return Ok(copy);
    };
    let back = go_back(&s, service, swapped, copy.as_deref()).await;
    Err(match back {
        Ok(()) => error.context("the update did not work, and all is as before"),
        Err(back) => error.context(format!(
            "the update did not work, and going back failed ({back:#}). The old program is {}{}",
            previous(s.target).display(),
            copy.map(|c| format!(", and the old database {c}"))
                .unwrap_or_default()
        )),
    })
}

async fn wait(patience: Duration, healthy: impl AsyncFn() -> bool) -> anyhow::Result<()> {
    let until = tokio::time::Instant::now() + patience;
    while tokio::time::Instant::now() < until {
        if healthy().await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!("the new version did not start; `secret logs` may say why")
}

async fn go_back(
    s: &Swap<'_>,
    service: bool,
    swapped: bool,
    copy: Option<&str>,
) -> anyhow::Result<()> {
    if service {
        s.manager.stop()?;
    }
    if swapped {
        // In place of the program, not into it, as it may still be running.
        let old = s.target.with_extension("back");
        fs::copy(previous(s.target), &old)?;
        fs::set_permissions(&old, fs::Permissions::from_mode(0o755))?;
        fs::rename(old, s.target)?;
    }
    if let Some(copy) = copy {
        let name = s.db.name()?;
        if swapped {
            bootstrap::remove_database(s.admin, &name).await?;
            bootstrap::rename_database(s.admin, copy, &name).await?;
        } else {
            bootstrap::drop_database(s.admin, copy).await?;
        }
    }
    if service {
        s.manager.start()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use secret_db::testing::TestDb;

    use super::*;

    /// Runs whatever is in place of the program, which says if it works.
    struct Fake {
        target: PathBuf,
        running: Cell<bool>,
        installed: bool,
    }

    impl ServiceManager for Fake {
        fn is_installed(&self) -> bool {
            self.installed
        }
        fn install(&self, _: &Database) -> anyhow::Result<()> {
            unreachable!()
        }
        fn uninstall(&self) -> anyhow::Result<()> {
            unreachable!()
        }
        fn stop(&self) -> anyhow::Result<()> {
            self.running.set(false);
            Ok(())
        }
        fn start(&self) -> anyhow::Result<()> {
            let works = Command::new(&self.target).arg("serve").status()?.success();
            self.running.set(works);
            Ok(())
        }
        fn log_file(&self) -> PathBuf {
            unreachable!()
        }
        fn mac_access(&self, _: bool) -> anyhow::Result<String> {
            unreachable!()
        }
    }

    fn program(path: &Path, pending: &str, migrate: &str, serve: &str) {
        let text = format!(
            "#!/bin/sh\ncase \"$*\" in\n'migrate --pending') echo {pending};;\nmigrate) {migrate};;\nserve) {serve};;\nesac\n"
        );
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn an_update_that_does_not_work_is_undone() {
        let test = TestDb::new().await;
        test.app.close().await;
        let folder = tempfile::tempdir().unwrap();
        let (target, new) = (
            folder.path().join("secret"),
            folder.path().join("secret.new"),
        );
        let db = Database::for_test(
            &test.app_url,
            &test.owner_url,
            folder.path().join("config.json"),
        );
        let admin = std::env::var("SECRET_TEST_ADMIN_URL");
        let admin = admin.as_deref().unwrap_or(DEFAULT_ADMIN_URL);
        let psql = |sql: &str| format!("psql -q \"$SECRET_OWNER_DATABASE_URL\" -c '{sql}'");
        let has_table = async |name: &str| {
            let pool = secret_db::connect_with(&test.owner_url, 1).await.unwrap();
            let sql = "SELECT to_regclass($1) IS NOT NULL";
            let found: bool = sqlx::query_scalar(sql)
                .bind(name)
                .fetch_one(&pool)
                .await
                .unwrap();
            pool.close().await;
            found
        };
        let manager = Fake {
            target: target.clone(),
            running: Cell::new(true),
            installed: true,
        };
        let update = async || {
            let swap = Swap {
                db: &db,
                admin,
                manager: &manager,
                target: &target,
                new: &new,
                patience: Duration::from_secs(1),
            };
            super::swap(swap, async || manager.running.get()).await
        };
        let old = |path: &Path| fs::read_to_string(path).unwrap().contains("echo old");
        program(&target, "0", "echo old", "true");

        // Changes the database, and then does not start.
        program(&new, "1", &psql("CREATE TABLE extra ()"), "false");
        let error = format!("{:#}", update().await.unwrap_err());
        assert!(
            error.contains("all is as before") && error.contains("did not start"),
            "{error}"
        );
        assert!(old(&target) && manager.running.get() && !has_table("extra").await);
        // Fails half-way through changing it.
        let half = format!("{} && false", psql("CREATE TABLE extra ()"));
        program(&new, "1", &half, "true");
        assert!(update().await.is_err());
        assert!(old(&target) && manager.running.get() && !has_table("extra").await);

        // One that works.
        program(&new, "1", &psql("CREATE TABLE extra ()"), "true");
        let copy = update().await.unwrap().unwrap();
        assert!(!old(&target) && old(&previous(&target)));
        assert!(manager.running.get() && has_table("extra").await);
        assert!(bootstrap::exists(admin, &copy).await.unwrap());
        bootstrap::drop_database(admin, &copy).await.unwrap();
    }

    /// Postgres copies a database only if nobody is connected to it.
    #[tokio::test]
    async fn an_update_is_not_in_its_own_way() {
        let test = TestDb::new().await;
        test.app.close().await;
        let folder = tempfile::tempdir().unwrap();
        let (target, new) = (
            folder.path().join("secret"),
            folder.path().join("secret.new"),
        );
        let config = folder.path().join("config.json");
        let db = Database::for_test(&test.app_url, &test.owner_url, config);
        let admin = std::env::var("SECRET_TEST_ADMIN_URL");
        let args = UpdateArgs {
            file: new.clone(),
            admin_url: admin.unwrap_or(DEFAULT_ADMIN_URL.into()),
        };
        let manager = Fake {
            target: target.clone(),
            running: Cell::new(false),
            installed: false,
        };
        program(&target, "0", "echo old", "true");
        program(&new, "1", "true", "true");
        let done = prepare_and_swap(&args, &db, &manager, &target, &new).await;
        let start = format!("{}_old_", db.name().unwrap());
        let copies = bootstrap::names(&args.admin_url, &start).await.unwrap();
        for copy in &copies {
            bootstrap::drop_database(&args.admin_url, copy)
                .await
                .unwrap();
        }
        done.unwrap();
        assert_eq!(copies.len(), 1);
    }

    #[test]
    fn releases_are_checked_and_unpacked() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        let file = File::create(path("r.tar.gz")).unwrap();
        let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
            file,
            flate2::Compression::fast(),
        ));
        for (name, text) in [
            ("secret-1/README.md", "read me"),
            ("secret-1/secret", "program"),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            archive
                .append_data(&mut header, name, text.as_bytes())
                .unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap();
        let archive = path("r.tar.gz");
        assert!(!check_hash(&archive).unwrap());
        let hash: String = Sha256::digest(fs::read(&archive).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        fs::write(path("r.tar.gz.sha256"), format!("{hash}  r.tar.gz\n")).unwrap();
        assert!(check_hash(&archive).unwrap());
        let new = unpack(&archive, &path("secret")).unwrap();
        assert_eq!(fs::read_to_string(new).unwrap(), "program");
        fs::write(path("r.tar.gz.sha256"), "00").unwrap();
        assert!(check_hash(&archive).is_err());
    }
}
