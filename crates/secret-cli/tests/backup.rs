//! Backups are made, and brought back, by the real program.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use secret_db::testing::TestDb;
use secret_db::{PgPool, bootstrap};
use sqlx::AssertSqlSafe;
use tempfile::TempDir;
use tokio::process::Command;

const ADMIN: &str = "postgres://localhost/postgres";

fn admin() -> String {
    std::env::var("SECRET_TEST_ADMIN_URL").unwrap_or_else(|_| ADMIN.into())
}

/// A Secret of its own, with its files in `folder`.
struct Setup {
    db: TestDb,
    folder: TempDir,
    name: String,
}

impl Drop for Setup {
    /// Restoring sets databases aside.
    fn drop(&mut self) {
        let name = &self.name;
        let sql = format!(
            "SELECT 'DROP DATABASE ' || datname FROM pg_database WHERE datname LIKE '{name}\\_%' \\gexec\n"
        );
        use std::io::Write as _;
        let psql = std::process::Command::new("psql")
            .args(["-q", "-d", &admin()])
            .stdin(Stdio::piped())
            .spawn();
        let mut psql = psql.unwrap();
        psql.stdin
            .take()
            .unwrap()
            .write_all(sql.as_bytes())
            .unwrap();
        psql.wait().unwrap();
    }
}

impl Setup {
    fn new(db: TestDb) -> Setup {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("passphrase"), "correct horse battery\n").unwrap();
        let name = db.app_url.rsplit('/').next().unwrap().to_owned();
        Setup { db, folder, name }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn data(&self) -> PathBuf {
        self.path("data").join(&self.name)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_secret"));
        command
            .args(args)
            .env("SECRET_DATABASE_URL", &self.db.app_url)
            .env("SECRET_OWNER_DATABASE_URL", &self.db.owner_url)
            .env("SECRET_CONFIG", self.path("config.json"))
            .env("SECRET_MASTER_KEY_FILE", self.path("master.key"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    async fn run(&self, args: &[&str]) -> Output {
        let run = self.command(args).output();
        tokio::time::timeout(Duration::from_secs(60), run)
            .await
            .expect("command hung")
            .unwrap()
    }

    #[track_caller]
    fn good(output: Output) -> String {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        assert!(
            output.status.success(),
            "{}{}",
            text(&output.stdout),
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    async fn restore(&self, backup: &Path, more: &[&str]) -> Output {
        let (admin, passphrase) = (admin(), self.path("passphrase"));
        let mut args = vec!["restore", backup.to_str().unwrap(), "--admin-url", &admin];
        args.extend(["--passphrase-file", passphrase.to_str().unwrap()]);
        args.extend(more);
        self.run(&args).await
    }

    /// With some of everything in it.
    async fn filled() -> Setup {
        let setup = Setup::new(TestDb::new().await);
        let ann = setup.db.add_user("ann").await;
        let sql = format!(
            "INSERT INTO chats (id, user_id, title, title_is_custom, memory, pinned, archived)
             SELECT gen_random_uuid(), '{ann}', 'Chat ' || n || ' é 你好', true, true, false, false FROM generate_series(1, 500) n"
        );
        let mut tx = secret_db::begin_system(&setup.db.app).await.unwrap();
        sqlx::query(AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let data = setup.data();
        let write = |path: &str, text: &[u8]| {
            let path = data.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(
            "artifacts/u/a/1",
            &(0..3_000_000_u32)
                .flat_map(|n| (n.wrapping_mul(2_654_435_761) >> 13).to_le_bytes())
                .collect::<Vec<u8>>(),
        );
        write(
            &format!("users/u/files/{}/deep é.txt", "long-name/".repeat(20)),
            b"deep",
        );
        write("users/u/files/run.sh", b"#!/bin/sh\n");
        write("users/u/python/lib/big", b"can be made again");
        write("artifacts/u/new-1", b"half an upload");
        fs::set_permissions(
            data.join("users/u/files/run.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::create_dir(data.join("users/u/files/empty")).unwrap();
        symlink("/etc/hosts", data.join("users/u/files/link")).unwrap();
        symlink("nowhere", data.join("users/u/files/broken")).unwrap();

        let passphrase = setup.path("passphrase");
        let args = [
            "backup",
            "setup",
            "--passphrase-file",
            passphrase.to_str().unwrap(),
        ];
        Setup::good(setup.run(&args).await);
        setup
    }

    async fn backup(&self) -> PathBuf {
        let to = self.path("backups");
        let said = Setup::good(self.run(&["backup", "--to", to.to_str().unwrap()]).await);
        assert!(!said.contains("Could not be read"), "{said}");
        secret_backup::list(&to).unwrap().remove(0)
    }
}

/// Each file with its kind, mode, and contents.
fn files(root: &Path) -> BTreeMap<PathBuf, String> {
    let mut all = BTreeMap::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let what = if meta.is_dir() {
                folders.push(path.clone());
                "folder".into()
            } else if meta.is_symlink() {
                format!("link to {}", fs::read_link(&path).unwrap().display())
            } else {
                use sha2::Digest as _;
                let hash = sha2::Sha256::digest(fs::read(&path).unwrap());
                format!("{:o} {hash:?}", meta.permissions().mode())
            };
            all.insert(path.strip_prefix(root).unwrap().to_owned(), what);
        }
    }
    all
}

/// How many rows each table has, and what is in them.
async fn rows(url: &str) -> BTreeMap<String, (i64, Option<String>)> {
    let pool: PgPool = secret_db::connect_with(url, 1).await.unwrap();
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT tablename::text FROM pg_tables WHERE schemaname = 'public'")
            .fetch_all(&pool)
            .await
            .unwrap();
    let mut all = BTreeMap::new();
    for table in tables {
        let sql = format!(
            "SELECT count(*), md5(string_agg(t::text, '|' ORDER BY t::text)) FROM {table} t"
        );
        let row = sqlx::query_as(AssertSqlSafe(sql))
            .fetch_one(&pool)
            .await
            .unwrap();
        all.insert(table, row);
    }
    pool.close().await;
    all
}

#[tokio::test]
async fn a_backup_brings_everything_back() {
    let from = Setup::filled().await;
    let backup = from.backup().await;
    assert_eq!(
        fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read_dir(from.path("backups")).unwrap().count(), 1);

    let to = Setup::new(TestDb::unmigrated().await);
    to.db.app.close().await;
    // Another passphrase, or a check, changes nothing.
    fs::write(to.path("passphrase"), "wrong horse battery").unwrap();
    let refused = to.restore(&backup, &[]).await;
    assert!(String::from_utf8_lossy(&refused.stderr).contains("passphrase is not right"));
    fs::write(to.path("passphrase"), "correct horse battery").unwrap();
    assert!(Setup::good(to.restore(&backup, &["--check"]).await).contains("is complete"));
    assert!(!to.data().exists() && !to.path("master.key").exists());

    Setup::good(to.restore(&backup, &[]).await);
    let (old, new) = (rows(&from.db.owner_url).await, rows(&to.db.owner_url).await);
    assert!(old["chats"].0 == 500 && old["server_secrets"].0 == 1);
    assert_eq!(old, new);
    let mut old = files(&from.data());
    old.retain(|path, _| !path.starts_with("users/u/python") && !path.ends_with("new-1"));
    assert_eq!(old, files(&to.data()));
    let key = |s: &Setup| fs::read(s.path("master.key")).unwrap();
    assert_eq!(key(&from), key(&to));
    // The app role still sees nothing without saying who asks.
    let app = secret_db::connect_with(&to.db.app_url, 1).await.unwrap();
    let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM chats")
        .fetch_one(&app)
        .await
        .unwrap();
    app.close().await;
    assert_eq!(seen, 0);
    // It works, and can make backups with the same passphrase.
    assert!(Setup::good(to.run(&["backup", "status"]).await).contains("Every 24 hours"));

    // Not over something else, unless told to. That is then kept.
    let refused = to.restore(&backup, &[]).await;
    assert!(String::from_utf8_lossy(&refused.stderr).contains("already a Secret here"));
    fs::write(to.data().join("mine"), "x").unwrap();
    fs::write(to.path("master.key"), "ab".repeat(32)).unwrap();
    let said = Setup::good(to.restore(&backup, &["--replace"]).await);
    let old = said
        .split("now the database ")
        .nth(1)
        .unwrap()
        .split('.')
        .next()
        .unwrap();
    assert!(
        old.starts_with(&to.name) && bootstrap::exists(&admin(), old).await.unwrap(),
        "{said}"
    );
    assert!(!to.data().join("mine").exists());
    let aside = fs::read_dir(to.path("data"))
        .unwrap()
        .map(|e| e.unwrap().path());
    assert_eq!(aside.filter(|p| p.join("mine").exists()).count(), 1);
    assert_eq!(key(&from), key(&to));
    let keys = fs::read_dir(to.folder.path()).unwrap();
    let keys = keys.filter(|e| {
        e.as_ref()
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("master.old-")
    });
    assert_eq!(keys.count(), 1);
}

#[tokio::test]
async fn damaged_backups_and_running_servers_change_nothing() {
    let from = Setup::filled().await;
    let backup = from.backup().await;
    let good = fs::read(&backup).unwrap();
    let to = Setup::new(TestDb::unmigrated().await);
    let bad = to.path("bad.secret-backup");
    let mut flipped = good.clone();
    let middle = good.len() / 2;
    flipped[middle] ^= 1;
    for (what, bytes) in [
        ("flipped", flipped),
        ("cut", good[..good.len() - 40_000].to_vec()),
        ("start", good[..700].to_vec()),
        ("empty", Vec::new()),
        ("other", b"hello".repeat(500)),
    ] {
        fs::write(&bad, bytes).unwrap();
        let refused = to.restore(&bad, &[]).await;
        let error = String::from_utf8_lossy(&refused.stderr).into_owned();
        assert!(
            !refused.status.success() && error.contains("damaged"),
            "{what}: {error}"
        );
    }
    let left = fs::read_dir(to.path("data")).unwrap();
    let left: Vec<_> = left.map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left, [format!("{}.restore.lock", to.name).as_str()]);

    // Its own server is running.
    let before = rows(&from.db.owner_url).await;
    let _server = secret_db::claim_server(&from.db.app_url)
        .await
        .unwrap()
        .unwrap();
    let refused = from.restore(&backup, &["--replace"]).await;
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Secret is running"));
    drop(_server);
    // Something else uses the database, so that it cannot be set aside.
    let refused = from.restore(&backup, &["--replace"]).await;
    let error = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(error.contains("nothing was changed"), "{error}");
    assert_eq!(rows(&from.db.owner_url).await, before);
    assert!(from.data().join("users/u/python").exists());
    let pool = &from.db.app;
    let like = format!("{}_%", from.name);
    let count = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname LIKE $1");
    let left: i64 = count.bind(like).fetch_one(pool).await.unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn the_server_makes_backups_and_says_if_it_cannot() {
    let setup = Setup::filled().await;
    let admin = "UPDATE users SET role = 'admin'";
    sqlx::query(admin).execute(&setup.db.app).await.unwrap();
    let to = setup.path("backups");
    fs::create_dir(&to).unwrap();
    for day in 1..=5 {
        fs::write(
            to.join(format!("secret-2026010{day}-000000.secret-backup")),
            "",
        )
        .unwrap();
    }
    let set = async |key: &str, value: &str| {
        Setup::good(setup.run(&["settings", "set", key, value, "--yes"]).await);
    };
    set("backup.folder", to.to_str().unwrap()).await;
    set("backup.keep", "3").await;
    let newest = || secret_backup::list(&to).unwrap().remove(0);
    let old = newest();
    let mut server = setup.command(&["serve", "--port", "0"]).spawn().unwrap();
    for _ in 0..300 {
        if newest() != old && secret_backup::list(&to).unwrap().len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_ne!(newest(), old);
    assert_eq!(secret_backup::list(&to).unwrap().len(), 3);
    server.kill().await.unwrap();

    set("backup.folder", setup.path("no/drive").to_str().unwrap()).await;
    let _server = setup.command(&["serve", "--port", "0"]).spawn().unwrap();
    let mut told = 0;
    for _ in 0..300 {
        let mut tx = secret_db::begin_system(&setup.db.app).await.unwrap();
        let count =
            sqlx::query_scalar("SELECT count(*) FROM notifications WHERE event = 'backup_failed'");
        told = count.fetch_one(&mut *tx).await.unwrap();
        if told == 1_i64 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(told, 1);
}
