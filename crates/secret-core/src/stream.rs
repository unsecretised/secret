//! Following a run's events, live or after the fact.

use std::collections::VecDeque;
use std::time::Duration;

use secret_db::runs::{self, Event};
use secret_db::{begin, begin_system};
use secret_types::Actor;
use tokio::sync::watch;
use uuid::Uuid;

use crate::engine::Engine;
use crate::{CoreError, Result};

/// Events are read from the database, so a client that was away gets exactly
/// what it missed. The in-memory signal only says that there is more.
pub struct EventStream {
    engine: Engine,
    run_id: Uuid,
    after: i32,
    ready: VecDeque<Event>,
    /// `None` once the run has ended.
    more: Option<watch::Receiver<()>>,
    ended: bool,
}

impl Engine {
    /// Events after number `after`. `None` if the run has ended and there are
    /// no more.
    pub async fn events(
        &self,
        actor: &Actor,
        run_id: Uuid,
        after: i32,
    ) -> Result<Option<EventStream>> {
        // Before reading the state, so a change in between is noticed.
        let more = self.follow(run_id);
        let mut tx = begin(&self.0.pool, actor).await?;
        let run = runs::get(&mut tx, run_id).await?;
        let run = run.ok_or(CoreError::NotFound("run"))?;
        let ready: VecDeque<Event> = runs::events(&mut tx, run_id, after).await?.into();
        if ready.is_empty() && !matches!(run.state.as_str(), "queued" | "running" | "waiting") {
            return match runs::events(&mut tx, run_id, 0).await?.is_empty() {
                true => Err(CoreError::EventsGone),
                false => Ok(None),
            };
        }
        Ok(Some(EventStream {
            engine: self.clone(),
            run_id,
            after: ready.back().map_or(after, |e| e.seq),
            ready,
            more,
            ended: false,
        }))
    }
}

impl EventStream {
    /// The next event. `None` after the last one, or when the server stops.
    pub async fn next(&mut self) -> Result<Option<Event>> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                self.ended = event.kind == "done";
                return Ok(Some(event));
            }
            if self.ended {
                return Ok(None);
            }
            let mut closed = self.engine.0.closed.subscribe();
            let mut last = true;
            if let Some(more) = &mut self.more {
                tokio::select! {
                    changed = more.changed() => last = changed.is_err(),
                    // In case a signal was missed.
                    _ = tokio::time::sleep(Duration::from_secs(15)) => last = false,
                    _ = closed.wait_for(|c| *c) => {}
                }
            }
            let mut tx = begin_system(&self.engine.0.pool).await?;
            self.ready = runs::events(&mut tx, self.run_id, self.after).await?.into();
            drop(tx);
            match self.ready.back() {
                Some(event) => self.after = event.seq,
                None if last => return Ok(None),
                None => {}
            }
        }
    }
}
