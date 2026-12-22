//! Telling users about things on their devices.

use std::time::Duration;

use secret_db::notifications::{self as store, Device, New, Notification};
use secret_db::{DbError, PgPool, audit, begin, begin_system, chats, runs};
use secret_push::{Config, Push, PushError};
use secret_settings::{Context, SettingsService, keys};
use secret_types::Actor;
use secret_vault::Vault;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::context::first_chars;
use crate::engine::Engine;
use crate::{CoreError, Result};

const KEY: &str = "apns.key";
const MAX_DEVICES: usize = 20;
/// Over about four hours.
const ATTEMPTS: i32 = 8;
/// Later than this, nobody wants to hear about it.
const STALE: time::Duration = time::Duration::hours(24);

/// What can be told, the setting for it, and what is said about it if its
/// content is hidden.
const EVENTS: [(&str, &str, &str); 8] = [
    (
        "response_finished",
        keys::NOTIFY_RESPONSE,
        "An answer is ready.",
    ),
    (
        "waiting",
        keys::NOTIFY_WAITING,
        "A chat waits for your answer.",
    ),
    (
        "job_finished",
        keys::NOTIFY_JOB,
        "A background job has ended.",
    ),
    (
        "schedule_finished",
        keys::NOTIFY_SCHEDULE,
        "A scheduled chat has finished.",
    ),
    (
        "webhook_finished",
        keys::NOTIFY_WEBHOOK,
        "A webhook's chat has finished.",
    ),
    (
        "sign_up",
        keys::NOTIFY_SIGN_UP,
        "Someone waits to be let in.",
    ),
    (
        "backup_failed",
        keys::NOTIFY_BACKUP,
        "A backup could not be made.",
    ),
    (
        "assistant",
        keys::NOTIFY_ASSISTANT,
        "The assistant has a message for you.",
    ),
];

/// How push notifications are set up.
#[derive(Debug, Clone)]
pub struct PushStatus {
    pub key_saved_at: Option<OffsetDateTime>,
    /// What is still missing.
    pub missing: Vec<&'static str>,
}

/// Stores the key that signs notifications, or removes it. Also for the
/// command line, without a server.
pub async fn set_push_key(
    pool: &PgPool,
    vault: &Vault,
    actor: &Actor,
    pem: Option<&str>,
) -> Result<()> {
    if pem.is_some_and(|p| !secret_push::is_key(p)) {
        let why = "this is not a push notification key; use the .p8 file from Apple as it is";
        return Err(CoreError::Invalid(why.into()));
    }
    let sealed = pem.map(|p| vault.seal(KEY, p.trim()));
    // Written down first: only an actor may write to the log.
    let mut tx = begin(pool, actor).await?;
    let what = if pem.is_some() {
        "push.key.set"
    } else {
        "push.key.remove"
    };
    audit::record(&mut tx, actor, what, KEY, json!({})).await?;
    tx.commit().await.map_err(DbError::from)?;
    let mut tx = begin_system(pool).await?;
    store::set_server_secret(&mut tx, KEY, sealed.as_deref()).await?;
    Ok(tx.commit().await.map_err(DbError::from)?)
}

pub async fn push_status(pool: &PgPool, settings: &SettingsService) -> Result<PushStatus> {
    let mut tx = begin_system(pool).await?;
    let key = store::server_secret(&mut tx, KEY).await?;
    drop(tx);
    let mut missing = Vec::new();
    if key.is_none() {
        missing.push("the key");
    }
    for name in [keys::APNS_KEY_ID, keys::APNS_TEAM_ID, keys::APNS_TOPIC] {
        if settings.system(name).await? == json!("") {
            missing.push(name);
        }
    }
    let key_saved_at = key.map(|(_, at)| at);
    Ok(PushStatus {
        key_saved_at,
        missing,
    })
}

/// For a run that has ended, if anyone is to be told.
pub(crate) fn about_run(trigger: &str, state: &str) -> Option<&'static str> {
    if !["complete", "failed", "interrupted"].contains(&state) {
        return None;
    }
    match trigger {
        "user" => Some("response_finished"),
        "cron" => Some("schedule_finished"),
        "webhook" => Some("webhook_finished"),
        // Its command was told about when it ended.
        _ => None,
    }
}

fn hidden(event: &str) -> &'static str {
    let found = EVENTS.iter().find(|(name, ..)| *name == event);
    found.map_or("Something happened.", |(_, _, text)| text)
}

/// One line without control characters.
fn line(text: &str, most: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let text: String = words
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    match first_chars(&text, most) {
        cut if cut.len() < text.len() => format!("{cut}…"),
        all => all.to_owned(),
    }
}

impl Engine {
    pub fn apns(&self) -> &secret_push::Apns {
        &self.0.apns
    }

    /// Once a day at most for each event.
    pub async fn tell_admins(&self, event: &str, title: &str, body: &str) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        store::add_for_admins(&mut tx, event, title, &line(body, 500)).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    pub async fn devices(&self, actor: &Actor) -> Result<Vec<Device>> {
        let user_id = actor.user_id.expect("devices belong to users");
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::devices(&mut tx, user_id).await?)
    }

    /// Adds a device. It goes when its session ends.
    pub async fn save_device(
        &self,
        actor: &Actor,
        session_id: Option<Uuid>,
        token: &str,
        sandbox: bool,
        name: &str,
    ) -> Result<Device> {
        let invalid = |why: &str| Err(CoreError::Invalid(why.into()));
        let token = token.to_ascii_lowercase();
        // Apple does not promise a length.
        if !(32..=400).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return invalid("token must be the device token in hexadecimal");
        }
        let name = line(name, 100);
        if name.is_empty() {
            return invalid("name must not be empty");
        }
        let devices = self.devices(actor).await?;
        if devices.len() >= MAX_DEVICES && !devices.iter().any(|d| d.token == token) {
            return invalid("you have 20 devices already; remove one first");
        }
        let user_id = actor.user_id.expect("devices belong to users");
        let mut tx = begin_system(&self.0.pool).await?;
        let saved = store::save_device(&mut tx, user_id, session_id, &token, sandbox, &name);
        let saved = saved.await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok(saved)
    }

    pub async fn delete_device(&self, actor: &Actor, id: Uuid) -> Result<()> {
        let user_id = actor.user_id.expect("devices belong to users");
        let mut tx = begin(&self.0.pool, actor).await?;
        if !store::delete_device(&mut tx, user_id, id).await? {
            return Err(CoreError::NotFound("device"));
        }
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// Sends something to a device right now, whatever the settings say.
    pub async fn test_device(&self, actor: &Actor, id: Uuid) -> Result<()> {
        let devices = self.devices(actor).await?;
        let device = devices.iter().find(|d| d.id == id);
        let device = device.ok_or(CoreError::NotFound("device"))?;
        let Some(config) = self.push_config().await? else {
            let why = "push notifications are not set up on this server";
            return Err(CoreError::Invalid(why.into()));
        };
        let push = Push {
            id: Uuid::new_v4(),
            title: "Secret".into(),
            body: "Notifications work.".into(),
            thread: None,
            category: "test".into(),
            quiet: false,
            data: json!({ "event": "test" }),
        };
        let sent = self
            .0
            .apns
            .send(&config, &device.token, device.sandbox, &push);
        sent.await.map_err(|e| CoreError::Push(e.to_string()))
    }

    pub async fn notifications(
        &self,
        actor: &Actor,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Notification>> {
        let user_id = actor.user_id.expect("notifications belong to users");
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::list(&mut tx, user_id, before, limit).await?)
    }

    pub async fn set_push_key(&self, actor: &Actor, pem: Option<&str>) -> Result<()> {
        set_push_key(&self.0.pool, self.0.models.vault(), actor, pem).await
    }

    pub async fn push_status(&self) -> Result<PushStatus> {
        push_status(&self.0.pool, &self.0.settings).await
    }

    /// `None` if it is not set up.
    async fn push_config(&self) -> Result<Option<Config>> {
        let mut tx = begin_system(&self.0.pool).await?;
        let sealed = store::server_secret(&mut tx, KEY).await?;
        drop(tx);
        let Some((sealed, _)) = sealed else {
            return Ok(None);
        };
        let key = match self.0.models.vault().unseal(KEY, &sealed) {
            Ok(key) => key.to_string(),
            Err(error) => {
                tracing::error!(%error, "the push notification key cannot be read");
                return Ok(None);
            }
        };
        let text = async |name| {
            let value = self.0.settings.system(name).await?;
            Ok::<_, CoreError>(value.as_str().unwrap_or_default().to_owned())
        };
        let config = Config {
            key_id: text(keys::APNS_KEY_ID).await?,
            team_id: text(keys::APNS_TEAM_ID).await?,
            topic: text(keys::APNS_TOPIC).await?,
            key,
        };
        let set = [&config.key_id, &config.team_id, &config.topic];
        Ok(set.iter().all(|s| !s.is_empty()).then_some(config))
    }

    /// Runs until the server stops.
    pub(crate) async fn keep_notifying(&self) {
        loop {
            if let Err(error) = self.notify_all().await {
                tracing::error!(%error, "could not send notifications");
            }
            // Many things add to them, also outside the engine.
            tokio::select! {
                _ = self.0.notifications.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            }
        }
    }

    async fn notify_all(&self) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        store::add_sign_ups(&mut tx).await?;
        let due = store::due(&mut tx).await?;
        tx.commit().await.map_err(DbError::from)?;
        if due.is_empty() {
            return Ok(());
        }
        let config = self.push_config().await?;
        for mut n in due {
            let wait = self.notify(config.as_ref(), &mut n).await?;
            let mut tx = begin_system(&self.0.pool).await?;
            store::set_state(&mut tx, &n, wait).await?;
            tx.commit().await.map_err(DbError::from)?;
        }
        Ok(())
    }

    /// Whether this is still worth telling, whether quietly, and with what
    /// content.
    async fn wanted(&self, n: &Notification) -> Result<Option<(bool, bool)>> {
        if OffsetDateTime::now_utc() - n.created_at > STALE {
            return Ok(None);
        }
        let Some(actor) = self.acting(n.user_id, None).await? else {
            return Ok(None);
        };
        let mut context = Context {
            user: Some(n.user_id),
            profile: None,
            chat: None,
        };
        let mut tx = begin(&self.0.pool, &actor).await?;
        if let Some(id) = n.chat_id {
            let chat = chats::get(&mut tx, n.user_id, id).await?;
            context.profile = chat.and_then(|c| c.profile_id);
        }
        if n.event == "waiting"
            && let Some(id) = n.run_id
            && runs::get(&mut tx, id)
                .await?
                .is_none_or(|r| r.state != "waiting")
        {
            return Ok(None); // It was answered in the meantime.
        }
        drop(tx);
        let get = async |key| {
            self.0
                .settings
                .get(&actor, &context, key)
                .await
                .map(|v| v.value)
        };
        let setting = EVENTS.iter().find(|(name, ..)| *name == n.event);
        if let Some((_, setting, _)) = setting
            && get(setting).await? != json!(true)
        {
            return Ok(None);
        }
        let zone = self.time_zone(&actor, context.profile).await?;
        let hours = get(keys::QUIET_HOURS).await?;
        let quiet = secret_settings::is_quiet(&hours, &zone, OffsetDateTime::now_utc());
        Ok(Some((
            quiet,
            get(keys::NOTIFY_CONTENT).await? == json!(true),
        )))
    }

    /// Returns how long to wait before the next attempt, if it is `pending`.
    async fn notify(&self, config: Option<&Config>, n: &mut Notification) -> Result<i64> {
        n.state = "unsent".into();
        n.error = None;
        let Some(config) = config else { return Ok(0) };
        let Some((quiet, content)) = self.wanted(n).await? else {
            return Ok(0);
        };
        let mut tx = begin_system(&self.0.pool).await?;
        let devices = store::devices(&mut tx, n.user_id).await?;
        drop(tx);
        let (title, body) = match content {
            true => (line(&n.title, 80), line(&n.body, 250)),
            false => ("Secret".into(), hidden(&n.event).into()),
        };
        let push = Push {
            id: n.id,
            title,
            body,
            thread: n.chat_id.map(|id| id.to_string()),
            category: n.event.clone(),
            quiet,
            data: store::data(n),
        };
        let mut later = false;
        for device in &devices {
            if n.sent_to.contains(&device.id) {
                continue;
            }
            let sent = self
                .0
                .apns
                .send(config, &device.token, device.sandbox, &push);
            match sent.await {
                Ok(()) => n.sent_to.push(device.id),
                Err(error) => {
                    tracing::warn!(%error, device_id = %device.id, "a notification was not sent");
                    n.error = Some(error.to_string());
                    match error {
                        PushError::Gone(_) => {
                            let mut tx = begin_system(&self.0.pool).await?;
                            store::delete_device(&mut tx, n.user_id, device.id).await?;
                            tx.commit().await.map_err(DbError::from)?;
                        }
                        PushError::Later(_) => later = true,
                        PushError::Refused(_) => {}
                    }
                }
            }
        }
        n.attempts += 1;
        let state = match (later && n.attempts < ATTEMPTS, n.sent_to.is_empty()) {
            (true, _) => "pending",
            (false, false) => "sent",
            (false, true) if n.error.is_some() => "failed",
            (false, true) => "unsent",
        };
        n.state = state.into();
        // From a minute to about two hours.
        Ok(60 << (n.attempts - 1).clamp(0, 7))
    }

    pub(crate) async fn clean_up_notifications(&self) -> Result<()> {
        let mut tx = begin_system(&self.0.pool).await?;
        store::clean_up(&mut tx).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }
}

/// Along with the end of a run.
pub(crate) async fn add_run(
    tx: &mut secret_db::Transaction<'_, secret_db::Postgres>,
    run: &runs::Run,
    state: &str,
    answer: &str,
    error: Option<&str>,
) -> Result<()> {
    let Some(event) = about_run(&run.trigger, state) else {
        return Ok(());
    };
    let body = match state {
        "complete" => line(answer, 500),
        "failed" => format!("Failed: {}", line(error.unwrap_or("unknown reason"), 500)),
        _ => "Interrupted, because Secret stopped.".into(),
    };
    let new = New {
        user_id: run.user_id,
        key: &format!("run:{}", run.id),
        event,
        title: None,
        body: &body,
        chat_id: Some(run.chat_id),
        run_id: Some(run.id),
    };
    Ok(store::add(tx, &new).await?)
}
