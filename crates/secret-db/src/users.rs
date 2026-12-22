//! Accounts, roles, and permissions. The development user is never returned
//! or counted by these functions, except where they say so.

use secret_types::{Actor, Permission, PermissionSet, Role, UserStatus};
use sqlx::{FromRow, PgConnection, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::Result;

#[derive(Debug, Clone)]
pub struct User {
    pub id: Uuid,
    pub handle: String,
    pub display_name: String,
    pub role: Role,
    pub status: UserStatus,
    /// The role's defaults with this user's overrides applied.
    pub permissions: PermissionSet,
    pub created_at: OffsetDateTime,
}

impl User {
    pub fn actor(&self) -> Actor {
        Actor {
            user_id: Some(self.id),
            permissions: self.permissions,
        }
    }
}

#[derive(FromRow)]
struct Row {
    id: Uuid,
    handle: String,
    display_name: String,
    role: String,
    status: String,
    created_at: OffsetDateTime,
    allowed: Vec<String>,
    denied: Vec<String>,
}

impl TryFrom<Row> for User {
    type Error = sqlx::Error;

    fn try_from(row: Row) -> std::result::Result<User, sqlx::Error> {
        let bad = |what: &str| sqlx::Error::Decode(format!("unknown user {what}").into());
        let role = Role::parse(&row.role).ok_or_else(|| bad("role"))?;
        let mut permissions = role.default_permissions();
        // Unknown names were left by another version of Secret.
        for (names, allowed) in [(&row.allowed, true), (&row.denied, false)] {
            for permission in names.iter().filter_map(|n| Permission::parse(n)) {
                permissions.set(permission, allowed);
            }
        }
        Ok(User {
            id: row.id,
            handle: row.handle,
            display_name: row.display_name,
            role,
            status: UserStatus::parse(&row.status).ok_or_else(|| bad("status"))?,
            permissions,
            created_at: row.created_at,
        })
    }
}

/// `$clause` follows WHERE. A macro, so the query stays a static string.
macro_rules! select_users {
    ($clause:literal) => {
        concat!(
            "SELECT u.id, handle, display_name, role, status, created_at,
                    ARRAY(SELECT permission FROM permission_overrides o
                          WHERE o.user_id = u.id AND allowed) AS allowed,
                    ARRAY(SELECT permission FROM permission_overrides o
                          WHERE o.user_id = u.id AND NOT allowed) AS denied
             FROM users u WHERE ",
            $clause
        )
    };
}

fn convert(row: Option<Row>) -> Result<Option<User>> {
    Ok(row.map(User::try_from).transpose()?)
}

/// Returns the identity used by `secret serve --dev`, creating it if needed.
pub async fn ensure_development_user(pool: &PgPool) -> Result<Uuid> {
    sqlx::query(
        "INSERT INTO users (id, handle, display_name, role, status, is_development)
         VALUES ($1, 'development', 'Development', 'admin', 'active', true)
         ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .execute(pool)
    .await?;
    Ok(
        sqlx::query_scalar("SELECT id FROM users WHERE is_development")
            .fetch_one(pool)
            .await?,
    )
}

/// Includes the development user.
pub async fn get_any(conn: &mut PgConnection, id: Uuid) -> Result<Option<User>> {
    convert(
        sqlx::query_as(select_users!("id = $1"))
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

pub async fn get(conn: &mut PgConnection, id: Uuid) -> Result<Option<User>> {
    convert(
        sqlx::query_as(select_users!("id = $1 AND NOT is_development"))
            .bind(id)
            .fetch_optional(conn)
            .await?,
    )
}

pub async fn find(conn: &mut PgConnection, handle: &str) -> Result<Option<User>> {
    convert(
        sqlx::query_as(select_users!(
            "lower(handle) = lower($1) AND NOT is_development"
        ))
        .bind(handle)
        .fetch_optional(conn)
        .await?,
    )
}

/// Oldest first, starting after `after` if given.
pub async fn list(
    conn: &mut PgConnection,
    status: Option<UserStatus>,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<User>> {
    let rows: Vec<Row> = sqlx::query_as(select_users!(
        "NOT is_development AND ($1::text IS NULL OR status = $1)
         AND ($2::uuid IS NULL OR id > $2) ORDER BY id LIMIT $3"
    ))
    .bind(status.map(UserStatus::as_str))
    .bind(after)
    .bind(limit)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(User::try_from)
        .collect::<std::result::Result<_, _>>()?)
}

pub async fn count(conn: &mut PgConnection, status: Option<UserStatus>) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM users WHERE NOT is_development AND ($1::text IS NULL OR status = $1)",
    )
    .bind(status.map(UserStatus::as_str))
    .fetch_one(conn)
    .await?)
}

/// Active admins other than `except`.
pub async fn count_other_admins(conn: &mut PgConnection, except: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM users
         WHERE NOT is_development AND role = 'admin' AND status = 'active' AND id <> $1",
    )
    .bind(except)
    .fetch_one(conn)
    .await?)
}

/// Fails with a unique violation if the handle is taken.
pub async fn insert(
    conn: &mut PgConnection,
    id: Uuid,
    handle: &str,
    display_name: &str,
    role: Role,
    status: UserStatus,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO users (id, handle, display_name, role, status) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(handle)
    .bind(display_name)
    .bind(role.as_str())
    .bind(status.as_str())
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn set_status(conn: &mut PgConnection, id: Uuid, status: UserStatus) -> Result<()> {
    sqlx::query("UPDATE users SET status = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(status.as_str())
        .execute(conn)
        .await?;
    Ok(())
}

/// Also clears permission overrides, which were relative to the old role.
pub async fn set_role(conn: &mut PgConnection, id: Uuid, role: Role) -> Result<()> {
    sqlx::query("UPDATE users SET role = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(role.as_str())
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM permission_overrides WHERE user_id = $1")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// `None` returns the permission to the role's default.
pub async fn set_permission(
    conn: &mut PgConnection,
    id: Uuid,
    permission: Permission,
    allowed: Option<bool>,
) -> Result<()> {
    match allowed {
        Some(allowed) => sqlx::query(
            "INSERT INTO permission_overrides (user_id, permission, allowed) VALUES ($1, $2, $3)
                 ON CONFLICT (user_id, permission) DO UPDATE SET allowed = excluded.allowed",
        )
        .bind(id)
        .bind(permission.as_str())
        .bind(allowed)
        .execute(conn)
        .await?,
        None => {
            sqlx::query("DELETE FROM permission_overrides WHERE user_id = $1 AND permission = $2")
                .bind(id)
                .bind(permission.as_str())
                .execute(conn)
                .await?
        }
    };
    Ok(())
}

pub async fn delete(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}
