//! Programs of others, played by small scripts. The real ones, and the real
//! tunnel of this machine, are never used here.

use std::os::unix::fs::PermissionsExt;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::execution::{call, yes};
use super::*;

const TANGLED: &str = r#"#!/usr/bin/python3
import http.server, json, os, sys
a, home = sys.argv[1:], os.environ["HOME"]
state = home + "/.local/state/tangled"
if a[:2] == ["auth", "login"]:
    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200); self.end_headers()
            self.server.good = "code=right" in self.path
        def log_message(self, *a): pass
    s = http.server.HTTPServer(("127.0.0.1", 0), H)
    print("Open this link:\n\n  https://pds.example/authorize?port=%d" % s.server_port, flush=True)
    s.handle_request()
    if not s.good: sys.exit("Error: refused")
    os.makedirs(state); open(state + "/session", "w").write(a[-1])
elif a[:2] == ["auth", "logout"]: pass
elif "list" in a:
    print(json.dumps([{"state": "open", "author": {"handle": "eve"}, "uri": "at://x/y/7",
        "value": {"title": {"text": "Broken"}, "createdAt": "now", "tangledLabels": [{"key": "bug"}]}}]))
elif not os.path.exists(state): sys.exit("Error: Not logged in")
else: print(json.dumps([open(state + "/session").read(), a, sys.stdin.read()]))
"#;

const CLAUDE: &str = r#"#!/bin/sh
if [ "$1" = auth ]; then echo '{"loggedIn": true}'; exit; fi
echo "calls: ${SECRET_CALLS:-none}; arguments: $*"
cat; pwd; touch made
"#;

const CLOUDFLARED: &str = r#"#!/bin/sh
echo "$@" >> "$(dirname "$0")/log"
if [ "$2" = route ]; then [ "$5" != taken.example.com ] || { echo "record exists" >&2; exit 1; }; exit; fi
! grep -q broken "$3" || { echo "bad rule" >&2; exit 1; }
"#;

const LAUNCHCTL: &str = r#"#!/bin/sh
echo "launchctl $@" >> "$(dirname "$0")/log"
"#;

/// Has one event, and otherwise repeats what it was asked.
const CALENDAR: &str = r#"#!/usr/bin/python3
import json, os, sys
if os.path.exists(os.path.dirname(sys.argv[0]) + "/denied"): print('{"status": 2}'); sys.exit()
asked = json.load(sys.stdin)
event = {"id": "e1", "title": "Dentist", "starts": 1798133400, "ends": 1798137000, "notes": json.dumps(asked)}
print(json.dumps({"status": 3, "event": event, "events": [event], "more": 2,
    "calendars": [{"id": "c1", "name": "Home"}]}))
"#;

/// The same for reminders.
const REMINDERS: &str = r#"#!/usr/bin/python3
import json, os, sys
if os.path.exists(os.path.dirname(sys.argv[0]) + "/denied"): print('{"status": 2}'); sys.exit()
asked = json.load(sys.stdin)
reminder = {"id": "r1", "title": "Buy milk", "due": 1798133400, "notes": json.dumps(asked)}
print(json.dumps({"status": 3, "reminder": reminder, "reminders": [reminder], "more": 2,
    "lists": [{"id": "l1", "name": "Groceries"}]}))
"#;

const CONFIG: &str = "tunnel: abc\ncredentials-file: /x.json\n\ningress:\n  - hostname: a.example.com\n    service: http://localhost:1\n  - service: http_status:404\n";

impl World {
    async fn program(&self, name: &str, text: &str) {
        let folder = self.data.path().join("programs");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// Asks, approves, and returns what the tool said.
    async fn approved(&self, tool: &str, arguments: Value) -> String {
        let run = self.ask(&self.ann, &call(tool, arguments)).await;
        self.reaches(&self.ann, &run, "waiting").await;
        let asked = self.engine.approvals(&self.ann).await.unwrap().remove(0);
        self.engine
            .decide(&self.ann, asked.id, yes())
            .await
            .unwrap();
        self.follow(&self.ann, &run).await;
        last_body(&self.detail(&self.ann, &run).await)
    }

    async fn integration(&self, actor: &Actor, name: &str) -> (bool, Option<bool>, String) {
        let all = self.engine.integrations(actor).await.unwrap();
        let one = all.into_iter().find(|i| i.name == name).unwrap();
        (one.available, one.connected, one.detail)
    }
}

#[tokio::test]
async fn tangled_uses_the_account_each_user_has_signed_in_to() {
    let w = World::new(&["caller"], Some(4)).await;
    w.program("tangled", TANGLED).await;
    let bob = &w.bob;
    let list = call("tangled_issues", json!({ "repo": "a/b" }));
    let listed = w.result(bob, &list).await;
    assert!(
        listed.contains("Broken") && listed.contains(r#""issue":"7""#),
        "{listed}"
    );
    w.allow(bob, "change_tangled_issue").await;
    let comment = json!({ "repo": "a/b", "action": "comment", "issue": 7, "body": "--web $(id)" });
    let comment = call("change_tangled_issue", comment);
    assert!(w.result(bob, &comment).await.contains("Not logged in"));

    let port = |link: &str| link.rsplit('=').next().unwrap().to_owned();
    let engine = &w.engine;
    assert!(engine.begin_tangled_sign_in(bob, "--help").await.is_err());
    let link = engine
        .begin_tangled_sign_in(bob, "bob.example")
        .await
        .unwrap();
    // Only to the program that waits, and only by who began.
    let own = format!("http://127.0.0.1:{}/?code=right", port(&link));
    let mock = w
        .mock
        .url
        .rsplit(':')
        .next()
        .unwrap()
        .split('/')
        .next()
        .unwrap();
    for bad in [
        format!("http://127.0.0.1:{mock}/?code=right"),
        own.replace("127.0.0.1", "example.com"),
        "x".into(),
    ] {
        assert!(
            engine.finish_tangled_sign_in(bob, &bad).await.is_err(),
            "{bad}"
        );
    }
    assert!(engine.finish_tangled_sign_in(&w.ann, &own).await.is_err());
    engine.finish_tangled_sign_in(bob, &own).await.unwrap();
    assert_eq!(w.integration(bob, "tangled").await.1, Some(true));
    assert_eq!(w.integration(&w.ann, "tangled").await.1, Some(false));

    // What the model writes stays text.
    let said = w.result(bob, &comment).await;
    assert!(said.contains(r#"["bob.example", ["--repo=a/b", "comment", "create", "--body=-", "7"], "--web $(id)"]"#), "{said}");
    for bad in [
        json!({ "action": "comment", "body": "x" }),
        json!({ "action": "close", "issue": 7, "body": "x" }),
        json!({ "action": "label", "issue": 7, "add": ["-x"] }),
    ] {
        let mut bad = bad;
        bad["repo"] = json!("a/b");
        let said = w.result(bob, &call("change_tangled_issue", bad)).await;
        assert!(!said.contains("Done."), "{said}");
    }

    // A refused sign-in leaves the old one.
    let link = engine
        .begin_tangled_sign_in(bob, "other.example")
        .await
        .unwrap();
    let wrong = format!("http://127.0.0.1:{}/?code=wrong", port(&link));
    let error = engine
        .finish_tangled_sign_in(bob, &wrong)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("refused"), "{error}");
    assert!(w.result(bob, &comment).await.contains("bob.example"));
    engine.disconnect_tangled(bob).await.unwrap();
    assert!(engine.disconnect_tangled(bob).await.is_err());
    assert!(w.result(bob, &comment).await.contains("Not logged in"));
}

#[tokio::test]
async fn claude_code_works_in_a_folder_of_its_own() {
    let w = World::new(&["caller"], Some(4)).await;
    w.program("claude", CLAUDE).await;
    let started = w
        .approved("claude_code", json!({ "task": "build it" }))
        .await;
    let session = started.split(r#""session":""#).nth(1).unwrap()[..36].to_owned();
    let output = async |count: usize| {
        wait(async || {
            let all = w
                .engine
                .commands()
                .list(&w.ann, None, Some(false), None, 10)
                .await;
            all.unwrap().len() == count
        })
        .await;
        let all = w
            .engine
            .commands()
            .list(&w.ann, None, None, None, 10)
            .await
            .unwrap();
        assert_eq!(all[0].exit_code, Some(0));
        w.engine
            .commands()
            .output(all[0].id, 0, 9999)
            .await
            .unwrap()
            .0
    };
    let said = output(1).await;
    assert!(
        said.contains("calls: none") && said.contains("build it"),
        "{said}"
    );
    assert!(said.contains(&format!("--session-id {session}")) && said.contains("--restricted"));
    let user = w.ann.user_id.unwrap().to_string();
    let folder = format!("users/{user}/files/claude/{session}");
    assert!(w.data.path().join(folder).join("made").is_file());

    let more = json!({ "task": "go on", "session": session });
    w.approved("claude_code", more).await;
    assert!(output(2).await.contains(&format!("--resume {session}")));
    let other = json!({ "task": "x", "session": Uuid::new_v4() });
    assert!(
        w.approved("claude_code", other)
            .await
            .contains("no such session")
    );

    // Not for people whose code runs in a sandbox, nor if it is signed out.
    let task = call("claude_code", json!({ "task": "x" }));
    assert!(
        w.result(&w.bob, &task)
            .await
            .contains("There is no tool named")
    );
    assert!(!w.integration(&w.bob, "claude_code").await.0);
    assert!(w.integration(&w.ann, "claude_code").await.0);
    w.program("claude", "#!/bin/sh\necho '{\"loggedIn\": false}'\n")
        .await;
    let (available, _, why) = w.integration(&w.ann, "claude_code").await;
    assert!(!available && why.contains("not signed in"), "{why}");
    assert!(
        w.result(&w.ann, &task)
            .await
            .contains("There is no tool named")
    );
}

#[tokio::test]
async fn calendars_are_read_freely_and_changed_after_asking() {
    let w = World::new(&["caller"], Some(4)).await;
    w.program("osascript", CALENDAR).await;
    let set = w.settings.set(
        &w.ann,
        &Target::SYSTEM,
        "general.time_zone",
        Some(json!("Europe/Berlin")),
        true,
    );
    set.await.unwrap();
    let read = |arguments: Value| call("read_calendar", arguments);
    let day = json!({ "from": "2026-12-24", "to": "2026-12-24" });
    let said = w.result(&w.ann, &read(day.clone())).await;
    for part in [
        "Home",
        "Dentist",
        "2026-12-24T18:30+01:00",
        "2 later ones",
        r#"\"from\": 1798066800"#,
        r#"\"to\": 1798153200"#,
    ] {
        assert!(said.contains(part), "{part} is not in {said}");
    }
    let backwards = json!({ "from": "2026-12-24", "to": "2026-12-01" });
    let said = w.result(&w.ann, &read(backwards)).await;
    assert!(said.contains("to must be after from"), "{said}");

    let event = json!({ "id": "e1", "title": "Dentist", "starts": "2026-12-24T18:30+01:00" });
    let change = json!({ "action": "update", "event": event, "starts": "2026-12-25T09:00" });
    let said = w.approved("change_calendar", change).await;
    assert!(
        said.contains("It is now:") && said.contains(r#"\"starts\": 1798185600"#),
        "{said}"
    );
    for (bad, why) in [
        (json!({ "action": "create", "title": "x" }), "needs starts"),
        (json!({ "action": "delete" }), "needs event"),
        (
            json!({ "action": "update", "event": event }),
            "needs something",
        ),
        (
            json!({ "action": "delete", "event": event, "notes": "x" }),
            "does not take notes",
        ),
    ] {
        let said = w.approved("change_calendar", bad).await;
        assert!(said.contains(why), "{said}");
    }
    assert!(w.integration(&w.ann, "calendar").await.0);

    // They belong to the owner of this machine.
    let said = w.result(&w.bob, &read(day.clone())).await;
    assert!(said.contains("There is no tool named"), "{said}");
    assert!(!w.integration(&w.bob, "calendar").await.0);

    // The assistant hears why it does not work, and so does the user.
    w.program("denied", "").await;
    let said = w.result(&w.ann, &read(day)).await;
    assert!(said.contains("System Settings"), "{said}");
    let (available, _, why) = w.integration(&w.ann, "calendar").await;
    assert!(!available && why.contains("System Settings"), "{why}");
}

#[tokio::test]
async fn reminders_are_read_freely_and_changed_after_asking() {
    let w = World::new(&["caller"], Some(4)).await;
    w.program("osascript", REMINDERS).await;
    let set = w.settings.set(
        &w.ann,
        &Target::SYSTEM,
        "general.time_zone",
        Some(json!("Europe/Berlin")),
        true,
    );
    set.await.unwrap();
    let read = call("read_reminders", json!({ "due_by": "2026-12-24" }));
    let said = w.result(&w.ann, &read).await;
    for part in [
        "Groceries",
        "Buy milk",
        "2026-12-24T18:30+01:00",
        "2 more",
        r#"\"show\": \"open\""#,
        r#"\"before\": 1798153200"#,
        r#"\"day\": \"2026-12-24\""#,
    ] {
        assert!(said.contains(part), "{part} is not in {said}");
    }

    // One that is due at that very time is included.
    let at = call("read_reminders", json!({ "due_by": "2026-12-24T18:30" }));
    let said = w.result(&w.ann, &at).await;
    assert!(said.contains(r#"\"before\": 1798133401"#), "{said}");

    let reminder = json!({ "id": "r1", "title": "Buy milk", "due": "2026-12-24T18:30+01:00" });
    for (good, parts) in [
        (
            json!({ "action": "create", "title": "x", "list": "Groceries", "due": "2026-12-25" }),
            [
                "Created:",
                r#"\"list\": \"Groceries\""#,
                r#"\"due\": \"2026-12-25\""#,
            ],
        ),
        (
            json!({ "action": "update", "reminder": reminder, "due": "" }),
            ["It is now:", r#"\"due\": \"\""#, r#"\"due\": 1798133400"#],
        ),
        (
            json!({ "action": "complete", "reminder": reminder }),
            [
                "Marked as completed:",
                r#"\"action\": \"complete\""#,
                r#"\"id\": \"r1\""#,
            ],
        ),
        (
            json!({ "action": "delete", "reminder": reminder }),
            ["Deleted:", r#"\"action\": \"delete\""#, r#"\"id\": \"r1\""#],
        ),
    ] {
        let said = w.approved("change_reminder", good).await;
        for part in parts {
            assert!(said.contains(part), "{part} is not in {said}");
        }
    }
    let repeat = json!({ "every": "day" });
    for (bad, why) in [
        (json!({ "action": "create" }), "needs title"),
        (
            json!({ "action": "create", "title": "x", "repeat": repeat }),
            "needs due",
        ),
        (json!({ "action": "complete" }), "needs reminder"),
        (
            json!({ "action": "update", "reminder": reminder }),
            "needs something",
        ),
        (
            json!({ "action": "complete", "reminder": reminder, "notes": "x" }),
            "does not take notes",
        ),
    ] {
        let said = w.approved("change_reminder", bad).await;
        assert!(said.contains(why), "{said}");
    }
    assert!(w.integration(&w.ann, "reminders").await.0);

    // They belong to the owner of this machine.
    let said = w.result(&w.bob, &read).await;
    assert!(said.contains("There is no tool named"), "{said}");
    assert!(!w.integration(&w.bob, "reminders").await.0);

    w.program("denied", "").await;
    let said = w.result(&w.ann, &read).await;
    assert!(said.contains("Privacy & Security, Reminders"), "{said}");
    let (available, _, why) = w.integration(&w.ann, "reminders").await;
    assert!(!available && why.contains("System Settings"), "{why}");
}

/// Says that all is well unless `config` has the word "down" in it.
async fn health(config: std::path::PathBuf) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.read(&mut [0; 2000]).await;
            let down = std::fs::read_to_string(&config).unwrap().contains("down");
            let status = if down { "503 No" } else { "200 OK" };
            let answer =
                format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            let _ = stream.write_all(answer.as_bytes()).await;
        }
    });
    port
}

async fn with_tunnel() -> (World, std::path::PathBuf) {
    let w = World::new(&["caller"], Some(4)).await;
    w.program("cloudflared", CLOUDFLARED).await;
    w.program("launchctl", LAUNCHCTL).await;
    let config = w.data.path().join("config.yml");
    std::fs::write(&config, CONFIG).unwrap();
    let port = health(config.clone()).await;
    for (key, value) in [
        ("tunnel.config", json!(config)),
        ("tunnel.metrics_port", json!(port)),
        ("tunnel.wait_seconds", json!(5)),
    ] {
        let set = w
            .settings
            .set(&w.ann, &Target::SYSTEM, key, Some(value), true);
        set.await.unwrap();
    }
    (w, config)
}

impl World {
    async fn edit(&self, version: &str, old: &str, new: &str, hosts: Value) -> String {
        let arguments = json!({ "version": version, "old_text": old, "new_text": new, "new_host_names": hosts });
        self.approved("edit_tunnel", arguments).await
    }

    async fn version(&self) -> String {
        let read = self
            .result(&self.ann, &call("read_tunnel", json!({})))
            .await;
        read.split("Version ").nth(1).unwrap()[..12].to_owned()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.data.path().join("programs/log")).unwrap_or_default()
    }
}

#[tokio::test]
async fn a_change_of_the_tunnel_is_checked_and_applied() {
    let (w, config) = with_tunnel().await;
    let read = call("read_tunnel", json!({}));
    assert!(
        w.result(&w.bob, &read)
            .await
            .contains("There is no tool named")
    );
    let version = w.version().await;
    let now = || std::fs::read_to_string(&config).unwrap();

    let refused = [
        (
            "0123",
            "localhost:1",
            "localhost:2",
            json!([]),
            "has changed",
        ),
        (&version, "service", "x", json!([]), "2 times"),
        (
            &version,
            "tunnel: abc",
            "tunnel: other",
            json!([]),
            "Only the rules",
        ),
        (&version, "localhost:1", "broken", json!([]), "bad rule"),
        (
            &version,
            "localhost:1",
            "localhost:2",
            json!(["b.example.com"]),
            "no rule for it",
        ),
    ];
    for (version, old, new, hosts, why) in refused {
        let said = w.edit(version, old, new, hosts).await;
        assert!(said.contains(why), "{said}");
        assert_eq!(now(), CONFIG);
    }
    assert!(!w.log().contains("launchctl"));

    let more = "ingress:\n  - hostname: b.example.com\n    service: http://localhost:2\n  - hostname: taken.example.com\n    service: http://localhost:3\n";
    let hosts = json!(["b.example.com", "taken.example.com"]);
    let said = w.edit(&version, "ingress:\n", more, hosts).await;
    assert!(said.contains("is up with the new"), "{said}");
    assert!(
        said.contains("b.example.com was added") && said.contains("record exists"),
        "{said}"
    );
    assert_eq!(now(), CONFIG.replace("ingress:\n", more));
    assert!(w.log().contains("tunnel route dns abc b.example.com"));
    assert!(w.log().contains("/com.cloudflare.cloudflared"));
    let mut backups = std::fs::read_dir(w.data.path().join("tunnel")).unwrap();
    let backup = backups.next().unwrap().unwrap().path();
    assert!(backups.next().is_none(), "nothing is pending");
    assert_eq!(std::fs::read_to_string(backup).unwrap(), CONFIG);
}

#[tokio::test]
async fn a_change_that_breaks_the_tunnel_is_undone() {
    let (w, config) = with_tunnel().await;
    // Approved, and then the chat is stopped: it is still finished.
    let version = w.version().await;
    let arguments = json!({ "version": version, "old_text": "localhost:1", "new_text": "down" });
    let run = w.ask(&w.ann, &call("edit_tunnel", arguments)).await;
    w.reaches(&w.ann, &run, "waiting").await;
    let asked = w.engine.approvals(&w.ann).await.unwrap().remove(0);
    assert!(asked.reason.contains("make a local service public"));
    w.engine.decide(&w.ann, asked.id, yes()).await.unwrap();
    let now = || std::fs::read_to_string(&config).unwrap();
    wait(async || now().contains("down")).await;
    w.engine.stop(&w.ann, run.run_id.unwrap()).await.unwrap();
    for _ in 0..200 {
        if now() == CONFIG {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(now(), CONFIG);
    wait(async || w.log().matches("launchctl").count() == 2).await;
}

#[tokio::test]
async fn github_is_an_mcp_server_with_the_token_of_the_user() {
    let w = World::new(&["caller"], Some(4)).await;
    let folder = w.data.path().join("programs");
    let script = "#!/bin/sh\n[ \"$1\" = stdio ] && [ -n \"$GITHUB_PERSONAL_ACCESS_TOKEN\" ] || exit 1\nexec python3 -u \"$(dirname \"$0\")/server.py\"\n";
    w.program("github-mcp-server", script).await;
    std::fs::write(folder.join("server.py"), include_str!("server.py")).unwrap();
    let token = "github_pat_made_up_for_a_test";
    assert!(w.engine.connect_github(&w.ann, "short").await.is_err());
    let server = w.engine.connect_github(&w.ann, token).await.unwrap();
    assert_eq!(
        (
            server.error.as_deref(),
            server.tools.as_array().unwrap().len()
        ),
        (None, 4)
    );
    assert!(!format!("{server:?}").contains(token));
    assert_eq!(w.integration(&w.ann, "github").await.1, Some(true));
    // A new token takes the place of the old one.
    w.engine.connect_github(&w.ann, token).await.unwrap();
    w.engine.disconnect_github(&w.ann).await.unwrap();
    assert_eq!(w.integration(&w.ann, "github").await.1, Some(false));

    // The user's own server of that name is left alone.
    let own = secret_tools::NewMcpServer {
        name: "github".into(),
        command: Some("true".into()),
        url: None,
        secrets: None,
        enabled: false,
        profile_id: None,
        allow: false,
    };
    w.engine.save_mcp_server(&w.ann, own).await.unwrap();
    assert!(w.engine.connect_github(&w.ann, token).await.is_err());
    assert!(w.engine.disconnect_github(&w.ann).await.is_err());
}

#[tokio::test]
async fn a_change_of_the_tunnel_that_was_cut_off_is_settled_at_the_next_start() {
    let (w, config) = with_tunnel().await;
    w.engine.shut_down().await;
    let folder = w.data.path().join("tunnel");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("old.yml"), CONFIG).unwrap();
    let hash = |text: &str| {
        use sha2::Digest as _;
        let hash = sha2::Sha256::digest(text.as_bytes());
        hash.iter()
            .take(6)
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let good = CONFIG.replace("localhost:1", "localhost:2");
    let bad = CONFIG.replace("localhost:1", "down");
    let other = CONFIG.replace("localhost:1", "localhost:9");
    // What was wanted, what the crash left, what is there in the end, and how
    // often the tunnel is started again.
    for (new, there, end, starts) in [
        (&good, good.as_str(), good.as_str(), 1),
        (&bad, bad.as_str(), CONFIG, 2),
        (&good, CONFIG, CONFIG, 0),
        (&good, other.as_str(), other.as_str(), 0),
    ] {
        std::fs::write(&config, there).unwrap();
        let note = folder.join("pending.json");
        let pending = json!({ "config": config, "backup": folder.join("old.yml"), "old": hash(CONFIG), "new": hash(new) });
        std::fs::write(&note, pending.to_string()).unwrap();
        let before = w.log().matches("launchctl").count();
        let (engine, _) = build(&w.db, &w.load, &w.data);
        engine.start().await.unwrap();
        for _ in 0..200 {
            if !note.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!note.exists());
        assert_eq!(std::fs::read_to_string(&config).unwrap(), end);
        assert_eq!(w.log().matches("launchctl").count(), before + starts);
        engine.shut_down().await;
    }
}
