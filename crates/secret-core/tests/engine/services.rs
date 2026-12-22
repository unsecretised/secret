//! Programs that Secret keeps running. Ann's run on this machine.

use std::collections::BTreeMap;

use super::execution::{call, has_sandbox, use_small_image};
use super::*;
use secret_db::services::Service;
use secret_tools::services::NewService;

/// Answers at /, and at /health until /break was asked for.
const SERVER: &str = r#"exec python3 -u -c '
import http.server, os
good = True
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        global good
        good = good and self.path != "/break"
        self.send_response(200 if good or self.path != "/health" else 500)
        self.end_headers()
        self.wfile.write(os.environ.get("WORD", "none").encode())
    def log_message(self, *a): pass
print("listening", flush=True)
http.server.HTTPServer(("127.0.0.1", int(os.environ["PORT"])), H).serve_forever()
'"#;

/// Every test is a Secret of its own, and they must not pick the same port.
async fn world(chat: &str, first_port: i32) -> World {
    let w = World::new(&[chat], Some(4)).await;
    w.set("services.first_port", json!(first_port)).await;
    w
}

fn service(name: &str, command: &str) -> NewService {
    NewService {
        id: None,
        name: name.into(),
        command: command.into(),
        directory: None,
        env: None,
        needs_port: false,
        health_path: None,
        restart: "always".into(),
        enabled: true,
        profile_id: None,
    }
}

impl World {
    async fn service_when(
        &self,
        actor: &Actor,
        id: Uuid,
        fits: impl Fn(&Service) -> bool,
    ) -> Service {
        for _ in 0..1500 {
            let service = self.engine.service(actor, id).await.unwrap();
            if fits(&service) {
                return service;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let now = self.engine.service(actor, id).await.unwrap();
        panic!("never got there: {now:?}");
    }
}

/// What it answers, once it does.
async fn get(port: i32, path: &str) -> String {
    for _ in 0..500 {
        if let Ok(answer) = reqwest::get(format!("http://127.0.0.1:{port}{path}")).await {
            return answer.text().await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("nothing answers at {port}{path}");
}

async fn is_gone(port: i32) -> bool {
    let url = format!("http://127.0.0.1:{port}/");
    reqwest::get(url).await.is_err()
}

#[tokio::test]
async fn services_run_until_stopped_and_start_with_the_server() {
    let w = world("echo", 21000).await;
    let ann = &w.ann;
    let new = NewService {
        env: Some(BTreeMap::from([("WORD".into(), "swordfish".into())])),
        needs_port: true,
        ..service("web", SERVER)
    };
    let made = w.engine.save_service(ann, new).await.unwrap();
    let (id, port) = (made.id, made.port.unwrap());
    let running = |s: &Service| s.state == "running";
    w.service_when(ann, id, running).await;
    assert_eq!(get(port, "/").await, "swordfish");
    assert_eq!(
        w.engine.service_log(ann, id, 100).await.unwrap(),
        "listening\n"
    );
    assert_eq!(w.engine.service_env(&made), ["WORD"]);
    assert!(!format!("{made:?}").contains("swordfish"));
    assert!(w.engine.service(&w.bob, id).await.is_err());
    assert!(w.engine.manage_service(&w.bob, id, "stop").await.is_err());

    // Started again, it is another process. What was left out stays.
    let first = w.engine.service(ann, id).await.unwrap().command_id;
    let same = NewService {
        id: Some(id),
        needs_port: true,
        ..service("web", SERVER)
    };
    let same = w.engine.save_service(ann, same).await.unwrap();
    assert_eq!(same.port, Some(port));
    let again = w
        .service_when(ann, id, |s| running(s) && s.command_id != first)
        .await;
    assert_eq!(
        (get(port, "/").await.as_str(), again.restarts),
        ("swordfish", 0)
    );

    w.engine.manage_service(ann, id, "stop").await.unwrap();
    w.service_when(ann, id, |s| s.state == "stopped").await;
    assert!(is_gone(port).await);
    w.engine.manage_service(ann, id, "start").await.unwrap();
    w.service_when(ann, id, running).await;
    get(port, "/").await;

    // It ends with the server, and starts with the next one.
    w.engine.shut_down().await;
    assert!(is_gone(port).await);
    let (engine, _) = build(&w.db, &w.load, &w.data);
    engine.start().await.unwrap();
    assert_eq!(get(port, "/").await, "swordfish");
    engine.manage_service(ann, id, "delete").await.unwrap();
    for _ in 0..500 {
        if is_gone(port).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(is_gone(port).await);
    engine.shut_down().await;
}

#[tokio::test]
async fn services_that_end_or_are_sick_start_again_as_they_want() {
    let w = world("echo", 22000).await;
    let ann = &w.ann;
    w.set("services.health_seconds", json!(1)).await;
    let save = async |name: &str, command: &str, restart: &str| {
        let new = NewService {
            restart: restart.into(),
            ..service(name, command)
        };
        w.engine.save_service(ann, new).await.unwrap().id
    };
    let always = save("always", "echo hi", "always").await;
    let fails = save("fails", "exit 3", "on_failure").await;
    let fine = save("fine", "true", "on_failure").await;
    let once = save("once", "exit 4", "never").await;
    let sick = NewService {
        needs_port: true,
        health_path: Some("/health".into()),
        ..service("sick", SERVER)
    };
    let sick = w.engine.save_service(ann, sick).await.unwrap();

    w.service_when(ann, always, |s| s.restarts >= 2).await;
    let failed = w
        .service_when(ann, fails, |s| s.restarts >= 2 && s.error.is_some())
        .await;
    assert_eq!(failed.error.unwrap(), "it ended with exit code 3");
    let over = w.service_when(ann, once, |s| s.state == "failed").await;
    assert_eq!(
        (over.restarts, over.error.as_deref()),
        (0, Some("it ended with exit code 4"))
    );
    let over = w
        .service_when(ann, fine, |s| s.state == "stopped" && s.error.is_some())
        .await;
    assert_eq!(over.restarts, 0);

    let port = sick.port.unwrap();
    get(port, "/break").await;
    w.service_when(ann, sick.id, |s| s.restarts == 1 && s.state == "running")
        .await;
    get(port, "/").await;

    // Nothing of a suspended user goes on.
    let user_id = ann.user_id.unwrap();
    let mut tx = secret_db::begin_system(&w.db.app).await.unwrap();
    let suspended = secret_types::UserStatus::Suspended;
    secret_db::users::set_status(&mut tx, user_id, suspended)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    w.engine.halt_user(user_id).await.unwrap();
    w.service_when(ann, sick.id, |s| s.state == "stopped").await;
    assert!(is_gone(port).await);
    w.engine.shut_down().await;
}

#[tokio::test]
async fn the_assistant_has_to_ask_before_it_keeps_something_running() {
    let w = world("caller", 23000).await;
    let ann = &w.ann;
    let save = call(
        "save_service",
        json!({ "name": "clock", "command": "echo tick; sleep 60" }),
    );
    // Even if it is allowed otherwise: this is outside the sandbox.
    w.allow(ann, "save_service").await;
    let run = w.ask(ann, &save).await;
    w.reaches(ann, &run, "waiting").await;
    assert!(w.engine.services(ann).await.unwrap().is_empty());
    let asked = w.engine.approvals(ann).await.unwrap().remove(0);
    w.engine
        .decide(ann, asked.id, super::execution::yes())
        .await
        .unwrap();
    w.reaches(ann, &run, "complete").await;
    let made = w.engine.services(ann).await.unwrap().remove(0);
    w.service_when(ann, made.id, |s| s.state == "running").await;
    for _ in 0..500 {
        if w.engine.service_log(ann, made.id, 100).await.unwrap() == "tick\n" {
            w.engine.shut_down().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("it did not print anything");
}

#[tokio::test]
async fn services_in_a_sandbox_are_watched_there() {
    if !has_sandbox().await {
        return;
    }
    let w = world("echo", 24000).await;
    let bob = &w.bob;
    use_small_image(&w).await;
    w.set("services.health_seconds", json!(1)).await;
    // It breaks by itself, as nothing reaches it from here.
    let command = SERVER
        .replace(
            "global good\n",
            "global good, asked\n        asked += 1\n        good = good and asked < 6\n",
        )
        .replace("good = True\n", "good = True\nasked = 0\n");
    let new = NewService {
        needs_port: true,
        health_path: Some("/health".into()),
        ..service("web", &command)
    };
    let made = w.engine.save_service(bob, new).await.unwrap();
    w.service_when(bob, made.id, |s| s.state == "running").await;
    // It answered well at first, or it would be sick without having run long.
    let again = w.service_when(bob, made.id, |s| s.restarts == 1).await;
    assert!(again.error.unwrap().contains("did not answer well"));
    assert!(is_gone(made.port.unwrap()).await);
    let log = w.engine.service_log(bob, made.id, 100).await.unwrap();
    assert_eq!(log, "listening\n");
    w.engine.manage_service(bob, made.id, "stop").await.unwrap();
    w.service_when(bob, made.id, |s| s.state == "stopped").await;
    w.engine.shut_down().await;
    let user_id = bob.user_id.unwrap();
    w.engine
        .commands()
        .reset_sandbox(user_id, true)
        .await
        .unwrap();
}
