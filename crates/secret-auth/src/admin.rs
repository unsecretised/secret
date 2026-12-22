//! Managing other people's accounts.

use secret_db::users::{self, User};
use secret_db::{PgConnection, Postgres, Transaction, audit, auth, begin_auth, lock};
use secret_types::{Actor, Permission, Role, UserStatus};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::codes;
use crate::service::{AuthError, AuthService, Result, commit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusChange {
    Approve,
    Reject,
    Suspend,
    Reactivate,
}

impl StatusChange {
    fn describe(
        self,
    ) -> (
        &'static [UserStatus],
        UserStatus,
        &'static str,
        &'static str,
    ) {
        use UserStatus::*;
        match self {
            StatusChange::Approve => (&[Pending, Rejected], Active, "approved", "user.approve"),
            StatusChange::Reject => (&[Pending], Rejected, "rejected", "user.reject"),
            StatusChange::Suspend => (&[Active], Suspended, "suspended", "user.suspend"),
            StatusChange::Reactivate => (&[Suspended], Active, "reactivated", "user.reactivate"),
        }
    }
}

fn require(actor: &Actor, permission: Permission) -> Result<()> {
    if actor.can(permission) {
        Ok(())
    } else {
        Err(AuthError::NotPermitted(permission))
    }
}

async fn ensure_another_admin(tx: &mut PgConnection, target: &User) -> Result<()> {
    let is_active_admin = target.role == Role::Admin && target.status == UserStatus::Active;
    if is_active_admin && users::count_other_admins(tx, target.id).await? == 0 {
        return Err(AuthError::LastAdmin);
    }
    Ok(())
}

impl AuthService {
    pub async fn users(
        &self,
        actor: &Actor,
        status: Option<UserStatus>,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<User>> {
        require(actor, Permission::UsersManage)?;
        let mut tx = secret_db::begin(&self.pool, actor).await?;
        Ok(users::list(&mut tx, status, after, limit).await?)
    }

    pub async fn user(&self, actor: &Actor, id: Uuid) -> Result<User> {
        require(actor, Permission::UsersManage)?;
        let mut tx = secret_db::begin(&self.pool, actor).await?;
        users::get(&mut tx, id)
            .await?
            .ok_or(AuthError::NotFound("user"))
    }

    pub async fn user_by_handle(&self, actor: &Actor, handle: &str) -> Result<User> {
        require(actor, Permission::UsersManage)?;
        let mut tx = secret_db::begin(&self.pool, actor).await?;
        users::find(&mut tx, handle)
            .await?
            .ok_or(AuthError::NotFound("user"))
    }

    /// Opens a transaction in which `target` cannot change under us, after
    /// checking that `actor` may manage that account.
    async fn manage(
        &self,
        actor: &Actor,
        target: Uuid,
        permission: Permission,
    ) -> Result<(Transaction<'static, Postgres>, User)> {
        require(actor, permission)?;
        if actor.user_id == Some(target) {
            return Err(AuthError::OwnAccount);
        }
        let mut tx = begin_auth(&self.pool, actor).await?;
        // One at a time, or two admins could remove each other at once.
        lock(&mut tx, "manage-users").await?;
        let user = users::get(&mut tx, target)
            .await?
            .ok_or(AuthError::NotFound("user"))?;
        if user.role == Role::Admin {
            require(actor, Permission::PermissionsManage)?;
        }
        Ok((tx, user))
    }

    pub async fn change_status(
        &self,
        actor: &Actor,
        target: Uuid,
        change: StatusChange,
    ) -> Result<User> {
        let (from, to, done, action) = change.describe();
        let (mut tx, user) = self.manage(actor, target, Permission::UsersManage).await?;
        if !from.contains(&user.status) {
            return Err(AuthError::WrongStatus {
                status: user.status,
                action: done,
            });
        }
        if to != UserStatus::Active {
            ensure_another_admin(&mut tx, &user).await?;
            auth::delete_sessions(&mut tx, target).await?;
        }
        users::set_status(&mut tx, target, to).await?;
        finish(
            tx,
            actor,
            action,
            target,
            json!({ "from": user.status, "to": to }),
        )
        .await
    }

    pub async fn delete_user(&self, actor: &Actor, target: Uuid, confirmed: bool) -> Result<()> {
        let (mut tx, user) = self.manage(actor, target, Permission::UsersManage).await?;
        if !confirmed {
            return Err(AuthError::ConfirmationRequired);
        }
        ensure_another_admin(&mut tx, &user).await?;
        users::delete(&mut tx, target).await?;
        let detail = json!({ "handle": user.handle });
        audit::record(&mut tx, actor, "user.delete", &target.to_string(), detail).await?;
        commit(tx).await
    }

    pub async fn set_role(
        &self,
        actor: &Actor,
        target: Uuid,
        role: Role,
        confirmed: bool,
    ) -> Result<User> {
        let (mut tx, user) = self
            .manage(actor, target, Permission::PermissionsManage)
            .await?;
        if !confirmed {
            return Err(AuthError::ConfirmationRequired);
        }
        if role != Role::Admin {
            ensure_another_admin(&mut tx, &user).await?;
        }
        users::set_role(&mut tx, target, role).await?;
        let detail = json!({ "from": user.role, "to": role });
        finish(tx, actor, "user.set_role", target, detail).await
    }

    /// `None` returns the permission to the role's default.
    pub async fn set_permission(
        &self,
        actor: &Actor,
        target: Uuid,
        permission: Permission,
        allowed: Option<bool>,
        confirmed: bool,
    ) -> Result<User> {
        let (mut tx, _) = self
            .manage(actor, target, Permission::PermissionsManage)
            .await?;
        if !permission.grantable() {
            return Err(AuthError::Invalid(format!(
                "{} comes with the admin role and cannot be changed on its own",
                permission.as_str()
            )));
        }
        if !confirmed {
            return Err(AuthError::ConfirmationRequired);
        }
        users::set_permission(&mut tx, target, permission, allowed).await?;
        let detail = json!({ "permission": permission, "allowed": allowed });
        finish(tx, actor, "user.set_permission", target, detail).await
    }

    /// A one-time code that lets someone who lost every passkey back in.
    /// Only for the local command line: it gives access to their account.
    pub async fn issue_recovery_code(&self, handle: &str) -> Result<String> {
        let user = self.user_by_handle(&Actor::CONSOLE, handle).await?;
        let code = codes::new_code();
        let mut tx = begin_auth(&self.pool, &Actor::CONSOLE).await?;
        auth::add_recovery_code(&mut tx, user.id, &codes::hash_code(&code)).await?;
        let target = user.id.to_string();
        audit::record(
            &mut tx,
            &Actor::CONSOLE,
            "recovery_code.issue",
            &target,
            json!({}),
        )
        .await?;
        commit(tx).await?;
        Ok(code)
    }
}

async fn finish(
    mut tx: Transaction<'static, Postgres>,
    actor: &Actor,
    action: &str,
    target: Uuid,
    detail: Value,
) -> Result<User> {
    audit::record(&mut tx, actor, action, &target.to_string(), detail).await?;
    let user = users::get(&mut tx, target)
        .await?
        .ok_or(AuthError::NotFound("user"))?;
    commit(tx).await?;
    Ok(user)
}
