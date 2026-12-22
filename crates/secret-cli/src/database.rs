//! Where the database is, and setting it up.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use clap::Args;
use secret_vault::KeySource;
use serde::{Deserialize, Serialize};
use url::Url;

pub const DEFAULT_ADMIN_URL: &str = "postgres://localhost/postgres";

#[derive(Args)]
pub struct DatabaseArgs {
    /// Postgres URL the server uses. Its role must not bypass row-level security
    #[arg(
        long,
        global = true,
        env = "SECRET_DATABASE_URL",
        hide_env_values = true
    )]
    database_url: Option<String>,
    /// Postgres URL of the role that owns the tables. Only used by migrations
    #[arg(
        long,
        global = true,
        env = "SECRET_OWNER_DATABASE_URL",
        hide_env_values = true
    )]
    owner_database_url: Option<String>,
    /// File that remembers the two URLs
    #[arg(long, global = true, env = "SECRET_CONFIG")]
    config: Option<PathBuf>,
    /// Keep the key that encrypts stored credentials in this file, not the Keychain
    #[arg(long, global = true, env = "SECRET_MASTER_KEY_FILE")]
    master_key_file: Option<PathBuf>,
}

/// The two database URLs and the master key's place, from the command line, the environment, the config
/// file, or the defaults, in that order.
#[derive(Debug, Clone)]
pub struct Database {
    pub app_url: String,
    pub owner_url: String,
    master_key_file: Option<PathBuf>,
    config: PathBuf,
}

#[derive(Default, Serialize, Deserialize)]
struct ConfigFile {
    database_url: Option<String>,
    owner_database_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    master_key_file: Option<PathBuf>,
}

pub fn home() -> anyhow::Result<PathBuf> {
    std::env::home_dir().context("could not find your home folder")
}

impl Database {
    /// Where files that do not belong in the database are kept. Separate for
    /// each database, so that trying out another one touches nothing.
    pub fn data_folder(&self) -> anyhow::Result<PathBuf> {
        let config = std::path::absolute(&self.config)?;
        let folder = config.parent().context("the config file has no folder")?;
        Ok(folder.join("data").join(self.name()?))
    }

    pub fn resolve(args: DatabaseArgs) -> anyhow::Result<Database> {
        let config = match args.config {
            Some(path) => path,
            None => home()?.join("Library/Application Support/Secret/config.json"),
        };
        let saved: ConfigFile = match fs::read(&config) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is not valid", config.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => ConfigFile::default(),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", config.display()));
            }
        };
        let pick = |given: Option<String>, saved: Option<String>, default: &str| {
            given.or(saved).unwrap_or_else(|| default.to_owned())
        };
        Ok(Database {
            app_url: pick(
                args.database_url,
                saved.database_url,
                secret_db::DEFAULT_APP_URL,
            ),
            owner_url: pick(
                args.owner_database_url,
                saved.owner_database_url,
                secret_db::DEFAULT_OWNER_URL,
            ),
            master_key_file: args.master_key_file.or(saved.master_key_file),
            config,
        })
    }

    #[cfg(test)]
    pub fn for_test(app_url: &str, owner_url: &str, config: PathBuf) -> Database {
        Database {
            app_url: app_url.into(),
            owner_url: owner_url.into(),
            master_key_file: Some(config.with_file_name("master.key")),
            config,
        }
    }

    /// Where the key that encrypts stored credentials is kept.
    pub fn key_source(&self) -> KeySource {
        match &self.master_key_file {
            Some(path) => KeySource::File(path.clone()),
            None => KeySource::Keychain {
                service: "secret-harness".into(),
            },
        }
    }

    /// The same for another program of ours.
    pub fn environment(&self) -> Vec<(&'static str, std::ffi::OsString)> {
        let mut all = vec![
            ("SECRET_DATABASE_URL", self.app_url.clone().into()),
            ("SECRET_OWNER_DATABASE_URL", self.owner_url.clone().into()),
            ("SECRET_CONFIG", self.config.clone().into()),
        ];
        let key = self.master_key_file.clone();
        all.extend(key.map(|path| ("SECRET_MASTER_KEY_FILE", path.into())));
        all
    }

    pub fn config_path(&self) -> &Path {
        &self.config
    }

    /// Remembers the URLs, which may contain passwords, readable only by you.
    pub fn save(&self) -> anyhow::Result<()> {
        let folder = self
            .config
            .parent()
            .context("the config path has no folder")?;
        fs::create_dir_all(folder)?;
        let file = ConfigFile {
            database_url: Some(self.app_url.clone()),
            owner_database_url: Some(self.owner_url.clone()),
            master_key_file: self.master_key_file.clone(),
        };
        // Written aside and renamed, so a crash cannot leave half a file.
        let temporary = self.config.with_extension("json.new");
        let _ = fs::remove_file(&temporary);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?
            .write_all(&serde_json::to_vec_pretty(&file)?)?;
        fs::rename(&temporary, &self.config)
            .with_context(|| format!("could not write {}", self.config.display()))
    }

    /// Creates the roles and database if needed and applies migrations.
    /// If the server asks for passwords, sets new ones and saves them.
    pub async fn prepare(&mut self, admin_url: &str) -> anyhow::Result<()> {
        if self.create(admin_url).await? {
            self.save()?;
        }
        self.migrate().await
    }

    /// The same, but for another database on the same server.
    pub fn with_name(&self, name: &str) -> anyhow::Result<Database> {
        let named = |url: &str| -> anyhow::Result<String> {
            let mut url = Url::parse(url).context("the database URL is not valid")?;
            url.set_path(name);
            Ok(url.into())
        };
        Ok(Database {
            app_url: named(&self.app_url)?,
            owner_url: named(&self.owner_url)?,
            ..self.clone()
        })
    }

    /// Like [`prepare`](Self::prepare), but leaves the database empty and saves
    /// nothing. Returns whether there are new passwords.
    pub async fn create(&mut self, admin_url: &str) -> anyhow::Result<bool> {
        let name = database_name(&self.owner_url)?;
        if name != database_name(&self.app_url)? {
            bail!("the two database URLs name different databases");
        }
        secret_db::bootstrap::init(admin_url, &name)
            .await
            .context("could not create the roles and database")?;
        let refused = |result: secret_db::Result<secret_db::PgPool>| match result {
            Ok(_) => false,
            Err(error) => error.is_login_failure() || error.to_string().contains("password"),
        };
        if refused(secret_db::connect(&self.app_url).await)
            || refused(secret_db::connect(&self.owner_url).await)
        {
            let (owner, app) = secret_db::bootstrap::set_passwords(admin_url)
                .await
                .context("could not set the roles' passwords")?;
            self.owner_url = with_password(&self.owner_url, &owner)?;
            self.app_url = with_password(&self.app_url, &app)?;
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn migrate(&self) -> anyhow::Result<()> {
        secret_db::migrate(&self.owner_url)
            .await
            .context("could not apply migrations")
    }

    pub fn name(&self) -> anyhow::Result<String> {
        database_name(&self.app_url)
    }
}

fn database_name(url: &str) -> anyhow::Result<String> {
    let url = Url::parse(url).context("the database URL is not valid")?;
    let name = url.path().trim_start_matches('/');
    if name.is_empty() {
        bail!("the database URL does not name a database");
    }
    Ok(name.to_owned())
}

fn with_password(url: &str, password: &str) -> anyhow::Result<String> {
    let mut url = Url::parse(url)?;
    if url.set_password(Some(password)).is_err() {
        bail!("the database URL has no host");
    }
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn saved_urls_are_private_and_used_unless_overridden() {
        let folder = std::env::temp_dir().join(format!("secret-test-{}", uuid::Uuid::new_v4()));
        let config = folder.join("nested/config.json");
        let args = |url: Option<&str>| DatabaseArgs {
            master_key_file: None,
            database_url: url.map(Into::into),
            owner_database_url: None,
            config: Some(config.clone()),
        };
        let mut db = Database::resolve(args(None)).unwrap();
        assert_eq!(db.app_url, secret_db::DEFAULT_APP_URL);
        db.app_url = with_password(&db.app_url, "pw").unwrap();
        assert_eq!(db.app_url, "postgres://secret_app:pw@localhost/secret");
        db.save().unwrap();
        db.save().unwrap();
        let mode = fs::metadata(&config).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(Database::resolve(args(None)).unwrap().app_url, db.app_url);
        let given = Database::resolve(args(Some("postgres://x/y"))).unwrap();
        assert_eq!(given.app_url, "postgres://x/y");
        fs::write(&config, "{").unwrap();
        assert!(Database::resolve(args(None)).is_err());
        fs::remove_dir_all(folder).unwrap();
    }
}
