mod browser;
mod execution;
mod files;
mod hooks;
mod integrations;
mod mcp;
mod memory;
mod notifications;
mod schedules;
mod services;
mod voice;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use secret_core::{ChatDetail, CoreError, Engine, Idempotency, NewChat, Started};
use secret_db::runs::Event;
use secret_db::settings::Target;
use secret_db::testing::TestDb;
use secret_models::testing::{KEY, MockServer};
use secret_models::{ModelService, NewEndpoint, Role};
use secret_scheduler::{Load, LoadSource};
use secret_settings::{Registry, SettingsService};
use secret_types::Actor;
use secret_vault::Vault;
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;

/// A machine whose load the test controls.
#[derive(Clone)]
struct FakeLoad(Arc<Mutex<f64>>);

impl LoadSource for FakeLoad {
    fn sample(&self) -> Load {
        let load = Some(*self.0.lock().unwrap());
        Load {
            gpu: load,
            memory: Some(1.0),
            cpu: Some(1.0),
        }
    }
}

struct World {
    db: TestDb,
    data: TempDir,
    mock: MockServer,
    engine: Engine,
    settings: SettingsService,
    load: FakeLoad,
    /// Also an administrator.
    ann: Actor,
    bob: Actor,
}

fn build(db: &TestDb, load: &FakeLoad, data: &TempDir) -> (Engine, SettingsService) {
    let settings = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
    let models = ModelService::new(db.app.clone(), settings.clone(), Vault::from_key(&[7; 32]));
    let engine = Engine::new(
        db.app.clone(),
        settings.clone(),
        models,
        Arc::new(load.clone()),
        data.path().into(),
    );
    (engine, settings)
}

impl World {
    /// Everyone uses `chat` by default, on an endpoint that takes `limit`
    /// chats at once, or that is limited by this machine's load if `None`.
    async fn new(chat: &[&str], limit: Option<i32>) -> World {
        let (db, mock) = (TestDb::new().await, MockServer::start().await);
        let load = FakeLoad(Arc::new(Mutex::new(0.0)));
        let data = tempfile::tempdir().unwrap();
        let ann = Actor::admin(db.add_user("ann").await);
        let bob = Actor::user(db.add_user("bob").await);
        let mut tx = secret_db::begin(&db.app, &ann).await.unwrap();
        let id = ann.user_id.unwrap();
        secret_db::users::set_role(&mut tx, id, secret_types::Role::Admin)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let (engine, settings) = build(&db, &load, &data);
        let world = World {
            db,
            data,
            mock,
            engine,
            settings,
            load,
            ann,
            bob,
        };
        // Tests should not wait for a machine to settle.
        world.set("queue.warm_up_seconds", json!(0)).await;
        world.set("queue.smoothing_seconds", json!(1)).await;
        let endpoint = NewEndpoint {
            name: "mock".into(),
            base_url: world.mock.url.clone(),
            api_key: Some(KEY.into()),
            shared: true,
            is_local: limit.is_none(),
            max_concurrent: limit.unwrap_or(1),
        };
        let models = world.engine.models();
        let endpoint = models.add_endpoint(&world.ann, endpoint).await.unwrap();
        models.test_endpoint(&world.ann, endpoint.id).await.unwrap();
        world.assign(Role::Chat, chat).await;
        world.engine.start().await.unwrap();
        world
    }

    async fn set(&self, key: &str, value: Value) {
        let system = Target::SYSTEM;
        self.settings
            .set(&self.ann, &system, key, Some(value), false)
            .await
            .unwrap();
    }

    async fn model(&self, name: &str) -> Uuid {
        let all = self.engine.models().models(&self.ann).await.unwrap();
        all.iter().find(|m| m.name == name).unwrap().id
    }

    async fn assign(&self, role: Role, names: &[&str]) {
        let mut ids = Vec::new();
        for name in names {
            ids.push(self.model(name).await);
        }
        self.engine
            .models()
            .set_role(&self.ann, role, &ids, true)
            .await
            .unwrap();
    }

    async fn ask(&self, actor: &Actor, text: &str) -> Started {
        let new = NewChat {
            text: Some(text.into()),
            ..NewChat::default()
        };
        self.engine.create_chat(actor, new, None).await.unwrap()
    }

    /// Follows a run to its end.
    async fn follow(&self, actor: &Actor, run: &Started) -> Vec<Event> {
        let mut stream = self
            .engine
            .events(actor, run.run_id.unwrap(), 0)
            .await
            .unwrap()
            .unwrap();
        let mut events = Vec::new();
        let all = async {
            while let Some(event) = stream.next().await.unwrap() {
                events.push(event);
            }
        };
        tokio::time::timeout(Duration::from_secs(20), all)
            .await
            .expect("the run ends");
        events
    }

    async fn detail(&self, actor: &Actor, run: &Started) -> ChatDetail {
        self.engine.chat_detail(actor, run.chat_id).await.unwrap()
    }

    async fn state(&self, actor: &Actor, run: &Started) -> String {
        self.engine
            .run(actor, run.run_id.unwrap())
            .await
            .unwrap()
            .state
    }

    async fn reaches(&self, actor: &Actor, run: &Started, state: &str) {
        wait(async || self.state(actor, run).await == state).await;
    }
}

#[track_caller]
fn wait(check: impl AsyncFn() -> bool) -> impl Future<Output = ()> {
    let from = std::panic::Location::caller();
    async move {
        for _ in 0..500 {
            if check().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("waited 10 seconds at {from}");
    }
}

fn text_of(events: &[Event], kind: &str) -> String {
    let texts = events.iter().filter(|e| e.kind == kind);
    texts.map(|e| e.data["text"].as_str().unwrap()).collect()
}

fn kinds(events: &[Event]) -> Vec<&str> {
    let mut kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    kinds.dedup();
    kinds
}

fn last_body(detail: &ChatDetail) -> String {
    detail.visible().last().unwrap().body.clone()
}

#[tokio::test]
async fn an_answer_is_streamed_and_saved_with_its_thinking() {
    let w = World::new(&["echo"], Some(4)).await;
    let run = w.ask(&w.bob, "hello").await;
    let events = w.follow(&w.bob, &run).await;
    assert_eq!(kinds(&events), ["start", "thinking", "text", "done"]);
    assert!(
        events
            .iter()
            .enumerate()
            .all(|(i, e)| e.seq == i as i32 + 1)
    );
    assert_eq!(text_of(&events, "thinking"), "Let me think.");
    assert_eq!(text_of(&events, "text"), "You said: hello");
    let done = &events.last().unwrap().data;
    assert_eq!(
        (&done["status"], &done["completion_tokens"]),
        (&json!("complete"), &json!(5))
    );

    let detail = w.detail(&w.bob, &run).await;
    assert!(detail.active_run.is_none());
    assert_eq!(detail.chat().title, "hello");
    let answer = detail.visible()[1].clone();
    assert_eq!(
        answer.parts,
        json!([
            { "type": "thinking", "text": "Let me think." }, { "type": "text", "text": "You said: hello" }
        ])
    );
    assert_eq!(
        (answer.model.as_deref(), answer.prompt_tokens),
        (Some("echo"), Some(7))
    );
    assert!(answer.duration_ms >= answer.first_output_ms && answer.first_output_ms.is_some());

    // The follow-up includes the first exchange, without the thinking.
    let next = w
        .engine
        .send_message(&w.bob, run.chat_id, "again", None, None)
        .await
        .unwrap();
    w.follow(&w.bob, &next).await;
    let sent = w.mock.requests().pop().unwrap();
    assert_eq!(
        json!(sent["messages"].as_array().unwrap()[1..]),
        json!([
            { "role": "user", "content": "hello" },
            { "role": "assistant", "content": "You said: hello" },
            { "role": "user", "content": "again" },
        ])
    );
}

#[tokio::test]
async fn a_stream_resumes_where_the_client_left_off() {
    let w = World::new(&["slow"], Some(4)).await;
    let run = w.ask(&w.bob, "go").await;
    let id = run.run_id.unwrap();
    let mut first = w.engine.events(&w.bob, id, 0).await.unwrap().unwrap();
    let mut seen = Vec::new();
    while seen.len() < 4 {
        seen.push(first.next().await.unwrap().unwrap());
    }
    drop(first); // The client goes away; the answer goes on.
    let last = seen.last().unwrap().seq;
    wait(async || {
        let mut stream = w
            .engine
            .events(&w.bob, id, last + 3)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_millis(10), stream.next())
            .await
            .is_ok()
    })
    .await;

    let mut again = w.engine.events(&w.bob, id, last).await.unwrap().unwrap();
    assert_eq!(w.engine.stop(&w.bob, id).await.unwrap().state, "stopped");
    while let Some(event) = again.next().await.unwrap() {
        seen.push(event);
    }
    assert!(
        seen.iter().enumerate().all(|(i, e)| e.seq == i as i32 + 1),
        "no gap or repeat"
    );
    assert_eq!(seen.last().unwrap().data["status"], "stopped");
    // What was streamed is exactly what was saved.
    let saved = last_body(&w.detail(&w.bob, &run).await);
    assert!(saved.starts_with("tick tick") && saved == text_of(&seen, "text").trim());
    wait(async || w.mock.active() == 0).await;

    // Nothing after the end, and other people cannot listen.
    let end = seen.len() as i32;
    assert!(w.engine.events(&w.bob, id, end).await.unwrap().is_none());
    assert!(matches!(
        w.engine.events(&w.ann, id, 0).await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        w.engine.stop(&w.ann, id).await,
        Err(CoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn the_next_model_is_tried_only_before_any_output() {
    let w = World::new(&["broken", "echo"], Some(4)).await;
    w.set("memory.automatic_recall", json!(false)).await;
    let run = w.ask(&w.bob, "x").await;
    let events = w.follow(&w.bob, &run).await;
    assert_eq!(
        kinds(&events),
        ["start", "retry", "start", "thinking", "text", "done"]
    );
    assert!(
        events[1].data["error"]
            .as_str()
            .unwrap()
            .contains("out of memory")
    );
    assert_eq!(
        w.detail(&w.bob, &run).await.visible()[1].model.as_deref(),
        Some("echo")
    );

    w.assign(Role::Chat, &["cut", "echo"]).await;
    let run = w.ask(&w.bob, "x").await;
    let events = w.follow(&w.bob, &run).await;
    assert_eq!(kinds(&events), ["start", "text", "done"]);
    let detail = w.detail(&w.bob, &run).await;
    let answer = detail.visible()[1];
    assert_eq!(
        (answer.status.as_str(), answer.body.as_str()),
        ("failed", "partial")
    );
    assert!(answer.error.is_some());

    w.assign(Role::Chat, &["broken"]).await;
    let run = w.ask(&w.bob, "x").await;
    let events = w.follow(&w.bob, &run).await;
    assert_eq!(events.last().unwrap().data["status"], "failed");
}

#[tokio::test]
async fn remote_limits_hold_when_many_start_at_once() {
    let w = World::new(&["gated"], Some(3)).await;
    let ask = async |i: usize| w.ask(if i < 4 { &w.ann } else { &w.bob }, "x").await;
    let mut runs = Vec::new();
    // Truly at the same moment.
    let (a, b, c, d, e, f, g, h) = tokio::join!(
        ask(0),
        ask(1),
        ask(2),
        ask(3),
        ask(4),
        ask(5),
        ask(6),
        ask(7)
    );
    runs.extend([a, b, c, d, e, f, g, h]);
    wait(async || w.mock.active() == 3).await;
    let queue = w.engine.queue(&w.bob).await.unwrap();
    assert_eq!((queue.total_running, queue.total_waiting), (3, 5));
    assert!(queue.waiting.len() < 5, "other people's are not listed");
    w.mock.release(8);
    for (i, run) in runs.iter().enumerate() {
        let events = w.follow(if i < 4 { &w.ann } else { &w.bob }, run).await;
        assert_eq!(text_of(&events, "text"), "ok");
    }
    assert_eq!(w.mock.peak(), 3);
}

#[tokio::test]
async fn local_chats_start_only_if_the_machine_has_room() {
    let w = World::new(&["gated"], None).await;
    *w.load.0.lock().unwrap() = 55.0;
    let first = w.ask(&w.bob, "1").await;
    w.reaches(&w.bob, &first, "running").await;
    let second = w.ask(&w.bob, "2").await;
    let third = w.ask(&w.ann, "3").await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        w.state(&w.bob, &second).await,
        "queued",
        "55% would become 110%"
    );
    let mut stream = w
        .engine
        .events(&w.ann, third.run_id.unwrap(), 0)
        .await
        .unwrap()
        .unwrap();
    let place = stream.next().await.unwrap().unwrap();
    assert_eq!(
        (place.kind.as_str(), &place.data["position"]),
        ("queue", &json!(2))
    );

    // 40% would become 80%, so one more fits. Then 40% is shared by two, and
    // a third would make it 60%.
    *w.load.0.lock().unwrap() = 40.0;
    w.reaches(&w.bob, &second, "running").await;
    *w.load.0.lock().unwrap() = 90.0;
    let place = stream.next().await.unwrap().unwrap();
    assert_eq!(
        (place.kind.as_str(), &place.data["position"]),
        ("queue", &json!(1))
    );
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(w.state(&w.ann, &third).await, "queued");

    // Cancelling works while waiting.
    assert_eq!(
        w.engine
            .stop(&w.ann, third.run_id.unwrap())
            .await
            .unwrap()
            .state,
        "stopped"
    );
    w.mock.release(2);
    w.follow(&w.bob, &first).await;
    w.follow(&w.bob, &second).await;
    assert_eq!(w.mock.requests().len(), 2);
}

#[tokio::test]
async fn people_go_before_automatic_runs_but_not_forever() {
    let w = World::new(&["gated"], Some(1)).await;
    let first = w.ask(&w.bob, "1").await;
    w.reaches(&w.bob, &first, "running").await;
    let automatic = w.ask(&w.bob, "2").await;
    let waited_long = w.ask(&w.bob, "3").await;
    let person = w.ask(&w.bob, "4").await;
    let mut tx = secret_db::begin_system(&w.db.app).await.unwrap();
    for (run, minutes) in [(&automatic, 0), (&waited_long, 11)] {
        secret_db::testing::make_automatic(&mut tx, run.run_id.unwrap(), minutes).await;
    }
    tx.commit().await.unwrap();
    let order: Vec<Uuid> = w
        .engine
        .queue(&w.bob)
        .await
        .unwrap()
        .waiting
        .iter()
        .map(|i| i.run_id)
        .collect();
    let expected = [&waited_long, &person, &automatic].map(|r| r.run_id.unwrap());
    assert_eq!(order, expected);
    w.mock.release(4);
    w.follow(&w.bob, &automatic).await;
}

#[tokio::test]
async fn a_restart_keeps_the_queue_and_marks_what_was_cut_off() {
    let w = World::new(&["slow"], Some(1)).await;
    let running = w.ask(&w.bob, "1").await;
    let id = running.run_id.unwrap();
    let mut stream = w.engine.events(&w.bob, id, 0).await.unwrap().unwrap();
    while stream.next().await.unwrap().unwrap().kind != "text" {}
    let queued = w.ask(&w.bob, "2").await;
    w.engine.shut_down().await;
    while stream.next().await.unwrap().is_some() {}
    let detail = w.detail(&w.bob, &running).await;
    assert_eq!(detail.visible()[1].status, "interrupted");
    assert!(last_body(&detail).starts_with("tick"));
    assert_eq!(w.state(&w.bob, &queued).await, "queued");

    // As if the server had crashed instead, without saving the answer.
    let mut tx = secret_db::begin_system(&w.db.app).await.unwrap();
    secret_db::testing::undo_finish(&mut tx, id).await;
    tx.commit().await.unwrap();
    let before = w.mock.requests().len();
    let (engine, _) = build(&w.db, &w.load, &w.data);
    engine.start().await.unwrap();
    let detail = engine.chat_detail(&w.bob, running.chat_id).await.unwrap();
    let answer = detail.visible()[1];
    assert_eq!(
        (answer.status.as_str(), answer.model.as_deref()),
        ("interrupted", Some("slow"))
    );
    assert!(answer.body.starts_with("tick"), "recovered from its events");
    wait(async || w.state(&w.bob, &queued).await == "running").await;
    wait(async || w.mock.requests().len() == before + 1).await;
    engine.shut_down().await;
}

#[tokio::test]
async fn edits_and_new_answers_keep_the_old_versions() {
    let w = World::new(&["echo"], Some(4)).await;
    let first = w.ask(&w.bob, "one").await;
    w.follow(&w.bob, &first).await;
    let second = w
        .engine
        .send_message(&w.bob, first.chat_id, "two", None, None)
        .await
        .unwrap();
    // One answer at a time in each chat.
    let busy = w
        .engine
        .regenerate(&w.bob, first.message_id.unwrap(), None, None)
        .await;
    assert!(matches!(busy, Err(CoreError::Busy)) || w.state(&w.bob, &second).await == "complete");
    w.follow(&w.bob, &second).await;

    let edit = w
        .engine
        .edit_message(&w.bob, first.user_message_id.unwrap(), "uno", None, None)
        .await
        .unwrap();
    w.follow(&w.bob, &edit).await;
    let detail = w.detail(&w.bob, &edit).await;
    assert_eq!(detail.visible().len(), 2);
    assert_eq!(last_body(&detail), "You said: uno");
    assert_eq!(
        detail.versions(detail.visible()[0]),
        [
            first.user_message_id.unwrap(),
            edit.user_message_id.unwrap()
        ]
    );

    let tagged = Some(w.model("tagged").await);
    let other = w
        .engine
        .regenerate(&w.bob, edit.message_id.unwrap(), tagged, None)
        .await
        .unwrap();
    w.follow(&w.bob, &other).await;
    let detail = w.detail(&w.bob, &other).await;
    assert_eq!(
        (
            last_body(&detail).as_str(),
            detail.versions(detail.visible()[1]).len()
        ),
        ("Hello", 2)
    );

    // Going back to the first version shows everything that followed it.
    w.engine
        .show_version(&w.bob, first.chat_id, first.user_message_id.unwrap())
        .await
        .unwrap();
    let detail = w.detail(&w.bob, &first).await;
    assert_eq!(
        (detail.visible().len(), last_body(&detail).as_str()),
        (4, "You said: two")
    );
    assert_eq!(detail.to_json()["messages"].as_array().unwrap().len(), 7);
    let markdown = detail.to_markdown();
    assert!(
        markdown.contains("## Assistant (echo)\n\nYou said: two") && !markdown.contains("uno"),
        "{markdown}"
    );

    let branch = w
        .engine
        .branch(&w.bob, first.message_id.unwrap(), None)
        .await
        .unwrap();
    let copy = w.detail(&w.bob, &branch).await;
    assert_eq!(
        (copy.visible().len(), copy.chat().branched_from),
        (2, Some(first.chat_id))
    );
    let next = w
        .engine
        .send_message(&w.bob, branch.chat_id, "three", None, None)
        .await
        .unwrap();
    w.follow(&w.bob, &next).await;
    assert_eq!(
        w.detail(&w.bob, &first).await.visible().len(),
        4,
        "the original is untouched"
    );
}

#[tokio::test]
async fn repeating_a_request_does_nothing_new() {
    let w = World::new(&["echo"], Some(4)).await;
    let ask = async |text: &str| {
        let new = NewChat {
            text: Some(text.into()),
            ..NewChat::default()
        };
        w.engine
            .create_chat(&w.bob, new, Some(Idempotency::new("k", text).unwrap()))
            .await
    };
    let (a, b) = tokio::join!(ask("x"), ask("x"));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a, b);
    assert!(matches!(ask("y").await, Err(CoreError::KeyReused)));
    w.follow(&w.bob, &a).await;
    assert_eq!(ask("x").await.unwrap(), a);
    assert_eq!(w.mock.requests().len(), 1);
    // The key is the user's own.
    let new = NewChat {
        text: Some("x".into()),
        ..NewChat::default()
    };
    let other = w
        .engine
        .create_chat(&w.ann, new, Some(Idempotency::new("k", "x").unwrap()))
        .await
        .unwrap();
    assert_ne!(other, a);
}

#[tokio::test]
async fn long_chats_are_summarised_for_the_model_only() {
    let w = World::new(&["small"], Some(4)).await;
    w.assign(Role::Utility, &["namer"]).await;
    let long = |word: &str| format!("{word} ").repeat(100); // About 150 tokens.
    let first = w.ask(&w.bob, &long("alpha")).await;
    let mut events = w.follow(&w.bob, &first).await;
    for word in ["bravo", "gamma"] {
        assert!(!kinds(&events).contains(&"summarising"));
        let next = w
            .engine
            .send_message(&w.bob, first.chat_id, &long(word), None, None)
            .await
            .unwrap();
        events = w.follow(&w.bob, &next).await;
        if kinds(&events).contains(&"summarising") {
            break;
        }
    }
    assert!(
        kinds(&events).contains(&"summarising"),
        "600 tokens were exceeded"
    );
    let requests = w.mock.requests();
    let sent = requests
        .iter()
        .rev()
        .find(|r| r["model"] == "small")
        .unwrap();
    let messages = sent["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "system");
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .ends_with("A Fine Title\""),
        "{messages:?}"
    );
    assert!(!sent.to_string().contains("alpha"));
    let summary = requests
        .iter()
        .find(|r| r.to_string().contains("running summary"))
        .unwrap();
    assert!(summary.to_string().contains("alpha"));
    let detail = w.detail(&w.bob, &first).await;
    assert!(
        detail.visible()[0].body.contains("alpha"),
        "the original stays"
    );
}

#[tokio::test]
async fn new_chats_get_a_title_unless_someone_chose_one() {
    let w = World::new(&["echo"], Some(1)).await;
    w.assign(Role::Utility, &["namer"]).await;
    let run = w.ask(&w.bob, "hello").await;
    w.follow(&w.bob, &run).await;
    wait(async || w.detail(&w.bob, &run).await.chat().title == "A Fine Title").await;

    let new = NewChat {
        title: Some("Mine".into()),
        text: Some("hello".into()),
        ..NewChat::default()
    };
    let run = w.engine.create_chat(&w.bob, new, None).await.unwrap();
    w.follow(&w.bob, &run).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.detail(&w.bob, &run).await.chat().title, "Mine");
    assert_eq!(w.mock.peak(), 1, "titles take their turn too");
}

#[tokio::test]
async fn chats_are_private_searchable_and_deletable() {
    let w = World::new(&["echo", "slow"], Some(4)).await;
    let run = w.ask(&w.bob, "the zebra crossed").await;
    w.follow(&w.bob, &run).await;
    let hits = w.engine.search_chats(&w.bob, "zebra", 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert!(
        hits[0]
            .excerpt
            .as_deref()
            .unwrap()
            .contains("\u{2}zebra\u{3}"),
        "{hits:?}"
    );
    assert!(
        w.engine
            .search_chats(&w.bob, "giraffe \"", 10)
            .await
            .unwrap()
            .is_empty()
    );

    // An administrator has no more access than anyone else.
    let message = run.user_message_id.unwrap();
    assert!(
        w.engine
            .search_chats(&w.ann, "zebra", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        w.engine
            .chats(&w.ann, false, None, None, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    for result in [
        w.engine.chat_detail(&w.ann, run.chat_id).await.err(),
        w.engine
            .send_message(&w.ann, run.chat_id, "x", None, None)
            .await
            .err(),
        w.engine
            .edit_message(&w.ann, message, "x", None, None)
            .await
            .err(),
        w.engine.branch(&w.ann, message, None).await.err(),
        w.engine
            .show_version(&w.ann, run.chat_id, message)
            .await
            .err(),
        w.engine.delete_chat(&w.ann, run.chat_id).await.err(),
    ] {
        assert!(matches!(result, Some(CoreError::NotFound(_))), "{result:?}");
    }

    // Deleting a chat stops its answer and frees its place.
    let slow = Some(w.model("slow").await);
    let next = w
        .engine
        .send_message(&w.bob, run.chat_id, "go", slow, None)
        .await
        .unwrap();
    wait(async || w.mock.active() == 1).await;
    w.engine.delete_chat(&w.bob, run.chat_id).await.unwrap();
    wait(async || w.mock.active() == 0).await;
    assert!(matches!(
        w.engine.run(&w.bob, next.run_id.unwrap()).await,
        Err(CoreError::NotFound(_))
    ));
    assert_eq!(w.engine.queue(&w.bob).await.unwrap().total_running, 0);
}
