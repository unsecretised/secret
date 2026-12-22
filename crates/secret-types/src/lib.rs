//! Types shared by every Secret crate.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Who is performing an action. Every database transaction and permission
/// check is made on behalf of an actor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Actor {
    /// `None` for the server itself and for the local command line.
    pub user_id: Option<Uuid>,
    pub permissions: PermissionSet,
}

impl Actor {
    /// The server acting for nobody in particular. It can only read shared data.
    pub const SERVER: Actor = Actor {
        user_id: None,
        permissions: PermissionSet::EMPTY,
    };

    /// Someone running `secret` on the host, who already controls the database.
    pub const CONSOLE: Actor = Actor {
        user_id: None,
        permissions: PermissionSet::ALL,
    };

    pub fn user(id: Uuid) -> Self {
        Actor {
            user_id: Some(id),
            permissions: Role::User.default_permissions(),
        }
    }

    pub fn admin(id: Uuid) -> Self {
        Actor {
            user_id: Some(id),
            permissions: Role::Admin.default_permissions(),
        }
    }

    pub fn can(&self, permission: Permission) -> bool {
        self.permissions.contains(permission)
    }
}

/// Where a setting value is stored. Ordered from least to most specific.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    System,
    User,
    Profile,
    Chat,
}

impl Scope {
    pub const ALL: [Scope; 4] = [Scope::System, Scope::User, Scope::Profile, Scope::Chat];

    pub fn as_str(self) -> &'static str {
        match self {
            Scope::System => "system",
            Scope::User => "user",
            Scope::Profile => "profile",
            Scope::Chat => "chat",
        }
    }

    pub fn parse(s: &str) -> Option<Scope> {
        Scope::ALL.into_iter().find(|scope| scope.as_str() == s)
    }
}

macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name { $($(#[$vmeta])* #[serde(rename = $text)] $variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }

            pub fn parse(s: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == s)
            }
        }
    };
}

text_enum!(
    /// Something a user may be allowed to do.
    Permission {
        /// Read your own settings.
        SettingsRead = "settings.read",
        /// Change your own settings.
        SettingsWrite = "settings.write",
        /// Change system settings and see server status.
        SystemConfigure = "system.configure",
        /// Let the assistant run code directly on Secret's own machine, as the
        /// user the server runs as. Without this, it runs in a sandbox.
        HostExecute = "host.execute",
        /// Approve, reject, suspend, and delete users who are not admins.
        UsersManage = "users.manage",
        /// Change roles and permissions, and manage other admins.
        PermissionsManage = "permissions.manage",
    }
);

impl Permission {
    /// `permissions.manage` comes only with the admin role. Granting it to
    /// someone else, or to a script, would let them become an admin.
    pub fn grantable(self) -> bool {
        self != Permission::PermissionsManage
    }
}

text_enum!(Role { Admin = "admin", User = "user" });

impl Role {
    pub fn default_permissions(self) -> PermissionSet {
        match self {
            Role::Admin => PermissionSet::ALL,
            Role::User => [Permission::SettingsRead, Permission::SettingsWrite]
                .into_iter()
                .collect(),
        }
    }
}

text_enum!(UserStatus {
    /// Signed up, waiting for an admin.
    Pending = "pending",
    Active = "active",
    Suspended = "suspended",
    Rejected = "rejected",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PermissionSet(u32);

impl PermissionSet {
    pub const EMPTY: PermissionSet = PermissionSet(0);
    pub const ALL: PermissionSet = PermissionSet((1 << Permission::ALL.len()) - 1);

    pub fn contains(self, permission: Permission) -> bool {
        self.0 & (1 << permission as u32) != 0
    }

    pub fn set(&mut self, permission: Permission, allowed: bool) {
        let bit = 1 << permission as u32;
        if allowed {
            self.0 |= bit
        } else {
            self.0 &= !bit
        }
    }

    pub fn intersect(self, other: PermissionSet) -> PermissionSet {
        PermissionSet(self.0 & other.0)
    }

    pub fn names(self) -> Vec<String> {
        self.iter().map(|p| p.as_str().to_owned()).collect()
    }

    /// Skips names it does not know.
    pub fn from_names(names: &[String]) -> PermissionSet {
        names.iter().filter_map(|n| Permission::parse(n)).collect()
    }

    pub fn iter(self) -> impl Iterator<Item = Permission> {
        Permission::ALL
            .iter()
            .copied()
            .filter(move |p| self.contains(*p))
    }
}

impl FromIterator<Permission> for PermissionSet {
    fn from_iter<I: IntoIterator<Item = Permission>>(iter: I) -> Self {
        let mut set = PermissionSet::EMPTY;
        for permission in iter {
            set.set(permission, true);
        }
        set
    }
}
