//! Programs that Secret keeps running.

use std::collections::HashMap;
use std::time::Duration;

use secret_db::services::{self as store, Service};
use secret_db::{DbError, begin, begin_system};
use secret_tools::services::{self, NewService};
use secret_types::Actor;
use time::OffsetDateTime;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::approvals::explain;
use crate::engine::Engine;
use crate::{CoreError, Result};

/// When it was last changed, and what its owner may do. If either changes,
/// it starts again, as it could be running where it no longer may.
type Version = (OffsetDateTime, Vec<String>);

/// A service that is looked after.
struct Kept {
    /// Which version of it.
    version: Version,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Drop for Kept {
    fn drop(&mut self) {
        // Also stops its command.
        self.task.abort();
    }
}

impl Engine {
    pub async fn services(&self, actor: &Actor) -> Result<Vec<Service>> {
        let user_id = actor.user_id.expect("services belong to users");
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::list(&mut tx, user_id).await?)
    }

    pub async fn service(&self, actor: &Actor, id: Uuid) -> Result<Service> {
        let all = self.services(actor).await?;
        let found = all.into_iter().find(|s| s.id == id);
        found.ok_or(CoreError::NotFound("service"))
    }

    /// The names of its environment variables. The values are never shown.
    pub fn service_env(&self, service: &Service) -> Vec<String> {
        services::env_names(self.0.models.vault(), service)
    }

    /// Saves it, and starts it if it is enabled.
    pub async fn save_service(&self, actor: &Actor, new: NewService) -> Result<Service> {
        if let Some(id) = new.id {
            self.service(actor, id).await?;
        }
        if let Some(id) = new.profile_id {
            self.0.memory.profile(actor, id).await?;
        }
        let (settings, vault) = (&self.0.settings, self.0.models.vault());
        let saved = services::save(&self.0.pool, settings, vault, actor, new).await;
        self.tools().services_changed().notify_one();
        saved.map_err(explain)
    }

    /// `start` (again, if it runs), `stop`, or `delete`.
    pub async fn manage_service(&self, actor: &Actor, id: Uuid, action: &str) -> Result<()> {
        self.service(actor, id).await?;
        let done = services::manage(&self.0.pool, actor, id, action).await;
        self.tools().services_changed().notify_one();
        done.map_err(explain)
    }

    /// The end of what it printed since it was last started.
    pub async fn service_log(&self, actor: &Actor, id: Uuid, limit: u64) -> Result<String> {
        let Some(command) = self.service(actor, id).await?.command_id else {
            return Ok(String::new());
        };
        let log = self.commands().tail(command, limit).await;
        log.map_err(|e| CoreError::Exec(e.into()))
    }

    /// Runs until the server stops.
    pub(crate) async fn keep_services(&self) {
        let settled = async {
            let mut tx = begin_system(&self.0.pool).await?;
            store::forget_states(&mut tx).await?;
            Ok::<_, DbError>(tx.commit().await?)
        };
        if let Err(error) = settled.await {
            tracing::error!(%error, "could not settle the state of services");
        }
        let mut kept: HashMap<Uuid, Kept> = HashMap::new();
        loop {
            if let Err(error) = self.adjust_services(&mut kept).await {
                tracing::error!(%error, "could not look after services");
            }
            // Those that are stopping have to be gone before they can start
            // again.
            let stopping = kept
                .values()
                .any(|k| *k.stop.borrow() && !k.task.is_finished());
            let wait = Duration::from_millis(if stopping { 200 } else { 30_000 });
            tokio::select! {
                _ = self.tools().services_changed().notified() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    async fn adjust_services(&self, kept: &mut HashMap<Uuid, Kept>) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        let wanted = store::enabled(&mut tx).await?;
        drop(tx);
        let mut start = Vec::new();
        let mut current = HashMap::new();
        for service in wanted {
            // Not those of suspended users.
            let actor = self.acting(service.user_id, Some(&service.permissions));
            if let Some(actor) = actor.await? {
                let version = (service.updated_at, actor.permissions.names());
                current.insert(service.id, version);
                start.push((service, actor));
            }
        }
        for (id, k) in kept.iter() {
            if current.get(id) != Some(&k.version) {
                k.stop.send_replace(true);
            }
        }
        // One that ended by itself stays, so that it is not started again.
        kept.retain(|_, k| !(*k.stop.borrow() && k.task.is_finished()));
        for (service, actor) in start {
            if kept.contains_key(&service.id) {
                continue;
            }
            let ctx = self.context(&actor, service.profile_id).await?;
            let (stop, stopping) = watch::channel(false);
            let id = service.id;
            let version = (service.updated_at, actor.permissions.names());
            let task = tokio::spawn(services::supervise(ctx, service, stopping));
            kept.insert(
                id,
                Kept {
                    version,
                    stop,
                    task,
                },
            );
        }
        Ok(())
    }
}
