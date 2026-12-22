//! Messages that are sent to a chat at certain times.

use croner::Cron;
use croner::parser::{CronParser, FixedTimeRule, Seconds, Year};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use secret_db::schedules::{self as store, Schedule};
use secret_db::{DbError, PgPool, audit, begin};
use secret_settings::{Context, keys};
use secret_types::Actor;
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

const MAX_SCHEDULES: usize = 200;
const MAX_TEXT: usize = 20_000;

/// When something happens.
pub enum When {
    /// Five fields: minute, hour, day, month, and weekday.
    Cron(String),
    Once(OffsetDateTime),
}

pub struct NewSchedule {
    /// Replaces this one.
    pub id: Option<Uuid>,
    pub name: String,
    pub when: When,
    /// Such as `Europe/Berlin`.
    pub time_zone: String,
    pub text: String,
    pub answer: bool,
    pub profile_id: Option<Uuid>,
    pub model_id: Option<Uuid>,
    pub chat_id: Option<Uuid>,
    pub run_missed: bool,
    pub overlap: String,
    pub enabled: bool,
}

fn said(text: impl Into<String>) -> ToolError {
    ToolError::Said(text.into())
}

fn zone(name: &str) -> Result<TimeZone, ToolError> {
    TimeZone::get(name).map_err(|_| said(format!("{name:?} is no time zone, like Europe/Berlin")))
}

fn parse(cron: &str) -> Result<Cron, ToolError> {
    let parser = CronParser::builder()
        .seconds(Seconds::Disallowed)
        .year(Year::Disallowed)
        // Lists like 9,17 are times of the day too.
        .fixed_time_rule(FixedTimeRule::NoWildcard)
        .build();
    let parsed = parser.parse(cron);
    parsed.map_err(|e| said(format!("the cron pattern is not valid: {e}")))
}

/// The next times after `after`. Hours that a clock change skips or repeats
/// are handled as cron does.
pub fn next_times(
    cron: &str,
    time_zone: &str,
    after: OffsetDateTime,
    count: usize,
) -> Result<Vec<OffsetDateTime>, ToolError> {
    let zone = zone(time_zone)?;
    let after = Timestamp::from_second(after.unix_timestamp()).map_err(|e| said(e.to_string()))?;
    let times = parse(cron)?
        .iter_after(after.to_zoned_datetime(zone))
        .take(count)
        .filter_map(|t| OffsetDateTime::from_unix_timestamp(t.timestamp().as_second()).ok());
    Ok(times.collect())
}

/// When it is due next, if ever.
pub fn next(schedule: &Schedule, after: OffsetDateTime) -> Option<OffsetDateTime> {
    match &schedule.cron {
        Some(cron) => next_times(cron, &schedule.time_zone, after, 1).ok()?.pop(),
        None => schedule.at.filter(|at| *at > after),
    }
}

pub async fn save(pool: &PgPool, actor: &Actor, new: NewSchedule) -> Result<Schedule, ToolError> {
    let user_id = actor.user_id.expect("schedules belong to users");
    let name = new.name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || name.chars().count() > 200 || name.contains('\0') {
        return Err(said("name must be 1 to 200 characters"));
    }
    let text = new.text.replace('\0', "");
    if text.trim().is_empty() || text.chars().count() > MAX_TEXT {
        return Err(said(format!("text must be 1 to {MAX_TEXT} characters")));
    }
    if !["skip", "wait", "allow"].contains(&new.overlap.as_str()) {
        return Err(said("overlap must be skip, wait, or allow"));
    }
    if new.overlap == "allow" && new.chat_id.is_some() {
        return Err(said(
            "one chat cannot have two answers at a time, so overlap must be skip or wait",
        ));
    }
    zone(&new.time_zone)?;
    let now = OffsetDateTime::now_utc();
    let (cron, at, next_at) = match new.when {
        When::Cron(cron) => {
            let next = next_times(&cron, &new.time_zone, now, 1)?.pop();
            let next = next.ok_or_else(|| said("the cron pattern never comes true"))?;
            (Some(cron), None, next)
        }
        When::Once(at) if at <= now && new.enabled => {
            return Err(said("that time has passed"));
        }
        When::Once(at) => (None, Some(at), at),
    };
    let mut tx = begin(pool, actor).await?;
    let all = store::list(&mut tx, user_id).await?;
    match new.id {
        Some(id) if !all.iter().any(|s| s.id == id) => {
            return Err(said("there is no such schedule"));
        }
        None if all.len() >= MAX_SCHEDULES => {
            return Err(said("there are too many schedules; delete some first"));
        }
        _ => {}
    }
    if let Some(id) = new.chat_id {
        let chat = secret_db::chats::get(&mut tx, user_id, id).await?;
        let chat = chat.ok_or_else(|| said("there is no such chat"))?;
        if chat.profile_id != new.profile_id {
            return Err(said("the chat belongs to another profile"));
        }
    }
    let schedule = Schedule {
        id: new.id.unwrap_or_else(Uuid::now_v7),
        user_id,
        profile_id: new.profile_id,
        name,
        cron,
        at,
        time_zone: new.time_zone,
        text,
        answer: new.answer,
        model_id: new.model_id,
        chat_id: new.chat_id,
        missed: if new.run_missed { "run" } else { "skip" }.into(),
        overlap: new.overlap,
        enabled: new.enabled,
        permissions: actor.permissions.names(),
        next_at: new.enabled.then_some(next_at),
        created_at: now,
        updated_at: now,
    };
    let saved = store::save(&mut tx, &schedule).await?;
    let detail = json!({ "name": saved.name, "cron": saved.cron, "answer": saved.answer });
    audit::record(
        &mut tx,
        actor,
        "schedule.save",
        &saved.id.to_string(),
        detail,
    )
    .await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(saved)
}

pub async fn delete(pool: &PgPool, actor: &Actor, id: Uuid) -> Result<(), ToolError> {
    let user_id = actor.user_id.expect("schedules belong to users");
    let mut tx = begin(pool, actor).await?;
    if !store::delete(&mut tx, user_id, id).await? {
        return Err(said("There is no such schedule."));
    }
    audit::record(
        &mut tx,
        actor,
        "schedule.delete",
        &id.to_string(),
        json!({}),
    )
    .await?;
    Ok(tx.commit().await.map_err(DbError::from)?)
}

pub(crate) fn tools() -> Vec<Tool> {
    fn asks(reason: &'static str) -> Check {
        Check {
            default: Policy::Ask,
            always_ask: false,
            reason: reason.into(),
        }
    }
    let tool = |name, description, properties, required, check, run| Tool {
        name,
        description,
        properties,
        required,
        uses_memory: false,
        runs_code: false,
        check,
        run,
    };
    vec![
        tool(
            "list_schedules",
            "List the user's scheduled messages, and what time it is for them now.",
            json!({}),
            &[],
            Check::free,
            |ctx, args| Box::pin(list(ctx, args)),
        ),
        tool(
            "save_schedule",
            "Send a message to a chat at certain times, for reminders and regular tasks. With answer, you carry it out then, without this conversation at hand, so write it as a complete instruction. Give cron or at.",
            json!({
                "id": { "type": "string", "format": "uuid", "description": "To replace one." },
                "name": { "type": "string", "minLength": 1, "maxLength": 200 },
                "text": { "type": "string", "minLength": 1, "maxLength": MAX_TEXT },
                "cron": { "type": "string", "maxLength": 200, "description": "Minute, hour, day of month, month, and weekday, like 0 9 * * MON-FRI." },
                "at": { "type": "string", "description": "Once, like 2027-01-31T09:00:00+01:00." },
                "time_zone": { "type": "string", "maxLength": 100, "description": "For cron. The user's own if left out." },
                "answer": { "type": "boolean", "description": "False for a mere reminder. True if left out." },
                "in_this_chat": { "type": "boolean", "description": "Go on here each time, instead of in a new chat." },
            }),
            &["name", "text"],
            |_, _| asks("This lets the assistant act later, by itself."),
            |ctx, args| Box::pin(save_tool(ctx, args)),
        ),
        tool(
            "delete_schedule",
            "Delete a scheduled message.",
            json!({ "id": { "type": "string", "format": "uuid" } }),
            &["id"],
            |_, _| asks("This deletes one of your schedules."),
            |ctx, args| Box::pin(delete_tool(ctx, args)),
        ),
    ]
}

/// The user's time zone. The server's own if none is set.
pub async fn users_zone(ctx: &ToolContext) -> Result<String, ToolError> {
    let context = Context {
        user: ctx.actor.user_id,
        profile: ctx.profile_id,
        chat: None,
    };
    let set = ctx
        .settings
        .get(&ctx.actor, &context, keys::TIME_ZONE)
        .await;
    let set = set.map_err(|e| ToolError::Internal(e.to_string()))?;
    Ok(secret_settings::time_zone_name(&set.value))
}

fn describe(s: &Schedule) -> String {
    let show = |t: OffsetDateTime| {
        let time = Timestamp::from_second(t.unix_timestamp()).ok()?;
        let zone = TimeZone::get(&s.time_zone).ok()?;
        Some(
            time.to_zoned_datetime(zone)
                .strftime("%Y-%m-%d %H:%M %Z")
                .to_string(),
        )
    };
    json!({
        "id": s.id, "name": s.name, "cron": s.cron, "time_zone": s.time_zone, "enabled": s.enabled,
        "next": s.next_at.and_then(show), "answer": s.answer, "chat_id": s.chat_id, "text": s.text,
    })
    .to_string()
}

async fn list(ctx: &ToolContext, _: Value) -> Result<String, ToolError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let mut all = store::list(&mut tx, user_id).await?;
    // As with everything else, other jobs are none of this one's business.
    all.retain(|s| s.profile_id == ctx.profile_id || (s.profile_id.is_none() && ctx.space.global));
    let name = users_zone(ctx).await?;
    let now = Timestamp::now().to_zoned_datetime(zone(&name)?);
    let mut lines = vec![format!(
        "It is {} ({name}).",
        now.strftime("%A, %Y-%m-%d %H:%M %:z")
    )];
    lines.extend(all.iter().map(describe));
    Ok(lines.join("\n"))
}

async fn save_tool(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Option<Uuid>,
        name: String,
        text: String,
        cron: Option<String>,
        at: Option<String>,
        time_zone: Option<String>,
        answer: Option<bool>,
        #[serde(default)]
        in_this_chat: bool,
    }
    let args: Args = arguments(args)?;
    let when = match (args.cron, args.at) {
        (Some(cron), None) => When::Cron(cron),
        (None, Some(at)) => {
            let at = OffsetDateTime::parse(&at, &Rfc3339);
            When::Once(at.map_err(|_| said("at must be like 2027-01-31T09:00:00+01:00."))?)
        }
        _ => return Err(said("Give either cron or at.")),
    };
    let time_zone = match args.time_zone {
        Some(name) => name,
        None => users_zone(ctx).await?,
    };
    let new = NewSchedule {
        id: args.id,
        name: args.name,
        when,
        time_zone,
        text: args.text,
        answer: args.answer.unwrap_or(true),
        profile_id: ctx.profile_id,
        model_id: None,
        chat_id: ctx.chat_id.filter(|_| args.in_this_chat),
        run_missed: true,
        overlap: "skip".into(),
        enabled: true,
    };
    let saved = save(&ctx.pool, &ctx.actor, new).await?;
    Ok(format!("Saved: {}", describe(&saved)))
}

async fn delete_tool(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Uuid,
    }
    let args: Args = arguments(args)?;
    delete(&ctx.pool, &ctx.actor, args.id).await?;
    Ok("Deleted.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn times_follow_the_clock_on_the_wall() {
        let next = |cron, after| next_times(cron, "Europe/Berlin", after, 2).ok().unwrap();
        // Clocks go forward on 2027-03-28.
        let days = next("0 9 * * *", datetime!(2027-03-27 09:00 UTC));
        assert_eq!(
            days,
            [
                datetime!(2027-03-28 07:00 UTC),
                datetime!(2027-03-29 07:00 UTC)
            ]
        );
        // 02:30 does not exist that day, and must not be lost.
        let gap = next("30 2 * * *", datetime!(2027-03-27 12:00 UTC));
        assert_eq!(gap[0], datetime!(2027-03-28 01:00 UTC));
        // 02:30 comes twice on 2027-10-31, and must not run twice.
        let twice = next("30 2 * * *", datetime!(2027-10-30 12:00 UTC));
        assert_eq!(
            twice,
            [
                datetime!(2027-10-31 00:30 UTC),
                datetime!(2027-11-01 01:30 UTC)
            ]
        );
        assert!(next_times("* * * * * *", "UTC", datetime!(2027-01-01 00:00 UTC), 1).is_err());
        assert!(next_times("0 9 * * *", "Mars", datetime!(2027-01-01 00:00 UTC), 1).is_err());
        assert!(
            next_times("0 0 30 2 *", "UTC", datetime!(2027-01-01 00:00 UTC), 1)
                .ok()
                .unwrap()
                .is_empty()
        );
    }
}
