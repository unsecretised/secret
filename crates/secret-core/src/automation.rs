//! Chats that start or go on without anyone saying something.

use std::time::Duration;

use secret_db::chats::{self, Chat};
use secret_db::schedules::{self as store, Schedule, ScheduleRun};
use secret_db::{DbError, begin, begin_system};
use secret_settings::{Context, keys};
use secret_tools::{NewSchedule, ToolError, schedules};
use secret_types::Actor;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::approvals::explain;
use crate::chats::{Idempotency, message, replay};
use crate::context::title_from;
use crate::engine::Engine;
use crate::parts::Part;
use crate::{CoreError, Result, Started};

/// Later than this, a time counts as missed.
const LATE: time::Duration = time::Duration::minutes(10);
/// Kept for each schedule.
const KEPT_RUNS: i64 = 100;

/// A message that nobody is there to send.
pub(crate) struct Automatic {
    /// Goes on there, or starts a new chat.
    pub chat_id: Option<Uuid>,
    pub title: String,
    pub profile_id: Option<Uuid>,
    pub model_id: Option<Uuid>,
    /// The user's own words, from when they set this up.
    pub text: String,
    /// What came from elsewhere, and is not to be trusted.
    pub notice: Option<String>,
    pub answer: bool,
    /// What it is in the queue: `cron` or `webhook`.
    pub trigger: &'static str,
    /// The same key again changes nothing.
    pub key: String,
}

impl Engine {
    pub(crate) async fn send_automatically(
        &self,
        actor: &Actor,
        new: Automatic,
    ) -> Result<Started> {
        let user_id = actor.user_id.expect("chats belong to users");
        let once = Some(Idempotency::new(&new.key, &new.key)?);
        let mut chat = None;
        if let Some(id) = new.chat_id {
            let mut tx = begin(&self.0.pool, actor).await?;
            let found = chats::get(&mut tx, user_id, id).await?;
            chat = Some(found.ok_or(CoreError::NotFound("chat"))?);
        }
        let mut candidates = Vec::new();
        if new.answer {
            let its = chat.as_ref().and_then(|c| c.model_id);
            let found = self.candidates(actor, new.model_id, its, new.profile_id);
            candidates = found.await?;
        }
        let mut tx = begin(&self.0.pool, actor).await?;
        if let Some(earlier) = replay(&mut tx, user_id, &once).await? {
            return Ok(earlier);
        }
        let chat = match chat {
            Some(chat) => {
                // Locked, as in `send_message`.
                let chat = chats::get_for_update(&mut tx, user_id, chat.id).await?;
                chat.ok_or(CoreError::NotFound("chat"))?
            }
            None => {
                let now = OffsetDateTime::now_utc();
                let chat = Chat {
                    id: Uuid::now_v7(),
                    user_id,
                    title: title_from(&new.title),
                    title_is_custom: true,
                    model_id: new.model_id,
                    head_message_id: None,
                    branched_from: None,
                    profile_id: new.profile_id,
                    memory: true,
                    pinned: false,
                    archived: false,
                    created_at: now,
                    updated_at: now,
                };
                chats::insert(&mut tx, &chat).await?;
                chat
            }
        };
        let mut said = message(&chat, chat.head_message_id, "user", &new.text, "complete");
        if let Some(text) = new.notice {
            let parts = said.parts.as_array_mut().expect("made as a list");
            parts.push(json!(Part::Notice {
                text: text.replace('\0', "")
            }));
        }
        chats::insert_message(&mut tx, &said).await?;
        let mut started = Started {
            chat_id: chat.id,
            user_message_id: Some(said.id),
            message_id: None,
            run_id: None,
        };
        if new.answer {
            let queued =
                self.queue_answer(&mut tx, actor, &chat, said.id, new.trigger, &candidates);
            let (message_id, run_id) = queued.await?;
            started.message_id = Some(message_id);
            started.run_id = Some(run_id);
        } else {
            chats::set_head(&mut tx, chat.id, said.id).await?;
        }
        self.commit(tx, user_id, once, &started).await?;
        Ok(started)
    }

    /// The name of the time zone that a user has set.
    pub async fn time_zone(&self, actor: &Actor, profile_id: Option<Uuid>) -> Result<String> {
        let context = Context {
            user: actor.user_id,
            profile: profile_id,
            chat: None,
        };
        let settings = &self.0.settings;
        let set = settings.get(actor, &context, keys::TIME_ZONE).await?;
        Ok(secret_settings::time_zone_name(&set.value))
    }

    pub async fn schedules(&self, actor: &Actor) -> Result<Vec<Schedule>> {
        let user_id = actor.user_id.expect("schedules belong to users");
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::list(&mut tx, user_id).await?)
    }

    pub async fn schedule(&self, actor: &Actor, id: Uuid) -> Result<Schedule> {
        let all = self.schedules(actor).await?;
        let found = all.into_iter().find(|s| s.id == id);
        found.ok_or(CoreError::NotFound("schedule"))
    }

    pub async fn save_schedule(&self, actor: &Actor, new: NewSchedule) -> Result<Schedule> {
        if let Some(id) = new.id {
            self.schedule(actor, id).await?;
        }
        if let Some(id) = new.profile_id {
            self.0.memory.profile(actor, id).await?;
        }
        if let Some(id) = new.model_id {
            self.0.models.model(actor, id).await?;
        }
        let saved = schedules::save(&self.0.pool, actor, new).await;
        self.0.schedules.notify_one();
        saved.map_err(explain)
    }

    pub async fn delete_schedule(&self, actor: &Actor, id: Uuid) -> Result<()> {
        self.schedule(actor, id).await?;
        let deleted = schedules::delete(&self.0.pool, actor, id).await;
        deleted.map_err(explain)
    }

    pub async fn schedule_runs(
        &self,
        actor: &Actor,
        id: Uuid,
        limit: i64,
    ) -> Result<Vec<ScheduleRun>> {
        let schedule = self.schedule(actor, id).await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::runs(&mut tx, schedule.user_id, id, limit).await?)
    }

    /// Runs it now, whatever its times. Those stay as they are.
    pub async fn run_schedule(&self, actor: &Actor, id: Uuid) -> Result<Started> {
        let schedule = self.schedule(actor, id).await?;
        let now = OffsetDateTime::now_utc();
        let mut permissions = schedule.permissions.clone();
        permissions.retain(|p| actor.permissions.names().contains(p));
        let acting = self.acting(schedule.user_id, Some(&permissions)).await?;
        let acting = acting.ok_or(CoreError::NotFound("schedule"))?;
        let key = format!("schedule:{id}:{}", Uuid::now_v7());
        let started = self.send_scheduled(&acting, &schedule, key).await?;
        self.note(&schedule, now, true, Ok(&started)).await?;
        Ok(started)
    }

    async fn send_scheduled(&self, actor: &Actor, s: &Schedule, key: String) -> Result<Started> {
        let new = Automatic {
            chat_id: s.chat_id,
            title: s.name.clone(),
            profile_id: s.profile_id,
            model_id: s.model_id,
            text: s.text.clone(),
            notice: None,
            answer: s.answer,
            trigger: "cron",
            key,
        };
        self.send_automatically(actor, new).await
    }

    /// Records what came of a time. An error is a state and a reason.
    async fn note(
        &self,
        schedule: &Schedule,
        due: OffsetDateTime,
        manual: bool,
        came: std::result::Result<&Started, (&str, String)>,
    ) -> Result<()> {
        let (state, reason) = match &came {
            Ok(_) => ("started", None),
            Err((state, reason)) => (*state, Some(reason.replace('\0', ""))),
        };
        let run = ScheduleRun {
            id: Uuid::now_v7(),
            schedule_id: schedule.id,
            user_id: schedule.user_id,
            due_at: due,
            state: state.into(),
            manual,
            reason,
            chat_id: came.as_ref().ok().map(|s| s.chat_id),
            run_id: came.as_ref().ok().and_then(|s| s.run_id),
            created_at: due,
        };
        let mut tx = begin_system(&self.0.pool).await?;
        store::add_run(&mut tx, &run).await?;
        if !manual {
            let after = OffsetDateTime::now_utc().max(due);
            let next = schedules::next(schedule, after);
            store::advance(&mut tx, schedule.id, due, next).await?;
        }
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// Runs until the server stops.
    pub(crate) async fn keep_schedules(&self) {
        loop {
            let wait = match self.run_due().await {
                Ok(wait) => wait,
                Err(error) => {
                    tracing::error!(%error, "could not run what is scheduled");
                    Duration::from_secs(30)
                }
            };
            tokio::select! {
                _ = self.0.schedules.notified() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// Runs what is due, and says when to look again.
    async fn run_due(&self) -> Result<Duration> {
        // The clock can jump, for example when the Mac wakes up, so never
        // sleep for long.
        const LONGEST: Duration = Duration::from_secs(30);
        let now = OffsetDateTime::now_utc();
        let mut tx = begin_system(&self.0.pool).await?;
        let due = store::due(&mut tx, now).await?;
        drop(tx);
        for schedule in due {
            if let Err(error) = self.run_one(&schedule, now).await {
                tracing::error!(%error, schedule_id = %schedule.id, "could not run a schedule");
            }
        }
        let mut tx = begin_system(&self.0.pool).await?;
        let next = store::next_due(&mut tx).await?;
        let wait = next.map(|n| n - OffsetDateTime::now_utc());
        // Those that are still due wait for something else.
        let wait = wait
            .and_then(|w| Duration::try_from(w).ok())
            .unwrap_or(LONGEST);
        Ok(wait.clamp(Duration::from_millis(100), LONGEST))
    }

    async fn run_one(&self, schedule: &Schedule, now: OffsetDateTime) -> Result<()> {
        let due = schedule.next_at.expect("selected by it");
        let skip = |reason: &str| Err(("skipped", reason.to_owned()));
        if now - due > LATE && schedule.missed == "skip" {
            return self
                .note(schedule, due, false, skip("Secret was not running"))
                .await;
        }
        if schedule.overlap != "allow" {
            let mut tx = begin_system(&self.0.pool).await?;
            let busy = store::is_busy(&mut tx, schedule.id).await?;
            drop(tx);
            match busy {
                true if schedule.overlap == "wait" => return Ok(()),
                true => {
                    let why = skip("the time before was not finished");
                    return self.note(schedule, due, false, why).await;
                }
                false => {}
            }
        }
        let actor = self.acting(schedule.user_id, Some(&schedule.permissions));
        let Some(actor) = actor.await? else {
            let why = skip("the user is suspended");
            return self.note(schedule, due, false, why).await;
        };
        // If Secret stops before this is noted, it is not sent again.
        let key = format!("schedule:{}:{}", schedule.id, due.unix_timestamp());
        match self.send_scheduled(&actor, schedule, key).await {
            Ok(started) => self.note(schedule, due, false, Ok(&started)).await,
            // Its chat is being used. Soon, then.
            Err(CoreError::Busy) if schedule.overlap == "wait" => Ok(()),
            Err(CoreError::Busy) => {
                self.note(schedule, due, false, skip("its chat was busy"))
                    .await
            }
            // The database may be back in a moment.
            Err(CoreError::Db(error)) => Err(error.into()),
            Err(error) => {
                let why = Err(("failed", error.to_string()));
                self.note(schedule, due, false, why).await
            }
        }
    }

    pub(crate) async fn clean_up_schedules(&self) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        store::clean_up(&mut tx, KEPT_RUNS).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// The next times of a pattern, to check it before saving.
    pub fn next_times(&self, schedule: &Schedule, count: usize) -> Vec<OffsetDateTime> {
        let Some(next) = schedule.next_at else {
            return Vec::new();
        };
        let mut times = vec![next];
        if let Some(cron) = &schedule.cron {
            let more = schedules::next_times(cron, &schedule.time_zone, next, count - 1);
            times.extend(more.unwrap_or_else(|_: ToolError| Vec::new()));
        }
        times
    }
}
