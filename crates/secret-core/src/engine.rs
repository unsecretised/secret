//! Runs chats: decides when each one starts, and keeps track of those that
//! are going.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use secret_db::runs::{self, Queued, Run};
use secret_db::{
    DbError, PgPool, begin, begin_system, chats, commit_lazily, execution, lock, users,
};
use secret_files::Files;
use secret_memory::{MemoryError, MemoryService};
use secret_models::{ModelService, Target};
use secret_push::Apns;
use secret_scheduler::{
    Lane, Load, LoadSource, Metric, Running, Smoother, Waiting, plan, positions,
};
use secret_settings::{Context, SettingsService, keys};
use secret_tools::{Commands, Toolbox};
use secret_types::{Actor, PermissionSet, UserStatus};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot, watch};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::cache::ChatCache;
use crate::execute::Answer;
use crate::{CoreError, Result};

/// Cheap to clone. Only one engine may work on a database at a time.
#[derive(Clone)]
pub struct Engine(pub(crate) Arc<Inner>);

pub(crate) struct Inner {
    pub pool: PgPool,
    pub settings: SettingsService,
    pub models: ModelService,
    pub memory: MemoryService,
    pub tools: Toolbox,
    pub cache: ChatCache,
    /// True once the server is shutting down.
    pub closing: watch::Sender<bool>,
    /// True once every answer has then been saved, so followers can go.
    pub closed: watch::Sender<bool>,
    load: Arc<dyn LoadSource>,
    /// Every run that has not ended.
    live: Mutex<HashMap<Uuid, Live>>,
    /// Runs that a task of this server works on.
    executing: Mutex<HashSet<Uuid>>,
    wake: Notify,
    /// A schedule was changed.
    pub schedules: Notify,
    /// Something was delivered to a webhook.
    pub hooks: Notify,
    /// There is something to tell someone.
    pub notifications: Notify,
    pub apns: Apns,
    /// There may be something new to index.
    index: Notify,
    smoother: Mutex<Smoother>,
    local_running: AtomicBool,
    helpers: Mutex<Vec<Helper>>,
    tasks: Mutex<JoinSet<()>>,
    /// The queue positions last announced. Also keeps ticks from overlapping.
    announced: tokio::sync::Mutex<HashMap<Uuid, usize>>,
    /// How many microphones each user has open.
    pub listening: Mutex<HashMap<Uuid, usize>>,
}

struct Live {
    /// Signalled when the run has new events. Dropped when it ends.
    more: watch::Sender<()>,
    stop: watch::Sender<bool>,
}

/// A small job, such as writing a title, that needs a slot of its own. These
/// wait behind every chat and are not kept across restarts.
struct Helper {
    id: Uuid,
    lane: Lane,
    max_concurrent: usize,
    state: HelperState,
}

enum HelperState {
    Waiting(oneshot::Sender<()>),
    Running(Instant),
}

/// Frees the slot when dropped.
pub(crate) struct HelperSlot {
    engine: Engine,
    id: Uuid,
}

impl Drop for HelperSlot {
    fn drop(&mut self) {
        let mut helpers = self.engine.0.helpers.lock().expect("no panics while held");
        helpers.retain(|h| h.id != self.id);
        drop(helpers);
        self.engine.0.wake.notify_one();
    }
}

fn lane(is_local: bool, endpoint_id: Uuid) -> Lane {
    if is_local {
        Lane::Local
    } else {
        Lane::Remote(endpoint_id)
    }
}

pub struct QueueItem {
    pub run_id: Uuid,
    pub chat_id: Uuid,
    /// Place among those waiting for the same machine or endpoint, from 1.
    pub position: usize,
}

pub struct QueueStatus {
    /// The caller's own waiting runs.
    pub waiting: Vec<QueueItem>,
    /// Everyone's.
    pub total_waiting: usize,
    pub total_running: usize,
    pub load: Load,
}

impl Engine {
    pub fn new(
        pool: PgPool,
        settings: SettingsService,
        models: ModelService,
        load: Arc<dyn LoadSource>,
        data: PathBuf,
    ) -> Engine {
        let tools = Toolbox::new(pool.clone(), settings.clone(), models.vault().clone(), data);
        let memory = MemoryService::new(
            pool.clone(),
            settings.clone(),
            models.clone(),
            tools.names(),
        );
        Engine(Arc::new(Inner {
            pool,
            settings,
            models,
            memory,
            tools,
            cache: ChatCache::default(),
            closing: watch::channel(false).0,
            closed: watch::channel(false).0,
            load,
            live: Mutex::default(),
            executing: Mutex::default(),
            wake: Notify::new(),
            schedules: Notify::new(),
            hooks: Notify::new(),
            notifications: Notify::new(),
            apns: Apns::default(),
            index: Notify::new(),
            smoother: Mutex::default(),
            local_running: AtomicBool::new(false),
            helpers: Mutex::default(),
            tasks: Mutex::default(),
            announced: tokio::sync::Mutex::default(),
            listening: Mutex::default(),
        }))
    }

    pub fn models(&self) -> &ModelService {
        &self.0.models
    }

    pub fn memory(&self) -> &MemoryService {
        &self.0.memory
    }

    pub fn tools(&self) -> &Toolbox {
        &self.0.tools
    }

    pub fn files(&self) -> &Files {
        self.0.tools.files()
    }

    pub fn commands(&self) -> &Commands {
        self.0.tools.commands()
    }

    /// Call after changing memory, or which model embeds it.
    pub fn memory_changed(&self) {
        self.0.index.notify_one();
    }

    /// Picks up where the last server left off, then starts working.
    pub async fn start(&self) -> Result<()> {
        self.recover().await?;
        // May wait for the tunnel, which should keep nobody from their chats.
        let engine = self.clone();
        self.spawn(async move {
            let mut closing = engine.0.closing.subscribe();
            tokio::select! {
                _ = engine.settle_tunnel() => {}
                _ = closing.wait_for(|c| *c) => {}
            }
        });
        let engine = self.clone();
        self.spawn(async move { engine.work().await });
        let engine = self.clone();
        self.spawn(async move { engine.watch_load().await });
        let engine = self.clone();
        self.spawn(async move {
            let mut closing = engine.0.closing.subscribe();
            tokio::select! {
                _ = engine.keep_index() => {}
                _ = closing.wait_for(|c| *c) => {}
            }
        });
        let engine = self.clone();
        self.spawn(async move {
            let mut closing = engine.0.closing.subscribe();
            tokio::select! {
                _ = engine.keep_delivering() => {}
                _ = closing.wait_for(|c| *c) => {}
            }
        });
        let engine = self.clone();
        self.spawn(async move {
            let mut closing = engine.0.closing.subscribe();
            tokio::select! {
                _ = engine.keep_schedules() => {}
                _ = closing.wait_for(|c| *c) => {}
            }
        });
        let engine = self.clone();
        self.spawn(async move {
            let mut closing = engine.0.closing.subscribe();
            tokio::select! {
                _ = engine.keep_hooks() => {}
                _ = closing.wait_for(|c| *c) => {}
            }
        });
        let engine = self.clone();
        self.spawn(async move {
            let mut closing = engine.0.closing.subscribe();
            tokio::select! {
                _ = engine.keep_notifying() => {}
                _ = closing.wait_for(|c| *c) => {}
            }
        });
        let engine = self.clone();
        self.spawn(async move {
            let mut closing = engine.0.closing.subscribe();
            tokio::select! {
                _ = engine.keep_services() => {}
                _ = closing.wait_for(|c| *c) => {}
            }
        });
        Ok(())
    }

    /// Stops generating, saves what there is, and ends event streams. Queued
    /// runs stay queued.
    pub async fn shut_down(&self) {
        self.commands().close();
        self.0.closing.send_replace(true);
        let mut tasks = std::mem::take(&mut *self.0.tasks.lock().expect("no panics while held"));
        let all = async { while tasks.join_next().await.is_some() {} };
        if tokio::time::timeout(Duration::from_secs(10), all)
            .await
            .is_err()
        {
            tracing::warn!(
                "some chats did not stop in time; they will be marked interrupted at the next start"
            );
        }
        self.tools().mcp().close();
        self.tools().browsers().close().await;
        self.commands().shut_down().await;
        self.0.closed.send_replace(true);
    }

    pub(crate) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self.0.tasks.lock().expect("no panics while held");
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task);
    }

    /// Runs interrupted by a crash are marked, never repeated: they may have
    /// had effects. Queued ones had not begun, so they keep their place.
    async fn recover(&self) -> Result<()> {
        self.commands().recover().await?;
        let mut tx = begin_system(&self.0.pool).await?;
        let running = runs::left_running(&mut tx).await?;
        let queued = runs::queued(&mut tx, 0).await?;
        let waiting = runs::waiting(&mut tx).await?;
        drop(tx);
        let interrupted = running.len();
        for run in running {
            self.interrupt(run.id).await?;
        }
        for id in queued.iter().map(|q| q.id).chain(waiting) {
            self.add_live(id);
        }
        if !queued.is_empty() || interrupted > 0 {
            tracing::info!(queued = queued.len(), interrupted, "recovered chats");
        }
        Ok(())
    }

    /// Ends a run that nobody works on, with what its events say.
    async fn interrupt(&self, run_id: Uuid) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        let events = runs::events(&mut tx, run_id, 0).await?;
        drop(tx);
        let answer = Answer::from_events(&events);
        self.finish(run_id, "running", "interrupted", Some(&answer), None)
            .await
    }

    /// If the connection breaks while runs are being started, they may be
    /// marked as running though nobody was told. They would keep their places
    /// in the queue.
    async fn end_lost_runs(&self) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        let running = runs::left_running(&mut tx).await?;
        drop(tx);
        for run in running {
            let lost = {
                let executing = self.0.executing.lock().expect("no panics while held");
                !executing.contains(&run.id)
            };
            if lost {
                tracing::warn!(run_id = %run.id, "a chat was started, but the database went away");
                self.interrupt(run.id).await?;
            }
        }
        Ok(())
    }

    async fn work(&self) {
        let mut closing = self.0.closing.subscribe();
        let mut failed = false;
        while !*closing.borrow() {
            let done = async {
                if failed {
                    self.end_lost_runs().await?;
                }
                self.tick().await
            };
            let done = done.await;
            failed = done.is_err();
            if let Err(error) = done {
                tracing::error!(%error, "could not update the queue");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            tokio::select! {
                _ = self.0.wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                _ = closing.changed() => {}
            }
        }
    }

    /// Reads the load each second while a local chat is running.
    async fn watch_load(&self) {
        let mut closing = self.0.closing.subscribe();
        let mut second = tokio::time::interval(Duration::from_secs(1));
        while !*closing.borrow() {
            tokio::select! {
                _ = second.tick() => {}
                _ = closing.changed() => continue,
            }
            if !self.0.local_running.load(Ordering::Relaxed) {
                continue;
            }
            let Ok(window) = self.0.settings.system(keys::QUEUE_SMOOTHING).await else {
                continue; // Reported by the queue, which reads settings too.
            };
            let asked = Instant::now();
            let load = self.read_load().await;
            let window = Duration::from_secs(window.as_u64().expect("validated as an integer"));
            let mut smoother = self.0.smoother.lock().expect("no panics while held");
            smoother.push(asked, load, window);
            drop(smoother);
            self.0.wake.notify_one();
        }
    }

    /// Keeps memory searchable, a little at a time.
    async fn keep_index(&self) {
        // Users whose embedding model did not work, and when to try again.
        let mut resting: HashMap<Uuid, Instant> = HashMap::new();
        loop {
            match self.index_some(&mut resting).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => tracing::error!(%error, "could not index memory"),
            }
            tokio::select! {
                _ = self.0.index.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    }

    /// One batch for each user, so that nobody waits for another's long
    /// document. Returns whether there may be more.
    async fn index_some(&self, resting: &mut HashMap<Uuid, Instant>) -> Result<bool> {
        let memory = &self.0.memory;
        let mut more = memory.index_messages().await?;
        for user_id in memory.users_to_index().await? {
            if resting
                .get(&user_id)
                .is_some_and(|until| *until > Instant::now())
            {
                continue;
            }
            resting.remove(&user_id);
            let result = async {
                let Some(batch) = memory.next_batch(user_id).await? else {
                    return Ok(false);
                };
                // Takes its turn behind every chat.
                let _slot = self.helper_slot(&batch.target).await;
                memory.embed_batch(user_id, batch).await?;
                Ok::<bool, MemoryError>(true)
            };
            match result.await {
                Ok(did_some) => more |= did_some,
                Err(MemoryError::Db(error)) => return Err(error.into()),
                Err(error) => {
                    tracing::warn!(%error, "could not embed memory; trying again in a minute");
                    resting.insert(user_id, Instant::now() + Duration::from_secs(60));
                }
            }
        }
        Ok(more)
    }

    async fn read_load(&self) -> Load {
        let source = self.0.load.clone();
        let load = tokio::task::spawn_blocking(move || source.sample()).await;
        load.unwrap_or_default()
    }

    /// Starts whatever may start now, and announces changed positions.
    async fn tick(&self) -> Result<()> {
        // Before opening a transaction, so as not to hold two connections.
        let settings = self
            .0
            .settings
            .get_all(&Actor::SERVER, &Context::default())
            .await?;
        let number = |key: &str| {
            settings[key]
                .value
                .as_i64()
                .expect("validated as an integer")
        };
        let metric = settings[keys::QUEUE_METRIC]
            .value
            .as_str()
            .and_then(Metric::parse);
        let metric = metric.expect("validated as one of the choices");
        // Until a full window has passed, the average is of too few readings.
        let warm_up = number(keys::QUEUE_WARM_UP).max(number(keys::QUEUE_SMOOTHING));

        let mut announced = self.0.announced.lock().await;
        let mut tx = begin_system(&self.0.pool).await?;
        lock(&mut tx, "queue").await?;
        let (queued, orphans): (Vec<Queued>, Vec<Queued>) =
            runs::queued(&mut tx, number(keys::QUEUE_AUTOMATIC_DELAY))
                .await?
                .into_iter()
                .partition(|q| q.endpoint_id.is_some());
        let mut running: Vec<Running> = runs::running(&mut tx)
            .await?
            .into_iter()
            .map(|r| Running {
                lane: lane(r.is_local, r.endpoint_id.unwrap_or_default()),
                seconds: r.seconds,
            })
            .collect();
        let mut waiting: Vec<Waiting> = queued.iter().map(needs).collect();
        let mut helper_ids = Vec::new();
        for h in self.0.helpers.lock().expect("no panics while held").iter() {
            match &h.state {
                HelperState::Waiting(_) => {
                    helper_ids.push(h.id);
                    waiting.push(Waiting {
                        lane: h.lane,
                        max_concurrent: h.max_concurrent,
                    });
                }
                HelperState::Running(since) => running.push(Running {
                    lane: h.lane,
                    seconds: since.elapsed().as_secs_f64(),
                }),
            }
        }

        let any_local = running.iter().any(|r| r.lane == Lane::Local);
        let load = {
            let mut smoother = self.0.smoother.lock().expect("no panics while held");
            if !any_local {
                smoother.clear();
            }
            // What was read before the latest start says nothing about now.
            let local = running.iter().filter(|r| r.lane == Lane::Local);
            let latest = local.map(|r| r.seconds).reduce(f64::min);
            let since = latest.and_then(|s| {
                let ago = Duration::try_from_secs_f64(s).ok()?;
                Instant::now().checked_sub(ago)
            });
            smoother.average(since).by(metric)
        };
        let chosen = plan(&waiting, &running, load, warm_up as f64);

        let mut started = Vec::new();
        for i in chosen.iter().copied().filter(|i| *i < queued.len()) {
            let q = &queued[i];
            let endpoint_id = q.endpoint_id.expect("orphans were set aside");
            // False if it was cancelled just now.
            if runs::start(&mut tx, q.id, endpoint_id, q.is_local == Some(true)).await? {
                chats::set_message_status(&mut tx, q.message_id, "running").await?;
                started.push(q);
            }
        }
        tx.commit().await.map_err(DbError::from)?;

        for i in chosen.iter().filter(|i| **i >= queued.len()) {
            self.start_helper(helper_ids[i - queued.len()]);
        }
        let starts_local = chosen.iter().any(|i| waiting[*i].lane == Lane::Local);
        self.0
            .local_running
            .store(any_local || starts_local, Ordering::Relaxed);
        for q in &started {
            self.0.cache.invalidate(q.chat_id);
            self.add_live(q.id);
            let (engine, id) = (self.clone(), q.id);
            self.0
                .executing
                .lock()
                .expect("no panics while held")
                .insert(id);
            self.spawn(async move {
                engine.execute(id).await;
                let mut executing = engine.0.executing.lock().expect("no panics while held");
                executing.remove(&id);
            });
        }

        for q in &orphans {
            self.next_model(
                q.id,
                "queued",
                "the model or its endpoint was removed",
                None,
            )
            .await?;
        }
        let left: Vec<&Queued> = queued
            .iter()
            .enumerate()
            .filter_map(|(i, q)| (!chosen.contains(&i)).then_some(q))
            .collect();
        let places = positions(&left.iter().map(|q| needs(q)).collect::<Vec<_>>());
        let now: HashMap<Uuid, usize> = left.iter().map(|q| q.id).zip(places).collect();
        for (id, position) in &now {
            if announced.get(id) != Some(position) {
                self.announce_position(*id, *position).await?;
            }
        }
        *announced = now;
        Ok(())
    }

    async fn announce_position(&self, run_id: Uuid, position: usize) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        commit_lazily(&mut tx).await?;
        let run = runs::get_for_update(&mut tx, run_id).await?;
        if run.is_some_and(|r| r.state == "queued") {
            runs::append_event(&mut tx, run_id, "queue", &json!({ "position": position })).await?;
            tx.commit().await.map_err(DbError::from)?;
            self.signal(run_id);
        }
        Ok(())
    }

    // ---- Small jobs ----

    fn start_helper(&self, id: Uuid) {
        let mut helpers = self.0.helpers.lock().expect("no panics while held");
        let Some(helper) = helpers.iter_mut().find(|h| h.id == id) else {
            return; // Given up in the meantime.
        };
        let state = std::mem::replace(&mut helper.state, HelperState::Running(Instant::now()));
        if let HelperState::Waiting(go) = state {
            // If nobody is listening, the slot is about to be dropped.
            let _ = go.send(());
        }
    }

    /// Waits for a turn to use `target` for a small job.
    pub(crate) async fn helper_slot(&self, target: &Target) -> HelperSlot {
        let (go, started) = oneshot::channel();
        let slot = HelperSlot {
            engine: self.clone(),
            id: Uuid::now_v7(),
        };
        self.0
            .helpers
            .lock()
            .expect("no panics while held")
            .push(Helper {
                id: slot.id,
                lane: lane(target.is_local, target.endpoint_id),
                max_concurrent: target.max_concurrent as usize,
                state: HelperState::Waiting(go),
            });
        self.0.wake.notify_one();
        started.await.expect("only dropped together with the slot");
        slot
    }

    // ---- Live runs ----

    /// Call before the run can start, so that no signal is missed.
    pub(crate) fn add_live(&self, run_id: Uuid) {
        let mut live = self.0.live.lock().expect("no panics while held");
        live.entry(run_id).or_insert_with(|| Live {
            more: watch::channel(()).0,
            stop: watch::channel(false).0,
        });
    }

    pub(crate) fn remove_live(&self, run_id: Uuid) {
        self.0
            .live
            .lock()
            .expect("no panics while held")
            .remove(&run_id);
    }

    pub(crate) fn follow(&self, run_id: Uuid) -> Option<watch::Receiver<()>> {
        let live = self.0.live.lock().expect("no panics while held");
        live.get(&run_id).map(|l| l.more.subscribe())
    }

    pub(crate) fn stop_signal(&self, run_id: Uuid) -> Option<watch::Receiver<bool>> {
        let live = self.0.live.lock().expect("no panics while held");
        live.get(&run_id).map(|l| l.stop.subscribe())
    }

    pub(crate) fn signal(&self, run_id: Uuid) {
        if let Some(live) = self
            .0
            .live
            .lock()
            .expect("no panics while held")
            .get(&run_id)
        {
            live.more.send_replace(());
        }
    }

    pub(crate) fn signal_stop(&self, run_id: Uuid) {
        if let Some(live) = self
            .0
            .live
            .lock()
            .expect("no panics while held")
            .get(&run_id)
        {
            live.stop.send_replace(true);
        }
    }

    pub(crate) fn wake(&self) {
        self.0.wake.notify_one();
    }

    /// Appends an event and tells followers. False if the run was deleted.
    pub(crate) async fn emit(&self, run_id: Uuid, kind: &str, data: Value) -> Result<bool> {
        let mut tx = begin_system(&self.0.pool).await?;
        commit_lazily(&mut tx).await?;
        let seq = runs::append_event(&mut tx, run_id, kind, &data).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.signal(run_id);
        Ok(seq.is_some())
    }

    /// Ends a run that is in state `from`, saving its answer. Without one,
    /// what was saved before is kept. Does nothing if it is in another state.
    pub(crate) async fn finish(
        &self,
        run_id: Uuid,
        from: &str,
        to: &str,
        answer: Option<&Answer>,
        error: Option<&str>,
    ) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        let run = runs::get_for_update(&mut tx, run_id).await?;
        let Some(run) = run.filter(|r| r.state == from) else {
            return Ok(());
        };
        let message = chats::message(&mut tx, run.user_id, run.message_id).await?;
        let mut message = message.expect("a run is deleted with its message");
        message.status = to.to_owned();
        message.error = error.map(str::to_owned);
        match answer {
            Some(answer) => answer.fill(&mut message),
            None => Answer::never_ran(&mut message),
        }
        chats::finish_message(&mut tx, &message).await?;
        runs::finish(&mut tx, run_id, to).await?;
        execution::cancel_approvals(&mut tx, run_id).await?;
        secret_db::questions::cancel(&mut tx, run_id).await?;
        let done = json!({
            "status": to, "error": error, "message_id": message.id, "model": message.model,
            "prompt_tokens": message.prompt_tokens, "completion_tokens": message.completion_tokens,
            "first_output_ms": message.first_output_ms, "duration_ms": message.duration_ms,
        });
        runs::append_event(&mut tx, run_id, "done", &done).await?;
        crate::notifications::add_run(&mut tx, &run, to, &message.body, error).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.0.notifications.notify_one();
        self.0.cache.invalidate(run.chat_id);
        self.remove_live(run_id);
        self.wake();
        self.memory_changed();
        // The chat is free to hear about its background commands.
        self.commands().wake();
        Ok(())
    }

    /// Queues a run again for its next model, or fails it if there is none.
    /// Only for runs that have not produced any output.
    pub(crate) async fn next_model(
        &self,
        run_id: Uuid,
        from: &str,
        error: &str,
        answer: Option<&Answer>,
    ) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        let run = runs::get_for_update(&mut tx, run_id).await?;
        let Some(run) = run.filter(|r| r.state == from) else {
            return Ok(());
        };
        let next = run.attempt + 1;
        if next as usize >= run.candidates.len() {
            drop(tx);
            return self
                .finish(run_id, from, "failed", answer, Some(error))
                .await;
        }
        runs::requeue(&mut tx, run_id, next).await?;
        chats::set_message_status(&mut tx, run.message_id, "queued").await?;
        let event = json!({ "error": error, "model": answer.and_then(|a| a.model.as_deref()) });
        runs::append_event(&mut tx, run_id, "retry", &event).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.0.cache.invalidate(run.chat_id);
        self.signal(run_id);
        self.wake();
        Ok(())
    }

    // ---- For users ----

    pub async fn run(&self, actor: &Actor, id: Uuid) -> Result<Run> {
        let mut tx = begin(&self.0.pool, actor).await?;
        runs::get(&mut tx, id)
            .await?
            .ok_or(CoreError::NotFound("run"))
    }

    /// Cancels a queued run, or tells a running one to stop. What it has
    /// written so far is kept. Harmless if it has already ended.
    pub async fn stop(&self, actor: &Actor, id: Uuid) -> Result<Run> {
        self.run(actor, id).await?;
        // First, in case it is being started right now.
        self.signal_stop(id);
        for from in ["queued", "waiting"] {
            self.finish(id, from, "stopped", None, None).await?;
        }
        // Usually takes a few milliseconds, so let the reply say how it ended.
        if let Some(mut more) = self.follow(id) {
            let ended = async { while more.changed().await.is_ok() {} };
            let _ = tokio::time::timeout(Duration::from_secs(2), ended).await;
        }
        self.run(actor, id).await
    }

    pub async fn queue(&self, actor: &Actor) -> Result<QueueStatus> {
        let delay = self.0.settings.system(keys::QUEUE_AUTOMATIC_DELAY).await?;
        let mut tx = begin_system(&self.0.pool).await?;
        let queued =
            runs::queued(&mut tx, delay.as_i64().expect("validated as an integer")).await?;
        let total_running = runs::running(&mut tx).await?.len();
        drop(tx);
        let places = positions(&queued.iter().map(needs).collect::<Vec<_>>());
        Ok(QueueStatus {
            total_waiting: queued.len(),
            total_running,
            waiting: queued
                .iter()
                .zip(places)
                .filter(|(q, _)| Some(q.user_id) == actor.user_id)
                .map(|(q, position)| QueueItem {
                    run_id: q.id,
                    chat_id: q.chat_id,
                    position,
                })
                .collect(),
            load: self.read_load().await,
        })
    }

    /// Who a run or command acts as: its user, with what they may do now, but
    /// no more than what `granted` allowed when it was started. `None` if the
    /// user may not do anything any more.
    pub(crate) async fn acting(
        &self,
        user_id: Uuid,
        granted: Option<&[String]>,
    ) -> Result<Option<Actor>> {
        let mut tx = begin_system(&self.0.pool).await?;
        let user = users::get_any(&mut tx, user_id).await?;
        let user = user.filter(|u| u.status == UserStatus::Active);
        Ok(user.map(|u| {
            let mut actor = u.actor();
            if let Some(granted) = granted {
                let granted = PermissionSet::from_names(granted);
                actor.permissions = actor.permissions.intersect(granted);
            }
            actor
        }))
    }

    /// Stops everything a user has going, because they were suspended.
    pub async fn halt_user(&self, user_id: Uuid) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        let active = runs::active_of(&mut tx, user_id).await?;
        drop(tx);
        for id in active {
            self.signal_stop(id);
            for from in ["queued", "waiting"] {
                self.finish(id, from, "stopped", None, None).await?;
            }
        }
        self.commands().stop_user(user_id);
        self.tools().services_changed().notify_one();
        Ok(())
    }

    /// Hourly housekeeping.
    pub async fn clean_up(&self) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        runs::clean_up(&mut tx).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.clean_up_schedules().await?;
        self.clean_up_hooks().await?;
        self.clean_up_notifications().await?;
        Ok(self.commands().clean_up().await?)
    }
}

fn needs(q: &Queued) -> Waiting {
    Waiting {
        lane: lane(q.is_local == Some(true), q.endpoint_id.unwrap_or_default()),
        max_concurrent: q.max_concurrent.unwrap_or(1) as usize,
    }
}
