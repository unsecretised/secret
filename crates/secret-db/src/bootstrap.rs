//! One-time creation of Secret's roles and database.

use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use uuid::Uuid;

use crate::{DbError, Result};

/// Names go into DDL, which cannot take bind parameters.
fn check_name(database: &str) -> Result<()> {
    let valid = !database.is_empty()
        && database.len() <= 63
        && database
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !valid {
        return Err(DbError::Refused(format!(
            "invalid database name {database:?}: use a-z, 0-9 and _"
        )));
    }
    Ok(())
}

async fn admin(admin_url: &str, sql: String) -> Result<()> {
    let mut conn = PgConnection::connect(admin_url).await?;
    // Safe: only made here, with names that were checked.
    sqlx::query(AssertSqlSafe(sql)).execute(&mut conn).await?;
    Ok(conn.close().await?)
}

pub async fn exists(admin_url: &str, database: &str) -> Result<bool> {
    let mut conn = PgConnection::connect(admin_url).await?;
    let query = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)");
    let exists = query.bind(database).fetch_one(&mut conn).await?;
    conn.close().await?;
    Ok(exists)
}

/// Names of databases that start like this.
pub async fn names(admin_url: &str, start: &str) -> Result<Vec<String>> {
    let mut conn = PgConnection::connect(admin_url).await?;
    let query =
        sqlx::query_scalar("SELECT datname::text FROM pg_database WHERE starts_with(datname, $1)");
    let names = query.bind(start).fetch_all(&mut conn).await?;
    conn.close().await?;
    Ok(names)
}

/// Whether anyone has signed up there.
pub async fn has_users(admin_url: &str, database: &str) -> Result<bool> {
    let options: PgConnectOptions = admin_url.parse()?;
    let mut conn = PgConnection::connect_with(&options.database(database)).await?;
    let table: bool = sqlx::query_scalar("SELECT to_regclass('users') IS NOT NULL")
        .fetch_one(&mut conn)
        .await?;
    let found = table
        && sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users)")
            .fetch_one(&mut conn)
            .await?;
    conn.close().await?;
    Ok(found)
}

/// Fails if anyone is connected to it. Postgres waits five seconds for them
/// to go.
pub async fn rename_database(admin_url: &str, from: &str, to: &str) -> Result<()> {
    check_name(from)?;
    check_name(to)?;
    admin(admin_url, format!("ALTER DATABASE {from} RENAME TO {to}")).await
}

/// Fails if anyone is connected to it.
pub async fn copy_database(admin_url: &str, from: &str, to: &str) -> Result<()> {
    check_name(from)?;
    check_name(to)?;
    let sql = format!("CREATE DATABASE {to} TEMPLATE {from} OWNER secret_owner");
    admin(admin_url, sql).await
}

/// Also if someone is connected to it.
pub async fn remove_database(admin_url: &str, database: &str) -> Result<()> {
    check_name(database)?;
    let sql = format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)");
    admin(admin_url, sql).await
}

/// Fails if anyone is connected to it.
pub async fn drop_database(admin_url: &str, database: &str) -> Result<()> {
    check_name(database)?;
    admin(admin_url, format!("DROP DATABASE IF EXISTS {database}")).await
}

/// Creates `secret_owner`, `secret_app`, and `database` if they are missing.
/// Safe to run again. `admin_url` must connect as a role that may create both.
pub async fn init(admin_url: &str, database: &str) -> Result<()> {
    check_name(database)?;
    let mut conn = PgConnection::connect(admin_url).await?;
    // Roles are shared by the whole cluster, so concurrent runs must take turns.
    // An existing role that could bypass row-level security is an error, not
    // something to change silently.
    sqlx::raw_sql(
        "DO $$
        DECLARE r text;
        BEGIN
            PERFORM pg_advisory_xact_lock(7236732);
            FOREACH r IN ARRAY ARRAY['secret_owner', 'secret_app'] LOOP
                IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = r) THEN
                    EXECUTE format('CREATE ROLE %I LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS', r);
                ELSIF (SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = r) THEN
                    RAISE EXCEPTION 'role % exists but bypasses row-level security', r;
                END IF;
            END LOOP;
        END $$",
    )
    .execute(&mut conn)
    .await?;

    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(database)
            .fetch_one(&mut conn)
            .await?;
    if !exists {
        // Safe: validated above.
        sqlx::query(AssertSqlSafe(format!(
            "CREATE DATABASE {database} OWNER secret_owner"
        )))
        .execute(&mut conn)
        .await?;
    }
    conn.close().await?;

    // pgvector may only be added by a superuser, so migrations cannot do it.
    let options: PgConnectOptions = admin_url.parse()?;
    let mut conn = PgConnection::connect_with(&options.database(database)).await?;
    sqlx::query("CREATE EXTENSION IF NOT EXISTS vector")
        .execute(&mut conn)
        .await?;
    conn.close().await?;
    Ok(())
}

/// Gives Secret's roles new random passwords, for servers that ask for them.
/// Returns the passwords for (`secret_owner`, `secret_app`).
pub async fn set_passwords(admin_url: &str) -> Result<(String, String)> {
    // Two version 4 UUIDs hold 244 random bits, and only hex digits, so they
    // are safe inside DDL.
    let password = || format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (owner, app) = (password(), password());
    let mut conn = PgConnection::connect(admin_url).await?;
    for (role, password) in [("secret_owner", &owner), ("secret_app", &app)] {
        sqlx::raw_sql(AssertSqlSafe(format!(
            "ALTER ROLE {role} PASSWORD '{password}'"
        )))
        .execute(&mut conn)
        .await?;
    }
    conn.close().await?;
    Ok((owner, app))
}
