//! macOS's permission for Calendar and Reminders.
//!
//! macOS gives it to the program that is responsible for a process. For what
//! the assistant runs, that is Secret's background service. In a terminal it
//! would be the terminal, so asking happens in a short-lived service too.

use std::fmt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

use crate::service;

/// Reads the state without showing anything, or asks and waits for an answer.
const SCRIPT: &str = r#"
ObjC.import('EventKit');
function run(argv) {
    const status = (kind) => Number($.EKEventStore.authorizationStatusForEntityType(kind));
    if (argv[0] === 'ask') {
        const store = $.EKEventStore.alloc.init;
        const until = Date.now() + 120000;
        const wait = (kind) => {
            while (status(kind) === 0 && Date.now() < until) {
                $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.2));
            }
        };
        if (status(0) === 0) { store.requestFullAccessToEventsWithCompletion(() => {}); wait(0); }
        if (status(1) === 0) { store.requestFullAccessToRemindersWithCompletion(() => {}); wait(1); }
    }
    return JSON.stringify({ calendar: status(0), reminders: status(1) });
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    calendar: i64,
    reminders: i64,
}

fn word(status: i64) -> &'static str {
    match status {
        0 => "not asked yet",
        1 => "blocked by a policy of this Mac",
        2 => "denied; change it in System Settings, Privacy & Security",
        3 => "allowed",
        4 => "only adding is allowed; change it in System Settings, Privacy & Security",
        _ => "unknown",
    }
}

impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (calendar, reminders) = (word(self.calendar), word(self.reminders));
        write!(f, "Calendar: {calendar}. Reminders: {reminders}.")
    }
}

/// For the process that calls this, whoever is responsible for it.
pub fn direct(ask: bool) -> anyhow::Result<Access> {
    let output = Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", SCRIPT])
        .arg(if ask { "ask" } else { "look" })
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    serde_json::from_slice(&output.stdout).context("macOS gave an unexpected answer")
}

/// For what Secret's background service runs.
pub fn of_service(ask: bool) -> anyhow::Result<Access> {
    let mut args = vec!["mac-access", "--direct"];
    let mut limit = Duration::from_secs(15);
    if ask {
        args.push("--ask");
        limit = Duration::from_secs(150);
    }
    let started = Instant::now();
    let text = service::run_once("secret-harness.mac-access", &args, limit)?;
    serde_json::from_str(text.trim()).with_context(|| {
        format!(
            "no answer after {} seconds: {text}",
            started.elapsed().as_secs()
        )
    })
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn looking_at_the_permissions_works_and_asks_nothing() {
        let access = super::direct(false).unwrap();
        assert!(access.to_string().starts_with("Calendar: "));
        assert!((0..=4).contains(&access.calendar));
    }
}
