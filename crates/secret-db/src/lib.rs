//! All of Secret's SQL. Other crates call functions here and never write queries.

pub mod artifacts;
pub mod audit;
pub mod auth;
pub mod bootstrap;
pub mod chats;
pub mod dictionary;
pub mod emails;
pub mod execution;
pub mod mcp;
pub mod memories;
pub mod models;
pub mod notifications;
pub mod profiles;
pub mod questions;
pub mod runs;
pub mod schedules;
pub mod secrets;
pub mod services;
pub mod settings;
pub mod shares;
pub mod skills;
#[cfg(feature = "test-support")]
pub mod testing;
pub mod users;
pub mod webhooks;

use std::time::Duration;

use secret_types::{Actor, Permission};
use sqlx::migrate::Migrator;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
pub use sqlx::{PgConnection, PgPool, Postgres, Transaction};

pub const DEFAULT_APP_URL: &str = "postgres://secret_app@localhost/secret";
pub const DEFAULT_OWNER_URL: &str = "postgres://secret_owner@localhost/secret";

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("{0}")]
    Refused(String),
}

impl DbError {
    /// The insert or update clashed with an existing row.
    pub fn is_unique_violation(&self) -> bool {
        matches!(self, DbError::Sqlx(sqlx::Error::Database(e)) if e.is_unique_violation())
    }

    /// The change would leave something pointing at a missing row.
    pub fn is_foreign_key_violation(&self) -> bool {
        matches!(self, DbError::Sqlx(sqlx::Error::Database(e)) if e.is_foreign_key_violation())
    }

    /// Postgres refused the role or its password.
    pub fn is_login_failure(&self) -> bool {
        matches!(self, DbError::Sqlx(sqlx::Error::Database(e))
            if e.code().is_some_and(|c| c.starts_with("28")))
    }
}

pub type Result<T> = std::result::Result<T, DbError>;

pub async fn connect(url: &str) -> Result<PgPool> {
    connect_with(url, 16).await
}

/// With at most this many connections.
pub async fn connect_with(url: &str, most: u32) -> Result<PgPool> {
    let options: PgConnectOptions = url.parse()?;
    Ok(PgPoolOptions::new()
        .max_connections(most)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await?)
}

/// Starts a transaction whose row-level security is bound to `actor`.
pub async fn begin(pool: &PgPool, actor: &Actor) -> Result<Transaction<'static, Postgres>> {
    begin_as(pool, actor, Reach::Own).await
}

/// Like [`begin`], but may also read and write any user's sign-in records.
/// Only for code that is establishing who someone is, or ending their access.
pub async fn begin_auth(pool: &PgPool, actor: &Actor) -> Result<Transaction<'static, Postgres>> {
    begin_as(pool, actor, Reach::SignIn).await
}

/// May read and write every user's chats and runs. Only for the queue,
/// restart recovery, and housekeeping.
pub async fn begin_system(pool: &PgPool) -> Result<Transaction<'static, Postgres>> {
    begin_as(pool, &Actor::SERVER, Reach::System).await
}

#[derive(PartialEq)]
enum Reach {
    Own,
    SignIn,
    System,
}

async fn begin_as(
    pool: &PgPool,
    actor: &Actor,
    reach: Reach,
) -> Result<Transaction<'static, Postgres>> {
    let flag = |on: bool| if on { "on" } else { "off" };
    let mut tx = pool.begin().await?;
    sqlx::query(
        "SELECT set_config('app.user_id', $1, true), set_config('app.is_admin', $2, true),
                set_config('app.authenticating', $3, true), set_config('app.system', $4, true)",
    )
    .bind(actor.user_id.map(|id| id.to_string()).unwrap_or_default())
    .bind(flag(actor.can(Permission::SystemConfigure)))
    .bind(flag(reach == Reach::SignIn))
    .bind(flag(reach == Reach::System))
    .execute(&mut *tx)
    .await?;
    Ok(tx)
}

/// Serialises transactions that use the same `name` until each one ends.
pub async fn lock(conn: &mut PgConnection, name: &str) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(name)
        .execute(conn)
        .await?;
    Ok(())
}

/// Lets this transaction commit without waiting for the disk. A power failure
/// could lose its last moments, but not damage anything.
pub async fn commit_lazily(conn: &mut PgConnection) -> Result<()> {
    sqlx::query("SET LOCAL synchronous_commit = off")
        .execute(conn)
        .await?;
    Ok(())
}

/// Claims this database for one server, until the returned connection closes.
/// `None` if another server has it: two would each think the other's running
/// chats had been interrupted.
pub async fn claim_server(url: &str) -> Result<Option<PgConnection>> {
    use sqlx::Connection;
    let mut conn = PgConnection::connect(url).await?;
    let claimed: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended('server', 0))")
            .fetch_one(&mut conn)
            .await?;
    Ok(claimed.then_some(conn))
}

/// Whether the connection still works.
pub async fn is_alive(conn: &mut PgConnection) -> bool {
    use sqlx::Connection;
    let ping = tokio::time::timeout(Duration::from_secs(5), conn.ping());
    ping.await.is_ok_and(|p| p.is_ok())
}

/// Applies pending migrations. `owner_url` must connect as `secret_owner`.
pub async fn migrate(owner_url: &str) -> Result<()> {
    let pool = connect(owner_url).await?;
    let result = MIGRATOR.run(&pool).await;
    pool.close().await;
    Ok(result?)
}

/// Number of migrations this binary has that the database does not.
pub async fn pending_migrations(pool: &PgPool) -> Result<usize> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(pool)
        .await?;
    if !exists {
        return Ok(MIGRATOR.iter().count());
    }
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
            .fetch_all(pool)
            .await?;
    Ok(MIGRATOR
        .iter()
        .filter(|m| !applied.contains(&m.version))
        .count())
}

/// Number of migrations the database has that this binary does not know, as
/// it is older.
pub async fn unknown_migrations(pool: &PgPool) -> Result<usize> {
    let applied: Vec<i64> = sqlx::query_scalar("SELECT version FROM _sqlx_migrations")
        .fetch_all(pool)
        .await?;
    let known = |v: &i64| MIGRATOR.iter().any(|m| m.version == *v);
    Ok(applied.iter().filter(|v| !known(v)).count())
}

pub struct ServerInfo {
    pub version: String,
    pub role: String,
    /// True if the role ignores row-level security, which Secret must refuse.
    pub bypasses_rls: bool,
    pub pgvector_available: bool,
}

pub async fn server_info(pool: &PgPool) -> Result<ServerInfo> {
    let (version, role, bypasses_rls, pgvector_available) = sqlx::query_as(
        "SELECT current_setting('server_version'), current_user::text,
                (SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user),
                EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'vector')",
    )
    .fetch_one(pool)
    .await?;
    Ok(ServerInfo {
        version,
        role,
        bypasses_rls,
        pgvector_available,
    })
}

pub async fn ping(pool: &PgPool) -> Result<()> {
    sqlx::query("SELECT 1").execute(pool).await?;
    Ok(())
}
