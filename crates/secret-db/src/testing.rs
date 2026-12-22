//! Temporary databases for integration tests, on a real Postgres server.
//! Set `SECRET_TEST_ADMIN_URL` to use one other than localhost.

use std::fs::File;

use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use uuid::Uuid;

/// A freshly migrated database, dropped when this value is.
pub struct TestDb {
    /// Connected as `secret_app`, like the server.
    pub app: PgPool,
    pub app_url: String,
    pub owner_url: String,
    name: String,
    /// Given back last, once the database is gone.
    _slot: File,
}

/// Postgres allows about a hundred connections by default, and other programs
/// need some too. So only this many test databases exist at once, over all
/// test programs, with this many connections each.
const DATABASES: usize = 8;
const CONNECTIONS: u32 = 8;

/// Waits for a place. The system frees it even if the test is killed.
async fn slot() -> File {
    let folder = std::env::temp_dir().join("secret-test-slots");
    std::fs::create_dir_all(&folder).expect("make a folder for slots");
    loop {
        for number in 0..DATABASES {
            let file = File::create(folder.join(number.to_string())).expect("open a slot");
            if file.try_lock().is_ok() {
                return file;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

fn admin_url() -> String {
    std::env::var("SECRET_TEST_ADMIN_URL")
        .unwrap_or_else(|_| "postgres://localhost/postgres".into())
}

/// `admin_url` with a different role and database.
fn url_for(role: &str, database: &str) -> String {
    let admin = admin_url();
    let rest = admin.split_once("://").expect("a postgres:// URL").1;
    let authority = rest.split('/').next().unwrap();
    let host = authority.rsplit('@').next().unwrap();
    format!("postgres://{role}@{host}/{database}")
}

impl TestDb {
    pub async fn new() -> TestDb {
        let db = TestDb::unmigrated().await;
        crate::migrate(&db.owner_url).await.expect("migrate");
        db
    }

    pub async fn unmigrated() -> TestDb {
        let slot = slot().await;
        let name = format!("secret_test_{}", Uuid::now_v7().simple());
        crate::bootstrap::init(&admin_url(), &name)
            .await
            .expect("create test database; is Postgres running?");
        let app_url = url_for("secret_app", &name);
        TestDb {
            app: crate::connect_with(&app_url, CONNECTIONS)
                .await
                .expect("connect as app"),
            owner_url: url_for("secret_owner", &name),
            app_url,
            name,
            _slot: slot,
        }
    }

    pub async fn add_user(&self, handle: &str) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO users (id, handle, display_name, role, status)
             VALUES ($1, $2, $2, 'user', 'active')",
        )
        .bind(id)
        .bind(handle)
        .execute(&self.app)
        .await
        .expect("insert user");
        id
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let name = self.name.clone();
        // Drop cannot await, and the test's runtime may be shutting down.
        let cleanup = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    // Many tests at once can use up Postgres's connections.
                    let mut conn = PgConnection::connect(&admin_url()).await;
                    for _ in 0..50 {
                        if conn.is_ok() {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        conn = PgConnection::connect(&admin_url()).await;
                    }
                    let mut conn = conn?;
                    sqlx::query(AssertSqlSafe(format!(
                        "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
                    )))
                    .execute(&mut conn)
                    .await
                })
        });
        if let Ok(Err(error)) = cleanup.join() {
            eprintln!("could not drop test database {}: {error}", self.name);
        }
    }
}

/// Makes every session look `days` older.
pub async fn age_sessions(conn: &mut PgConnection, days: i32) {
    sqlx::query("UPDATE sessions SET last_used_at = last_used_at - make_interval(days => $1)")
        .bind(days)
        .execute(conn)
        .await
        .expect("age sessions");
}

/// Makes a queued run look as if a schedule had started it `minutes` ago.
pub async fn make_automatic(conn: &mut PgConnection, run_id: Uuid, minutes: i32) {
    sqlx::query("UPDATE runs SET trigger = 'cron', queued_at = queued_at - make_interval(mins => $2) WHERE id = $1")
        .bind(run_id)
        .bind(minutes)
        .execute(conn)
        .await
        .expect("change the run");
}

/// Leaves an ended run as a crash would have: running, with its answer only
/// in its events.
pub async fn undo_finish(conn: &mut PgConnection, run_id: Uuid) {
    for sql in [
        "UPDATE runs SET state = 'running', finished_at = NULL WHERE id = $1",
        "DELETE FROM run_events WHERE run_id = $1 AND kind = 'done'",
        "UPDATE messages SET status = 'running', parts = '[]', body = '', model = NULL
         WHERE id = (SELECT message_id FROM runs WHERE id = $1)",
    ] {
        sqlx::query(sql)
            .bind(run_id)
            .execute(&mut *conn)
            .await
            .expect("change the run");
    }
}
