//! `secret backup` and `secret restore`.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, bail};
use clap::{Args, Subcommand};
use secret_backup::{BackupKey, Made, Source};
use secret_core::Engine;
use secret_db::{PgPool, begin_system, bootstrap, notifications};
use secret_settings::{Context, SettingsService, keys};
use secret_types::Actor;
use secret_vault::{KeySource, Vault};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::database::{DEFAULT_ADMIN_URL, Database, home};

/// Of the key for new backups, among the server's secrets.
const KEY: &str = "backup.key";

#[derive(Args)]
pub struct BackupArgs {
    #[command(subcommand)]
    command: Option<BackupCommand>,
    /// Put it here instead of the folder in the setting backup.folder
    #[arg(long)]
    to: Option<PathBuf>,
}

#[derive(Subcommand)]
enum BackupCommand {
    /// Choose the passphrase for new backups, and turn on daily ones
    Setup {
        #[command(flatten)]
        passphrase: Passphrase,
    },
    /// Show what is set up, and the backups there are
    Status,
}

#[derive(Args)]
struct Passphrase {
    /// Read the passphrase from the first line of this file instead of asking
    #[arg(long)]
    passphrase_file: Option<PathBuf>,
}

impl Passphrase {
    fn get(&self, twice: bool) -> anyhow::Result<Zeroizing<String>> {
        if let Some(path) = &self.passphrase_file {
            let text = std::fs::read_to_string(path).map(Zeroizing::new);
            let text = text.with_context(|| format!("could not read {}", path.display()))?;
            return Ok(Zeroizing::new(text.lines().next().unwrap_or("").to_owned()));
        }
        let ask = |text| rpassword::prompt_password(text).map(Zeroizing::new);
        let first = ask("Passphrase: ").context("could not ask; use --passphrase-file")?;
        if twice && *ask("Once more: ")? != *first {
            bail!("the two are different");
        }
        Ok(first)
    }
}

#[derive(Args)]
pub struct RestoreArgs {
    /// The backup
    #[arg(required_unless_present = "undo")]
    file: Option<PathBuf>,
    /// Put everything back after a restore that was cut off
    #[arg(long, conflicts_with_all = ["check", "replace"])]
    undo: bool,
    /// Only make sure that all of it can be read. Changes nothing
    #[arg(long)]
    check: bool,
    /// Put it in place of what is there now, which is set aside, not deleted
    #[arg(long)]
    replace: bool,
    /// Postgres URL of a role that may create roles and databases
    #[arg(long, default_value = DEFAULT_ADMIN_URL)]
    admin_url: String,
    #[command(flatten)]
    passphrase: Passphrase,
}

/// Where backups go: if nobody chose, next to everything else of Secret.
async fn folder(db: &Database, settings: &SettingsService) -> anyhow::Result<PathBuf> {
    let chosen = settings
        .get(&Actor::SERVER, &Context::default(), keys::BACKUP_FOLDER)
        .await?;
    if chosen.source.is_none() {
        let own = db.config_path().parent().context("no folder")?;
        std::fs::create_dir_all(own)?;
        return Ok(own.join("backups"));
    }
    let folder = chosen.value.as_str().unwrap_or_default();
    Ok(match folder.strip_prefix("~/") {
        Some(rest) => home()?.join(rest),
        None => folder.into(),
    })
}

async fn load_key(pool: &PgPool, source: &KeySource) -> anyhow::Result<Option<BackupKey>> {
    let mut tx = begin_system(pool).await?;
    let sealed = notifications::server_secret(&mut tx, KEY).await?;
    drop(tx);
    let Some((sealed, _)) = sealed else {
        return Ok(None);
    };
    let text = Vault::open(source, false)?.unseal(KEY, &sealed)?;
    Ok(Some(serde_json::from_str(&text)?))
}

/// `None` if there is no passphrase yet.
pub async fn make(
    db: &Database,
    pool: &PgPool,
    settings: &SettingsService,
    to: Option<PathBuf>,
) -> anyhow::Result<Option<Made>> {
    let Some(key) = load_key(pool, &db.key_source()).await? else {
        return Ok(None);
    };
    let to = match to {
        Some(folder) => folder,
        None => folder(db, settings).await?,
    };
    let (db, data) = (db.clone(), db.data_folder()?);
    let work = move || {
        std::fs::create_dir_all(&data)?;
        let source = Source {
            database_url: &db.owner_url,
            data: &data,
            master_key: db.key_source().export()?,
            version: env!("CARGO_PKG_VERSION"),
        };
        anyhow::Ok(secret_backup::create(&source, &key, &to)?)
    };
    Ok(Some(tokio::task::spawn_blocking(work).await??))
}

pub fn size(bytes: u64) -> String {
    match bytes as f64 {
        b if b < 1e6 => format!("{:.0} KB", (b / 1e3).ceil()),
        b if b < 1e9 => format!("{:.1} MB", b / 1e6),
        b => format!("{:.1} GB", b / 1e9),
    }
}

pub async fn run(
    args: BackupArgs,
    db: &Database,
    pool: &PgPool,
    settings: &SettingsService,
) -> anyhow::Result<()> {
    match args.command {
        None => {
            let Some(made) = make(db, pool, settings, args.to).await? else {
                bail!("choose a passphrase first, with `secret backup setup`");
            };
            println!("Saved {} ({}).", made.path.display(), size(made.bytes));
            for file in &made.skipped {
                println!("Could not be read, so it is not in there: {file}");
            }
            println!("Not in there: what users installed in their sandboxes.");
        }
        Some(BackupCommand::Setup { passphrase }) => {
            let had_one = load_key(pool, &db.key_source()).await?.is_some();
            println!(
                "The passphrase opens your backups, which include all stored keys and passwords. Nobody can recover it, so keep it somewhere other than this Mac."
            );
            let passphrase = passphrase.get(true)?;
            let key = BackupKey::new(&passphrase)?;
            let vault = secret_models::open_vault(pool, &db.key_source()).await?;
            let sealed = vault.seal(KEY, &serde_json::to_string(&key)?);
            let mut tx = begin_system(pool).await?;
            notifications::set_server_secret(&mut tx, KEY, Some(&sealed)).await?;
            tx.commit().await?;
            if had_one {
                println!("New backups use this passphrase. Older ones keep the one they had.");
            }
            status(db, pool, settings).await?;
        }
        Some(BackupCommand::Status) => status(db, pool, settings).await?,
    }
    Ok(())
}

/// Whether both are on the same drive, as far as can be told.
fn same_drive(a: &Path, b: &Path) -> bool {
    let drive = |path: &Path| {
        let there = path.ancestors().find(|p| p.exists());
        there.and_then(|p| p.metadata().ok()).map(|m| m.dev())
    };
    drive(a) == drive(b)
}

async fn status(db: &Database, pool: &PgPool, settings: &SettingsService) -> anyhow::Result<()> {
    if load_key(pool, &db.key_source()).await?.is_none() {
        println!("Backups are off. Turn them on with `secret backup setup`.");
        return Ok(());
    }
    let folder = folder(db, settings).await?;
    let hours = settings.system(keys::BACKUP_HOURS).await?;
    let keep = settings.system(keys::BACKUP_KEEP).await?;
    match hours.as_i64() {
        Some(0) => println!(
            "Only when you run `secret backup`, in {}.",
            folder.display()
        ),
        _ => println!(
            "Every {hours} hours while Secret runs, in {}. The newest {keep} are kept.",
            folder.display()
        ),
    }
    if same_drive(&folder, &db.data_folder()?) {
        println!(
            "This is the same drive as Secret's data, so both would be lost with it. Choose another with `secret settings set backup.folder <folder>`."
        );
    }
    for path in secret_backup::list(&folder)?.iter().take(20) {
        let bytes = path.metadata().map_or(0, |m| m.len());
        println!("{}  {}", path.display(), size(bytes));
    }
    Ok(())
}

/// For `secret doctor`: why there are no recent backups, if so.
pub async fn problem(
    db: &Database,
    pool: &PgPool,
    settings: &SettingsService,
) -> anyhow::Result<Option<String>> {
    if load_key(pool, &db.key_source()).await?.is_none() {
        return Ok(Some("no passphrase yet; run `secret backup setup`".into()));
    }
    let folder = folder(db, settings).await?;
    let hours = settings
        .system(keys::BACKUP_HOURS)
        .await?
        .as_i64()
        .unwrap_or(24);
    let newest = secret_backup::list(&folder)?
        .first()
        .and_then(|p| secret_backup::made_at(p));
    let age = newest.map(|at| at.duration_until(jiff::Timestamp::now()).as_hours());
    Ok(match age {
        None => Some(format!("there are none in {}", folder.display())),
        Some(age) if age > 2 * hours.max(24) => {
            Some(format!("the newest is {} days old", age / 24))
        }
        Some(_) => None,
    })
}

/// Makes backups when they are due, until the server stops.
pub async fn keep_making(db: Database, pool: PgPool, settings: SettingsService, engine: Engine) {
    let mut often = tokio::time::interval(Duration::from_secs(600));
    loop {
        often.tick().await;
        match make_if_due(&db, &pool, &settings).await {
            Ok(None) => {}
            Ok(Some(made)) => {
                tracing::info!(path = %made.path.display(), bytes = made.bytes, "made a backup");
                if !made.skipped.is_empty() {
                    let count = made.skipped.len();
                    tracing::warn!(
                        count,
                        first = made.skipped[0],
                        "files that could not be read are not in the backup"
                    );
                }
            }
            Err(error) => {
                let why = format!("{error:#}");
                tracing::error!(error = why, "could not make a backup");
                if let Err(error) = engine
                    .tell_admins("backup_failed", "No backup was made", &why)
                    .await
                {
                    tracing::error!(%error, "could not tell the admins");
                }
            }
        }
    }
}

async fn make_if_due(
    db: &Database,
    pool: &PgPool,
    settings: &SettingsService,
) -> anyhow::Result<Option<Made>> {
    let hours = settings
        .system(keys::BACKUP_HOURS)
        .await?
        .as_i64()
        .unwrap_or(0);
    let folder = folder(db, settings).await?;
    let newest = secret_backup::list(&folder)?
        .first()
        .and_then(|p| secret_backup::made_at(p));
    let recent =
        newest.is_some_and(|at| at.duration_until(jiff::Timestamp::now()).as_hours() < hours);
    if hours == 0 || recent {
        return Ok(None);
    }
    let Some(made) = make(db, pool, settings, None).await? else {
        return Ok(None);
    };
    let keep = settings
        .system(keys::BACKUP_KEEP)
        .await?
        .as_u64()
        .unwrap_or(14);
    secret_backup::delete_old(&folder, keep as usize)?;
    Ok(Some(made))
}

// ---- Restore ----

/// What is there now, and what it is called once it is set aside. Kept in a
/// file while things are moved, in case that is cut off.
#[derive(Serialize, Deserialize)]
struct Places {
    stamp: String,
    had_database: bool,
    had_data: bool,
    /// The database, without its server.
    name: String,
    new_name: String,
    old_name: String,
    data: PathBuf,
    new_data: PathBuf,
    old_data: PathBuf,
}

/// Whether a restore was cut off while it moved things.
pub fn half_restored(db: &Database) -> anyhow::Result<bool> {
    Ok(journal(db)?.exists())
}

fn journal(db: &Database) -> anyhow::Result<PathBuf> {
    Ok(db.data_folder()?.with_extension("restoring.json"))
}

/// Settles what an earlier restore left. The caller makes sure that none runs.
async fn clean_up(db: &Database, admin: &str) -> anyhow::Result<()> {
    let (name, data, journal) = (db.name()?, db.data_folder()?, journal(db)?);
    if journal.exists() {
        let places: Places = serde_json::from_slice(&std::fs::read(&journal)?)?;
        undo(db, admin, &places).await?;
        std::fs::remove_file(&journal)?;
        println!("An earlier restore was cut off. Everything is as it was before it.");
    }
    let folder = data.parent().context("the data folder has no parent")?;
    let start = format!("{name}.restoring-");
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&start) {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    for new in bootstrap::names(admin, &format!("{name}_new_")).await? {
        bootstrap::remove_database(admin, &new).await?;
    }
    Ok(())
}

pub async fn restore(args: RestoreArgs, db: &Database) -> anyhow::Result<()> {
    let name = db.name()?;
    let folder = db.data_folder()?;
    let folder = folder.parent().context("the data folder has no parent")?;
    std::fs::create_dir_all(folder)?;
    let lock = std::fs::File::create(folder.join(format!("{name}.restore.lock")))?;
    if lock.try_lock().is_err() {
        bail!("another restore is running");
    }
    if args.undo || !args.check {
        clean_up(db, &args.admin_url).await?;
    }
    let Some(file) = args.file.clone().filter(|_| !args.undo) else {
        return Ok(());
    };
    let stamp = jiff::Timestamp::now().strftime("%Y%m%d%H%M%S").to_string();
    let data = db.data_folder()?;
    let beside = |what: &str| data.with_file_name(format!("{name}.{what}-{stamp}"));
    let staging = beside("restoring");
    let mut places = Places {
        stamp: stamp.clone(),
        had_database: false,
        had_data: data.exists(),
        new_name: format!("{name}_new_{stamp}"),
        old_name: format!("{name}_old_{stamp}"),
        new_data: staging.join(secret_backup::DATA),
        old_data: beside("old"),
        name: name.clone(),
        data: data.clone(),
    };

    // Goes as soon as it is known that no server runs. If there is no database
    // yet, none can.
    let running = matches!(secret_db::claim_server(&db.app_url).await, Ok(None));
    if running && !args.check {
        bail!(
            "Secret is running; stop it first, with `secret service stop` if it runs in the background"
        );
    }
    let passphrase = args.passphrase.get(false)?;
    println!("Reading all of {}.", file.display());
    let into = staging.clone();
    let unpack = move || secret_backup::unpack(&file, &passphrase, &into);
    // Whatever happens, nothing readable stays behind.
    let _cleaner = Remove(staging.clone());
    let about = tokio::select! {
        about = tokio::task::spawn_blocking(unpack) => about??,
        _ = tokio::signal::ctrl_c() => bail!("stopped; nothing was changed"),
    };
    println!(
        "It was made at {} by Secret {}, and is complete.",
        about.made_at, about.version
    );
    if args.check {
        return Ok(());
    }

    let admin = &args.admin_url;
    let exists = bootstrap::exists(admin, &name)
        .await
        .context("could not ask Postgres")?;
    places.had_database = exists;
    // Set up but never used is as good as not there.
    let in_use = (exists && bootstrap::has_users(admin, &name).await?) || has_files(&data);
    if in_use && !args.replace {
        bail!(
            "there is already a Secret here, in the database {name}. Add --replace to put the backup in its place. What is there now is then set aside, not deleted"
        );
    }
    println!("Filling a new database.");
    let mut new_db = db.with_name(&places.new_name)?;
    let filled = tokio::select! {
        filled = fill(&mut new_db, admin, &staging) => filled,
        _ = tokio::signal::ctrl_c() => Err(anyhow::anyhow!("stopped; nothing was changed")),
    };
    let key = match filled {
        Ok(key) => key,
        Err(error) => {
            let _ = bootstrap::remove_database(admin, &places.new_name).await;
            return Err(error);
        }
    };

    if let Err(error) = swap(db, admin, &places, key.as_ref()).await {
        return Err(match undo(db, admin, &places).await {
            Ok(()) => {
                std::fs::remove_file(journal(db)?)?;
                let _ = bootstrap::remove_database(admin, &places.new_name).await;
                error.context("nothing was changed")
            }
            Err(undo) => error.context(format!(
                "and it could not be undone ({undo:#}). Try `secret restore --undo`"
            )),
        });
    }
    // A new Postgres may have asked for new passwords.
    if new_db.app_url != db.with_name(&places.new_name)?.app_url {
        new_db.with_name(&name)?.save()?;
    }
    println!("Restored. Start Secret as usual.");
    if exists {
        println!(
            "What was here before is now the database {}.",
            places.old_name
        );
    }
    if places.old_data.exists() {
        println!("Its files are in {}.", places.old_data.display());
    }
    if in_use {
        println!("Delete them once you are sure that you do not need them.");
    }
    println!(
        "If the backup is from another computer, stop Secret there, or both will do the same scheduled work."
    );
    Ok(())
}

/// Removes a folder when dropped.
struct Remove(PathBuf);

impl Drop for Remove {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn has_files(folder: &Path) -> bool {
    std::fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some())
}

/// Puts the backup into a database of its own. Returns the master key, once
/// it has opened something.
async fn fill(
    new_db: &mut Database,
    admin_url: &str,
    staging: &Path,
) -> anyhow::Result<Option<Zeroizing<String>>> {
    new_db.create(admin_url).await?;
    let (url, dump) = (
        new_db.owner_url.clone(),
        staging.join(secret_backup::DATABASE),
    );
    tokio::task::spawn_blocking(move || secret_backup::restore_database(&url, &dump)).await??;
    new_db.migrate().await?;
    let pool = secret_db::connect(&new_db.app_url).await?;
    if secret_db::unknown_migrations(&pool).await? > 0 {
        bail!("this backup is from a newer Secret; update first");
    }
    let key = secret_backup::take_master_key(staging)?;
    let mut tx = begin_system(&pool).await?;
    let sealed = notifications::server_secret(&mut tx, KEY).await?;
    drop(tx);
    let in_use = secret_models::vault_in_use(&pool).await?;
    pool.close().await;
    match (&key, sealed) {
        (Some(key), Some((sealed, _))) => {
            let opened = Vault::from_text(key)?.unseal(KEY, &sealed);
            opened.context("the master key in the backup does not fit its database")?;
        }
        (None, _) if in_use => bail!("the master key is missing in the backup"),
        _ => {}
    }
    Ok(key)
}

async fn swap(
    db: &Database,
    admin: &str,
    p: &Places,
    key: Option<&Zeroizing<String>>,
) -> anyhow::Result<()> {
    let journal = journal(db)?;
    let part = journal.with_extension("part");
    std::fs::write(&part, serde_json::to_vec(p)?)?;
    std::fs::File::open(&part)?.sync_all()?;
    std::fs::rename(part, &journal)?;
    if p.had_database {
        let renamed = bootstrap::rename_database(admin, &p.name, &p.old_name).await;
        renamed.context("could not set the old database aside; is something still using it?")?;
    }
    bootstrap::rename_database(admin, &p.new_name, &p.name).await?;
    if p.had_data {
        std::fs::rename(&p.data, &p.old_data).context("could not set the old files aside")?;
    }
    std::fs::rename(&p.new_data, &p.data).context("could not put the files in place")?;
    let old = match key {
        Some(key) => db.key_source().import(key, &p.stamp)?,
        None => None,
    };
    std::fs::remove_file(journal)?;
    if let Some(old) = old {
        println!("The old master key is kept as {old}.");
    }
    Ok(())
}

/// Whatever [`swap`] got to, everything is as before afterwards. Can itself be
/// cut off, and done again.
async fn undo(db: &Database, admin: &str, p: &Places) -> anyhow::Result<()> {
    db.key_source().undo_import(&p.stamp)?;
    let old_is_aside = p.old_data.exists();
    if p.data.exists() && !p.new_data.exists() && (old_is_aside || !p.had_data) {
        std::fs::rename(&p.data, &p.new_data)?;
    }
    if old_is_aside {
        std::fs::rename(&p.old_data, &p.data)?;
    }
    let old_is_aside = bootstrap::exists(admin, &p.old_name).await?;
    let new_is_there = bootstrap::exists(admin, &p.new_name).await?;
    let one_is_there = bootstrap::exists(admin, &p.name).await?;
    if one_is_there && !new_is_there && (old_is_aside || !p.had_database) {
        bootstrap::rename_database(admin, &p.name, &p.new_name).await?;
    }
    if old_is_aside {
        bootstrap::rename_database(admin, &p.old_name, &p.name).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use secret_db::testing::TestDb;

    use super::*;

    /// Cuts a restore off after each of its steps.
    #[tokio::test]
    async fn a_restore_that_was_cut_off_is_undone() {
        let test = TestDb::new().await;
        test.app.close().await;
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("config.json");
        let db = Database::for_test(&test.app_url, &test.owner_url, config);
        let admin = std::env::var("SECRET_TEST_ADMIN_URL");
        let admin = admin.as_deref().unwrap_or(DEFAULT_ADMIN_URL);
        let (name, data) = (db.name().unwrap(), db.data_folder().unwrap());
        let (old_key, new_key) = ("ab".repeat(32), "cd".repeat(32));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("old"), "").unwrap();
        db.key_source().import(&old_key, "0").unwrap();

        for steps in 0..=5 {
            let staging = data.with_file_name(format!("{name}.restoring-{steps}"));
            let p = Places {
                stamp: steps.to_string(),
                had_database: true,
                had_data: true,
                name: name.clone(),
                new_name: format!("{name}_new_{steps}"),
                old_name: format!("{name}_old_{steps}"),
                data: data.clone(),
                new_data: staging.join("data"),
                old_data: data.with_file_name(format!("{name}.old-{steps}")),
            };
            bootstrap::copy_database(admin, "template1", &p.new_name)
                .await
                .unwrap();
            std::fs::create_dir_all(&p.new_data).unwrap();
            std::fs::write(journal(&db).unwrap(), serde_json::to_vec(&p).unwrap()).unwrap();
            for step in 0..steps {
                match step {
                    0 => bootstrap::rename_database(admin, &p.name, &p.old_name)
                        .await
                        .unwrap(),
                    1 => bootstrap::rename_database(admin, &p.new_name, &p.name)
                        .await
                        .unwrap(),
                    2 => std::fs::rename(&p.data, &p.old_data).unwrap(),
                    3 => std::fs::rename(&p.new_data, &p.data).unwrap(),
                    _ => assert!(
                        db.key_source()
                            .import(&new_key, &p.stamp)
                            .unwrap()
                            .is_some()
                    ),
                }
            }
            assert!(half_restored(&db).unwrap());
            clean_up(&db, admin).await.unwrap();
            assert!(!half_restored(&db).unwrap());
            assert!(data.join("old").exists(), "after {steps} steps");
            assert_eq!(*db.key_source().export().unwrap().unwrap(), old_key);
            assert!(!staging.exists() && !p.old_data.exists());
            let names = bootstrap::names(admin, &name).await.unwrap();
            assert_eq!(names, std::slice::from_ref(&name), "after {steps} steps");
            // The old one: the new one has no tables.
            let pool = secret_db::connect_with(&test.app_url, 1).await.unwrap();
            assert_eq!(secret_db::pending_migrations(&pool).await.unwrap(), 0);
            pool.close().await;
        }
    }
}
