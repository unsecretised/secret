//! What the tools for Calendar and Reminders share. Both apps are reached
//! through macOS's EventKit, with a fixed script for each.

use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use secret_settings::{Context, keys};
use serde_json::{Value, json};

use crate::commands::internal;
use crate::programs::{self, Programs};
use crate::{ToolContext, ToolError};

pub const PROGRAM: &str = "osascript";

/// An app of this Mac, and the script that uses its data.
pub(crate) struct App {
    pub name: &'static str,
    /// What System Settings calls it.
    pub pane: &'static str,
    pub script: &'static str,
}

pub(crate) fn said(text: impl Into<String>) -> ToolError {
    ToolError::Said(text.into())
}

/// What the script answers, if macOS lets it.
pub(crate) async fn ask(
    programs: &Programs,
    app: &App,
    request: &Value,
) -> Result<Value, ToolError> {
    let mut command = programs.command(PROGRAM)?;
    command.args(["-l", "JavaScript", "-e", app.script]);
    let result = programs::run(command, &request.to_string(), 60).await?;
    let out = result.or_complain("macOS")?;
    let answer: Value = serde_json::from_str(&out).map_err(internal)?;
    let name = app.name;
    let problem = match answer["status"].as_i64() {
        Some(3) => match answer["error"].as_str() {
            Some(error) => error.to_owned(),
            None => return Ok(answer),
        },
        Some(0) => format!(
            "macOS has not been asked for access to {name} yet. The user has to run `secret mac-access --ask` on this Mac."
        ),
        Some(1) => format!("A policy of this Mac blocks access to {name}."),
        _ => format!(
            "macOS does not allow full access to {name}. The user has to change it in System Settings, Privacy & Security, {}.",
            app.pane
        ),
    };
    Err(said(problem))
}

/// Why the app cannot be used, if so. Asks the user nothing.
pub(crate) async fn problem(programs: &Programs, app: &App) -> Option<String> {
    if programs.find(PROGRAM).is_none() {
        return Some("only on a Mac".into());
    }
    match ask(programs, app, &json!({ "action": "status" })).await {
        Ok(_) => None,
        Err(ToolError::Said(why) | ToolError::Internal(why)) => Some(why),
    }
}

pub(crate) async fn zone(ctx: &ToolContext) -> Result<(String, TimeZone), ToolError> {
    let context = Context {
        user: ctx.actor.user_id,
        profile: ctx.profile_id,
        chat: ctx.chat_id,
    };
    let set = ctx.settings.get(&ctx.actor, &context, keys::TIME_ZONE);
    let name = secret_settings::time_zone_name(&set.await.map_err(internal)?.value);
    let zone = TimeZone::get(&name).map_err(internal)?;
    Ok((name, zone))
}

/// A day, or a time in seconds, as the script wants it.
pub(crate) fn moment(name: &str, text: &str, zone: &TimeZone) -> Result<Value, ToolError> {
    let text = text.trim();
    if text.len() == 10
        && let Ok(day) = text.parse::<Date>()
    {
        return Ok(json!(day.to_string()));
    }
    if let Ok(at) = text.parse::<Timestamp>() {
        return Ok(json!(at.as_second()));
    }
    let local = text.parse::<DateTime>().ok();
    let at = local.and_then(|t| zone.to_timestamp(t).ok());
    at.map(|at| json!(at.as_second())).ok_or_else(|| {
        said(format!(
            "{name} must be like 2026-12-24T18:30, or 2026-12-24 for whole days"
        ))
    })
}

/// The same for the edge of a time to read. A last day is read to its end.
pub(crate) fn edge(name: &str, text: &str, zone: &TimeZone, last: bool) -> Result<i64, ToolError> {
    let moment = moment(name, text, zone)?;
    let Some(day) = moment.as_str() else {
        return moment
            .as_i64()
            .ok_or_else(|| internal("a time is a number"));
    };
    let day: Date = day.parse().map_err(internal)?;
    let day = day.checked_add(i64::from(last).days()).map_err(internal)?;
    let start = day.to_zoned_datetime(zone.clone()).map_err(internal)?;
    Ok(start.timestamp().as_second())
}

/// Writes times for people, in their time zone.
pub(crate) fn readable(item: &mut Value, names: &[&str], zone: &TimeZone) {
    for name in names {
        let at = item[*name].as_f64();
        if let Some(at) = at.and_then(|at| Timestamp::from_second(at.floor() as i64).ok()) {
            let at = at.to_zoned_datetime(zone.clone());
            item[*name] = json!(at.strftime("%Y-%m-%dT%H:%M%:z").to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_in_the_time_zone_of_the_user() {
        let zone = TimeZone::get("Europe/Berlin").unwrap();
        let moment = |text: &str| moment("starts", text, &zone).ok();
        assert_eq!(moment("2026-12-24"), Some(json!("2026-12-24")));
        let evening = json!(1_798_133_400);
        for same in [
            "2026-12-24T18:30",
            "2026-12-24 18:30:00",
            "2026-12-24T18:30+01:00",
            "2026-12-24T17:30:00Z",
        ] {
            assert_eq!(moment(same), Some(evening.clone()), "{same}");
        }
        for bad in ["", "tomorrow", "2026-02-30", "18:30"] {
            assert_eq!(moment(bad), None, "{bad}");
        }
        let mut event = json!({ "starts": 1_798_133_400.0, "ends": "2026-12-24" });
        readable(&mut event, &["starts", "ends"], &zone);
        let expected = json!({ "starts": "2026-12-24T18:30+01:00", "ends": "2026-12-24" });
        assert_eq!(event, expected);
        // The clocks change on this day.
        let edge = |last| edge("to", "2026-10-25", &zone, last).ok().unwrap();
        assert_eq!(edge(true) - edge(false), 25 * 3600);
    }
}
