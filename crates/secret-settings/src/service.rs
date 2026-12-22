use std::collections::HashMap;
use std::sync::Arc;

use secret_db::settings::{self as store, Change, Target};
use secret_db::{DbError, PgPool, audit, begin};
use secret_types::{Actor, Permission, Scope};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::{Registry, SettingDef};

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("there is no setting named {0}")]
    UnknownSetting(String),
    #[error("there is no such change")]
    UnknownChange,
    #[error("{key} must be {expected}")]
    Invalid { key: String, expected: String },
    #[error("{key} cannot be set at {scope} scope")]
    WrongScope { key: String, scope: &'static str },
    #[error("this needs the {} permission", .0.as_str())]
    NotPermitted(Permission),
    #[error("you cannot change this")]
    NotOwner,
    #[error("changing {0} affects security, so it must be confirmed")]
    ConfirmationRequired(String),
    #[error("this setting has changed since; only its latest change can be undone")]
    NotLatest,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Whose settings to resolve. Profile and chat owners must already be checked.
#[derive(Debug, Clone, Copy, Default)]
pub struct Context {
    pub user: Option<Uuid>,
    pub profile: Option<Uuid>,
    pub chat: Option<Uuid>,
}

/// A resolved value and where it came from. `source` is `None` for the default.
#[derive(Debug, Clone, PartialEq)]
pub struct Effective {
    pub value: Value,
    pub source: Option<Scope>,
}

/// Sent after a change is committed.
#[derive(Debug, Clone)]
pub struct Changed {
    pub key: &'static str,
}

/// The outcome of a write.
#[derive(Debug, Clone, Copy)]
pub struct Applied {
    /// `None` if the stored value was already the requested one.
    pub change_id: Option<Uuid>,
    pub needs_restart: bool,
}

#[derive(Clone)]
pub struct SettingsService {
    pool: PgPool,
    registry: Arc<Registry>,
    changed: broadcast::Sender<Changed>,
}

impl SettingsService {
    pub fn new(pool: PgPool, registry: Arc<Registry>) -> Self {
        SettingsService {
            pool,
            registry,
            changed: broadcast::channel(64).0,
        }
    }

    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Changed> {
        self.changed.subscribe()
    }

    fn def(&self, key: &str) -> Result<&SettingDef, SettingsError> {
        self.registry
            .get(key)
            .ok_or_else(|| SettingsError::UnknownSetting(key.into()))
    }

    pub async fn get(
        &self,
        actor: &Actor,
        ctx: &Context,
        key: &str,
    ) -> Result<Effective, SettingsError> {
        self.def(key)?;
        let mut all = self.get_all(actor, ctx).await?;
        Ok(all.remove(key).expect("every defined key is resolved"))
    }

    /// A system setting, read on behalf of the server itself.
    pub async fn system(&self, key: &str) -> Result<Value, SettingsError> {
        let effective = self.get(&Actor::SERVER, &Context::default(), key).await?;
        Ok(effective.value)
    }

    /// Every setting, resolved: chat, then profile, user, system, default.
    pub async fn get_all(
        &self,
        actor: &Actor,
        ctx: &Context,
    ) -> Result<HashMap<&'static str, Effective>, SettingsError> {
        let ids: Vec<Uuid> = [Some(Uuid::nil()), ctx.user, ctx.profile, ctx.chat]
            .into_iter()
            .flatten()
            .collect();
        let mut tx = begin(&self.pool, actor).await?;
        let rows = store::all_for(&mut tx, &ids).await?;
        drop(tx);

        let mut resolved: HashMap<&'static str, Effective> = self
            .registry
            .iter()
            .map(|def| {
                let value = (def.default)();
                (
                    def.key,
                    Effective {
                        value,
                        source: None,
                    },
                )
            })
            .collect();
        for (key, scope, value) in rows {
            let (Some(def), Some(scope)) = (self.registry.get(&key), Scope::parse(&scope)) else {
                continue; // Left by another version of Secret.
            };
            // A stored value may predate a tightened definition.
            if !def.scopes.contains(&scope) || def.kind.validate(&value).is_err() {
                tracing::warn!(
                    key,
                    scope = scope.as_str(),
                    "ignoring invalid stored setting"
                );
                continue;
            }
            let current = resolved.get_mut(def.key).expect("inserted above");
            if current.source < Some(scope) {
                *current = Effective {
                    value,
                    source: Some(scope),
                };
            }
        }
        Ok(resolved)
    }

    /// Stores `value` at `target`, or removes the stored value if it is `None`.
    pub async fn set(
        &self,
        actor: &Actor,
        target: &Target,
        key: &str,
        value: Option<Value>,
        confirmed: bool,
    ) -> Result<Applied, SettingsError> {
        let def = self.def(key)?;
        self.authorize(actor, target, def, value.as_ref(), confirmed)?;
        let mut tx = begin(&self.pool, actor).await?;
        store::lock(&mut tx, key, target).await?;
        let applied = self.write(&mut tx, actor, target, def, value, None).await?;
        self.commit(tx, def, applied).await
    }

    /// Reverses a change, if it is the latest one to that stored value.
    /// The undo is itself a change, so undoing it restores the value.
    pub async fn undo(
        &self,
        actor: &Actor,
        change_id: Uuid,
        confirmed: bool,
    ) -> Result<Applied, SettingsError> {
        let mut tx = begin(&self.pool, actor).await?;
        let change = store::change(&mut tx, change_id)
            .await?
            .ok_or(SettingsError::UnknownChange)?;
        let def = self.def(&change.key)?;
        let target = Target {
            scope: Scope::parse(&change.scope).ok_or(SettingsError::UnknownChange)?,
            scope_id: change.scope_id,
            user_id: change.user_id,
        };
        self.authorize(actor, &target, def, change.old_value.as_ref(), confirmed)?;
        store::lock(&mut tx, def.key, &target).await?;
        if store::latest_change(&mut tx, def.key, &target).await? != Some(change_id) {
            return Err(SettingsError::NotLatest);
        }
        let applied = self
            .write(
                &mut tx,
                actor,
                &target,
                def,
                change.old_value,
                Some(change_id),
            )
            .await?;
        self.commit(tx, def, applied).await
    }

    /// Changes the actor may see, newest first.
    pub async fn history(
        &self,
        actor: &Actor,
        before: Option<i64>,
        limit: i64,
    ) -> Result<Vec<Change>, SettingsError> {
        let mut tx = begin(&self.pool, actor).await?;
        Ok(store::changes(&mut tx, before, limit).await?)
    }

    fn authorize(
        &self,
        actor: &Actor,
        target: &Target,
        def: &SettingDef,
        value: Option<&Value>,
        confirmed: bool,
    ) -> Result<(), SettingsError> {
        if !def.scopes.contains(&target.scope) {
            return Err(SettingsError::WrongScope {
                key: def.key.into(),
                scope: target.scope.as_str(),
            });
        }
        let needed = match target.scope {
            Scope::System => Permission::SystemConfigure,
            _ => Permission::SettingsWrite,
        };
        if !actor.can(needed) {
            return Err(SettingsError::NotPermitted(needed));
        }
        let own = target.user_id.is_some() && target.user_id == actor.user_id;
        if target.scope != Scope::System && !own {
            return Err(SettingsError::NotOwner);
        }
        if let Some(value) = value {
            def.kind
                .validate(value)
                .map_err(|expected| SettingsError::Invalid {
                    key: def.key.into(),
                    expected,
                })?;
        }
        if def.needs_confirmation && !confirmed {
            return Err(SettingsError::ConfirmationRequired(def.key.into()));
        }
        Ok(())
    }

    /// The caller must hold the lock for this key and target.
    async fn write(
        &self,
        tx: &mut secret_db::PgConnection,
        actor: &Actor,
        target: &Target,
        def: &SettingDef,
        value: Option<Value>,
        undo_of: Option<Uuid>,
    ) -> Result<Option<Uuid>, SettingsError> {
        let old = store::get(tx, def.key, target).await?;
        if old == value {
            return Ok(None);
        }
        let id = store::write(
            tx,
            def.key,
            target,
            old.as_ref(),
            value.as_ref(),
            actor.user_id,
            undo_of,
        )
        .await?;
        let detail = json!({
            "scope": target.scope, "scope_id": target.scope_id,
            "old": old, "new": value, "undo_of": undo_of,
        });
        audit::record(tx, actor, "setting.change", def.key, detail).await?;
        Ok(Some(id))
    }

    async fn commit(
        &self,
        tx: secret_db::Transaction<'static, secret_db::Postgres>,
        def: &SettingDef,
        change_id: Option<Uuid>,
    ) -> Result<Applied, SettingsError> {
        tx.commit().await.map_err(DbError::from)?;
        if change_id.is_some() {
            // An error only means nobody is listening.
            let _ = self.changed.send(Changed { key: def.key });
        }
        Ok(Applied {
            change_id,
            needs_restart: def.needs_restart && change_id.is_some(),
        })
    }
}
