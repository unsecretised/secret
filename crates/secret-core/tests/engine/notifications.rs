//! Telling users about things, through a pretend Apple server.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use secret_db::notifications::Notification;
use secret_push::TEST_KEY;

use super::execution::call;
use super::*;

/// What arrived: the device, whether it was quiet, and the payload.
type Arrived = Arc<Mutex<Vec<(String, bool, Value)>>>;

/// Takes everything, except for devices that start with `dead` and, once,
/// `busy`.
async fn apple() -> (String, Arrived) {
    async fn take(
        State(arrived): State<Arrived>,
        Path(device): Path<String>,
        headers: HeaderMap,
        axum::Json(body): axum::Json<Value>,
    ) -> (StatusCode, axum::Json<Value>) {
        assert_eq!(headers["apns-topic"], "com.example.app");
        assert_eq!(headers["apns-push-type"], "alert");
        assert!(
            headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("bearer ey")
        );
        let mut arrived = arrived.lock().unwrap();
        let first = !arrived.iter().any(|(d, ..)| *d == device);
        arrived.push((device.clone(), headers["apns-priority"] == "5", body));
        let refuse = |status, reason: &str| (status, axum::Json(json!({ "reason": reason })));
        match &device[..4] {
            "dead" => refuse(StatusCode::GONE, "Unregistered"),
            "b055" if first => refuse(StatusCode::SERVICE_UNAVAILABLE, "Shutdown"),
            _ => (StatusCode::OK, axum::Json(json!({}))),
        }
    }
    let arrived = Arrived::default();
    let app = axum::Router::new()
        .route("/3/device/{device}", post(take))
        .with_state(arrived.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, arrived)
}

const PHONE: &str = "aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000";
const DEAD: &str = "dead0000aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000";
const BUSY: &str = "b0550000aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000aaaa0000";

async fn world(chat: &str) -> (World, Arrived) {
    let w = World::new(&[chat], Some(4)).await;
    let (url, arrived) = apple().await;
    w.engine.apns().pretend(&url);
    w.engine.set_push_key(&w.ann, Some(TEST_KEY)).await.unwrap();
    w.set("apns.key_id", json!("ABC123DEFG")).await;
    w.set("apns.team_id", json!("DEF123GHIJ")).await;
    w.set("apns.topic", json!("com.example.app")).await;
    (w, arrived)
}

impl World {
    async fn device(&self, actor: &Actor, token: &str) -> Uuid {
        let saved = self.engine.save_device(actor, None, token, false, "Phone");
        saved.await.unwrap().id
    }

    async fn prefer(&self, actor: &Actor, key: &str, value: Value) {
        let target = Target::user(actor.user_id.unwrap());
        let set = self.settings.set(actor, &target, key, Some(value), false);
        set.await.unwrap();
    }

    /// The newest one, once it is settled and is about this.
    async fn told(&self, actor: &Actor, event: &str, title: &str) -> Notification {
        for _ in 0..600 {
            let all = self.engine.notifications(actor, None, 1).await.unwrap();
            if let Some(n) = all.into_iter().next()
                && (n.event.as_str(), n.title.as_str()) == (event, title)
                && (n.state != "pending" || n.attempts > 0)
            {
                return n;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let all = self.engine.notifications(actor, None, 5).await.unwrap();
        panic!("not told: {all:?}");
    }
}

#[tokio::test]
async fn answers_are_told_with_as_much_as_the_user_wants() {
    let (w, arrived) = world("echo").await;
    let bob = &w.bob;
    w.device(bob, PHONE).await;
    let run = w.ask(bob, "red fish").await;
    assert_eq!(
        w.told(bob, "response_finished", "red fish").await.state,
        "sent"
    );
    let (device, quiet, body) = arrived.lock().unwrap().pop().unwrap();
    assert_eq!((device.as_str(), quiet), (PHONE, false));
    // Nothing of the content reaches Apple unless the user wants that.
    assert!(!body.to_string().contains("fish"), "{body}");
    assert_eq!(body["secret"]["chat_id"], json!(run.chat_id));

    w.prefer(bob, "notifications.show_content", json!(true))
        .await;
    w.prefer(bob, "notifications.quiet_hours", json!("00:00-23:59"))
        .await;
    w.ask(bob, "blue fish").await;
    w.told(bob, "response_finished", "blue fish").await;
    let (_, _, body) = arrived.lock().unwrap().pop().unwrap();
    assert_eq!(body["aps"]["alert"]["title"], "blue fish");
    let quiet = secret_settings::is_quiet(
        &json!("00:00-23:59"),
        &w.engine.time_zone(bob, None).await.unwrap(),
        time::OffsetDateTime::now_utc(),
    );
    assert_eq!(body["aps"]["interruption-level"] == "passive", quiet);

    w.prefer(bob, "notifications.response_finished", json!(false))
        .await;
    w.ask(bob, "green fish").await;
    assert_eq!(
        w.told(bob, "response_finished", "green fish").await.state,
        "unsent"
    );
    assert!(arrived.lock().unwrap().is_empty());
    // Only their own.
    assert!(
        w.engine
            .notifications(&w.ann, None, 9)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn devices_come_and_go() {
    let (w, arrived) = world("echo").await;
    let (ann, bob) = (&w.ann, &w.bob);
    for bad in ["", "abc", &"g".repeat(64)] {
        assert!(
            w.engine
                .save_device(bob, None, bad, false, "x")
                .await
                .is_err()
        );
    }
    let first = w.device(bob, PHONE).await;
    assert_eq!(w.device(bob, PHONE).await, first);
    w.device(bob, DEAD).await;
    w.device(bob, BUSY).await;
    w.ask(bob, "hello").await;
    let n = w.told(bob, "response_finished", "hello").await;
    // The dead one is forgotten, and the busy one is tried again later.
    assert_eq!((n.state.as_str(), n.sent_to.len()), ("pending", 1));
    assert_eq!(w.engine.devices(bob).await.unwrap().len(), 2);
    let soon = "UPDATE notifications SET next_at = now()";
    let mut tx = secret_db::begin_system(&w.db.app).await.unwrap();
    sqlx::query(soon).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    wait(async || {
        let all = w.engine.notifications(bob, None, 1).await.unwrap();
        all[0].state == "sent" && all[0].sent_to.len() == 2
    })
    .await;
    let count = |token: &str| {
        let arrived = arrived.lock().unwrap();
        arrived.iter().filter(|(d, ..)| d == token).count()
    };
    assert_eq!((count(PHONE), count(DEAD), count(BUSY)), (1, 1, 2));

    // Someone else signs in on that phone.
    let theirs = w.device(ann, PHONE).await;
    assert_ne!(theirs, first);
    assert_eq!(w.engine.devices(bob).await.unwrap().len(), 1);
    assert!(w.engine.delete_device(bob, theirs).await.is_err());
    w.engine.test_device(ann, theirs).await.unwrap();
    w.engine.delete_device(ann, theirs).await.unwrap();
    assert!(w.engine.test_device(ann, theirs).await.is_err());

    // The key can be replaced and removed, and must be one.
    assert!(w.engine.set_push_key(ann, Some("no key")).await.is_err());
    assert!(w.engine.push_status().await.unwrap().missing.is_empty());
    w.engine.set_push_key(ann, None).await.unwrap();
    assert_eq!(w.engine.push_status().await.unwrap().missing, ["the key"]);
    w.ask(bob, "off").await;
    assert_eq!(
        w.told(bob, "response_finished", "off").await.state,
        "unsent"
    );
}

#[tokio::test]
async fn admins_hear_of_sign_ups_and_users_of_what_waits_for_them() {
    let (w, arrived) = world("caller").await;
    let ann = &w.ann;
    w.device(ann, PHONE).await;
    let user_id = Uuid::now_v7();
    let mut tx = secret_db::begin_system(&w.db.app).await.unwrap();
    let (role, status) = (secret_types::Role::User, secret_types::UserStatus::Pending);
    secret_db::users::insert(&mut tx, user_id, "zoe", "Zoe", role, status)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let told = w.told(ann, "sign_up", "New sign-up").await;
    assert_eq!(
        (told.state.as_str(), told.body.as_str()),
        ("sent", "Zoe (zoe) waits to be let in.")
    );
    assert!(
        w.engine
            .notifications(&w.bob, None, 9)
            .await
            .unwrap()
            .is_empty()
    );

    let run = call("run_command", json!({ "command": "echo hi" }));
    // Its title is what was asked.
    let run = (w.ask(ann, &run).await, run);
    w.reaches(ann, &run.0, "waiting").await;
    let told = w.told(ann, "waiting", &run.1).await;
    assert_eq!(
        (told.state.as_str(), told.body.as_str()),
        ("sent", "It asks to use run_command.")
    );
    w.engine.stop(ann, run.0.run_id.unwrap()).await.unwrap();

    arrived.lock().unwrap().clear();
    let say = call(
        "notify",
        json!({ "title": "Tea", "message": "It is ready." }),
    );
    let done = w.ask(ann, &say).await;
    w.reaches(ann, &done, "complete").await;
    wait(async || arrived.lock().unwrap().len() == 2).await;
    let all = w.engine.notifications(ann, None, 9).await.unwrap();
    let tea = all.iter().find(|n| n.event == "assistant").unwrap();
    assert_eq!(
        (tea.title.as_str(), tea.body.as_str()),
        ("Tea", "It is ready.")
    );
    // Stopping something oneself is no news.
    let runs: Vec<_> = all
        .iter()
        .filter(|n| n.event == "response_finished")
        .collect();
    assert_eq!(runs.len(), 1);
}
