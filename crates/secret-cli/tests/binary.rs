//! Runs the real `secret` binary.

use std::process::{Output, Stdio};
use std::time::Duration;

use secret_db::begin;
use secret_db::settings::{Target, write};
use secret_db::testing::TestDb;
use secret_models::testing::{KEY, MockServer};
use secret_types::Actor;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};

/// The operating system clears its temporary folder.
fn key_file(db: &TestDb) -> std::path::PathBuf {
    let name = db.app_url.rsplit('/').next().unwrap();
    std::env::temp_dir().join(format!("{name}.key"))
}

fn secret(db: &TestDb, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_secret"));
    command
        .args(args)
        .env("SECRET_DATABASE_URL", &db.app_url)
        .env("SECRET_OWNER_DATABASE_URL", &db.owner_url)
        // Never touch the real one.
        .env("SECRET_CONFIG", "/nonexistent/secret.json")
        .env("SECRET_MASTER_KEY_FILE", key_file(db))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn output(mut command: Command) -> Output {
    tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .expect("command hung")
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Starts the server on a free port and returns its URL.
async fn start(db: &TestDb, args: &[&str]) -> (Child, String) {
    let args = [&["serve", "--port", "0"], args].concat();
    let mut child = secret(db, &args).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line())
        .await
        .expect("server did not start")
        .unwrap()
        .expect("server exited early");
    let url = line.rsplit(' ').next().unwrap().to_owned();
    assert!(url.starts_with("http://127.0.0.1:"), "{line}");
    // Keep the pipe open, or the server's next print would fail.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    (child, url)
}

#[tokio::test]
async fn migrate_serve_status_and_clean_shutdown() {
    let db = TestDb::unmigrated().await;
    let refused = output(secret(&db, &["serve", "--port", "0"])).await;
    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("secret migrate"),
        "{}",
        stderr(&refused)
    );

    assert!(output(secret(&db, &["migrate"])).await.status.success());
    let (mut child, url) = start(&db, &[]).await;
    assert!(
        output(secret(&db, &["status", "--url", &url]))
            .await
            .status
            .success()
    );
    let locked = reqwest::get(format!("{url}/v1/settings")).await.unwrap();
    assert_eq!(locked.status(), 401);

    let pid = child.id().unwrap().to_string();
    Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .await
        .unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
    assert!(exit.expect("did not shut down").unwrap().success());
    assert!(
        !output(secret(&db, &["status", "--url", &url]))
            .await
            .status
            .success()
    );
}

#[tokio::test]
async fn log_level_changes_without_a_restart() {
    let db = TestDb::new().await;
    let (mut child, url) = start(&db, &["--dev"]).await;
    let client = reqwest::Client::new();
    let probe = async |name: &str| {
        client.get(format!("{url}/{name}")).send().await.unwrap();
    };

    probe("before").await;
    let response = client
        .put(format!("{url}/v1/settings/logging.level?scope=system"))
        .json(&json!({ "value": "debug" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["needs_restart"], json!(false));
    // The change is applied by a background task just after the response.
    tokio::time::sleep(Duration::from_millis(500)).await;
    probe("after").await;

    child.start_kill().unwrap();
    let mut log = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut log)
        .await
        .unwrap();
    assert!(!log.contains("/before"), "{log}");
    assert!(log.contains("/after"), "{log}");
}

#[tokio::test]
async fn unsafe_configurations_are_refused() {
    let db = TestDb::new().await;

    // A role that ignores row-level security.
    let admin = std::env::var("SECRET_TEST_ADMIN_URL")
        .unwrap_or_else(|_| "postgres://localhost/postgres".into());
    let mut command = secret(&db, &["serve", "--port", "0"]);
    command.env("SECRET_DATABASE_URL", admin);
    let result = output(command).await;
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains("row-level security"),
        "{}",
        stderr(&result)
    );

    // Development mode on a public address.
    let user = db.add_user("alice").await;
    let mut tx = begin(&db.app, &Actor::admin(user)).await.unwrap();
    let address = json!("0.0.0.0");
    write(
        &mut tx,
        "server.bind_address",
        &Target::SYSTEM,
        None,
        Some(&address),
        None,
        None,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let result = output(secret(&db, &["serve", "--dev", "--port", "0"])).await;
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains("refuses to listen"),
        "{}",
        stderr(&result)
    );
}

#[tokio::test]
async fn doctor_reports_problems_in_its_exit_code() {
    let db = TestDb::unmigrated().await;
    let result = output(secret(&db, &["doctor"])).await;
    assert!(!result.status.success());
    let text = String::from_utf8_lossy(&result.stdout).into_owned();
    assert!(text.contains("FAILED  migrations"), "{text}");
}

#[tokio::test]
async fn accounts_can_be_managed_from_the_command_line() {
    let db = TestDb::new().await;
    let text = async |args: &[&str]| {
        let result = output(secret(&db, args)).await;
        assert!(result.status.success(), "{args:?}: {}", stderr(&result));
        String::from_utf8(result.stdout).unwrap()
    };
    assert!(
        text(&["setup-code"])
            .await
            .contains("http://localhost:8420/register#code=")
    );
    db.add_user("alice").await;
    assert!(text(&["setup-code"]).await.contains("already exists"));

    text(&["users", "suspend", "alice"]).await;
    assert!(text(&["users", "list"]).await.contains("suspended"));
    text(&["users", "reactivate", "ALICE"]).await;
    text(&["users", "role", "alice", "admin"]).await;
    assert!(
        text(&["users", "recover", "alice"])
            .await
            .contains("Recovery code for alice: ")
    );

    for (args, problem) in [
        (&["users", "suspend", "alice"][..], "no active admin"),
        (&["users", "delete", "alice"], "--yes"),
        (&["users", "approve", "nobody"], "no such user"),
        (&["onboard"], "needs a terminal"),
    ] {
        let result = output(secret(&db, args)).await;
        assert!(!result.status.success(), "{args:?}");
        assert!(stderr(&result).contains(problem), "{}", stderr(&result));
    }
}

#[tokio::test]
async fn settings_can_be_changed_from_the_command_line() {
    let db = TestDb::new().await;
    let run = async |args: &[&str]| {
        let result = output(secret(&db, &[&["settings"], args].concat())).await;
        let text = String::from_utf8(result.stdout.clone()).unwrap() + &stderr(&result);
        (result.status.success(), text)
    };
    // All digits, but still text.
    for id in ["ABCDE12345", "1234567890"] {
        assert!(run(&["set", "apns.key_id", id]).await.0);
        let (_, list) = run(&["list"]).await;
        assert!(list.contains(&format!("\"{id}\"")), "{list}");
    }
    assert!(run(&["reset", "apns.key_id"]).await.0);
    assert!(!run(&["list"]).await.1.contains("1234567890"));

    for (args, problem) in [
        (&["set", "apns.key_id", "short"][..], "10 capital letters"),
        (&["set", "nothing", "1"], "no setting named"),
        (&["set", "auth.allow_sign_ups", "false"], "--yes"),
    ] {
        let (ok, text) = run(args).await;
        assert!(!ok && text.contains(problem), "{args:?}: {text}");
    }
    assert!(
        run(&["set", "auth.allow_sign_ups", "false", "--yes"])
            .await
            .0
    );
    assert!(
        run(&["set", "server.port", "9000"])
            .await
            .1
            .contains("Restart")
    );
}

/// Kills the server in the middle of an answer, then starts it again.
#[tokio::test]
async fn chats_survive_a_crash_and_a_polite_stop() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let client = reqwest::Client::new();
    let send = async |method: &str, url: String, body: Value| -> Value {
        let method = method.parse().unwrap();
        let reply = client
            .request(method, url)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert!(reply.status().is_success(), "{}", reply.status());
        let text = reply.text().await.unwrap();
        serde_json::from_str(&text).unwrap_or(Value::Null)
    };
    let (mut child, url) = start(&db, &["--dev"]).await;
    let endpoint =
        json!({ "name": "m", "base_url": mock.url, "api_key": KEY, "max_concurrent": 1 });
    let endpoint = send("POST", format!("{url}/v1/endpoints"), endpoint).await;
    let id = endpoint["id"].as_str().unwrap();
    send("POST", format!("{url}/v1/endpoints/{id}/test"), Value::Null).await;
    let models = send("GET", format!("{url}/v1/models"), Value::Null).await;
    let slow = models["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "slow");
    let slow = json!({ "models": [slow.unwrap()["id"]] });
    send("PUT", format!("{url}/v1/model-roles/chat"), slow).await;
    let first = send("POST", format!("{url}/v1/chats"), json!({ "text": "1" })).await;
    let second = send("POST", format!("{url}/v1/chats"), json!({ "text": "2" })).await;

    let events = |url: &str, run: &Value| {
        format!("{url}/v1/runs/{}/events", run["run_id"].as_str().unwrap())
    };
    let read_until = async |url: String, wanted: &str| {
        let mut reply = client.get(url).send().await.unwrap();
        let mut seen = String::new();
        let all = async {
            while let Ok(Some(chunk)) = reply.chunk().await {
                seen.push_str(&String::from_utf8_lossy(&chunk));
                if !wanted.is_empty() && seen.contains(wanted) {
                    break;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), all)
            .await
            .expect("no end");
        seen
    };
    read_until(events(&url, &first), "tick").await;
    child.kill().await.unwrap();

    let (mut child, url) = start(&db, &["--dev"]).await;
    let seen = read_until(events(&url, &first), "").await;
    assert!(
        seen.contains("tick") && seen.contains("\"status\":\"interrupted\""),
        "{seen}"
    );
    // The one that was waiting goes ahead, and a stop does not wait for it.
    read_until(events(&url, &second), "tick").await;
    let follower = read_until(events(&url, &second), "");
    let pid = child.id().unwrap().to_string();
    let stop = async {
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), child.wait()).await
    };
    let (seen, exit) = tokio::join!(follower, stop);
    assert!(exit.expect("did not shut down").unwrap().success());
    assert!(seen.contains("\"status\":\"interrupted\""), "{seen}");
}

#[tokio::test]
async fn a_missing_master_key_is_noticed_not_replaced() {
    let db = TestDb::new().await;
    let (mut child, url) = start(&db, &["--dev"]).await;
    let endpoint = json!({ "name": "m", "base_url": "https://example.com/v1", "api_key": KEY });
    let client = reqwest::Client::new();
    let reply = client
        .post(format!("{url}/v1/endpoints"))
        .json(&endpoint)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 201);
    child.kill().await.unwrap();
    std::fs::remove_file(key_file(&db)).unwrap();
    let doctor = output(secret(&db, &["doctor"])).await;
    assert!(!doctor.status.success());
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("FAILED  master key: missing"));
    let refused = output(secret(&db, &["serve", "--port", "0"])).await;
    assert!(
        stderr(&refused).contains("master key is missing"),
        "{}",
        stderr(&refused)
    );
    assert!(!key_file(&db).exists());
}

#[tokio::test]
async fn a_document_that_crashes_its_reader_harms_nothing_else() {
    use secret_files::documents::worker;
    worker::use_program(env!("CARGO_BIN_EXE_secret").into());
    let content = worker::read(b"hello".to_vec()).await.unwrap();
    assert_eq!(content.sections[0].1, "hello");

    // A form that draws itself, forever.
    let objects = [
        "<</Type/Catalog/Pages 2 0 R>>",
        "<</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 9 9]>>",
        "<</Type/Page/Parent 2 0 R/Contents 4 0 R/Resources 5 0 R>>",
        "<</Length 5>>stream\n/F Do\nendstream",
        "<</XObject<</F 6 0 R>>>>",
        "<</Type/XObject/Subtype/Form/BBox[0 0 9 9]/Resources 5 0 R/Length 5>>stream\n/F Do\nendstream",
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut table = String::from("xref\n0 7\n0000000000 65535 f \n");
    for (i, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", pdf.len());
        pdf += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let start = pdf.len();
    pdf += &format!("{table}trailer\n<</Size 7/Root 1 0 R>>\nstartxref\n{start}\n%%EOF");
    let result = worker::read(pdf.into_bytes()).await;
    println!("{:?}", result.map(|c| c.sections));
    assert!(worker::read(b"still here".to_vec()).await.is_ok());
}

/// Takes a minute: `cargo test -p secret-cli -- --ignored`.
#[tokio::test]
#[ignore]
async fn a_page_that_takes_forever_is_given_up() {
    use secret_files::documents::worker;
    worker::use_program(env!("CARGO_BIN_EXE_secret").into());
    let page = "<div>".repeat(400_000);
    let error = worker::read_page(page.into(), "").await.unwrap_err();
    assert!(error.to_string().contains("too long"), "{error}");
}

#[tokio::test]
async fn the_push_key_is_imported_encrypted_and_can_be_replaced() {
    let db = TestDb::new().await;
    let folder = std::env::temp_dir().join(format!("secret-push-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("AuthKey_ABC123DEFG.p8");
    std::fs::write(&file, secret_push::TEST_KEY).unwrap();
    let path = file.to_str().unwrap();
    let run = async |args: &[&str]| {
        let done = output(secret(&db, args)).await;
        let text = [done.stdout, done.stderr].concat();
        (done.status.success(), String::from_utf8(text).unwrap())
    };
    for _ in 0..2 {
        let (ok, text) = run(&["push", "import-key", path]).await;
        assert!(
            ok && text.contains("apns.key_id is now ABC123DEFG"),
            "{text}"
        );
        assert!(text.contains("Missing: apns.team_id, apns.topic") && !text.contains("PRIVATE"));
    }
    let mut tx = secret_db::begin_system(&db.app).await.unwrap();
    let sealed = secret_db::notifications::server_secret(&mut tx, "apns.key").await;
    let sealed = sealed.unwrap().unwrap().0;
    assert!(!String::from_utf8_lossy(&sealed).contains("PRIVATE"));
    drop(tx);

    // Without the key it is encrypted with, a new one would hide the loss.
    std::fs::rename(key_file(&db), folder.join("away")).unwrap();
    let (ok, text) = run(&["push", "status"]).await;
    assert!(!ok, "{text}");
    std::fs::rename(folder.join("away"), key_file(&db)).unwrap();

    std::fs::write(&file, "not a key").unwrap();
    assert!(!run(&["push", "import-key", path]).await.0);
    let (ok, text) = run(&["push", "remove-key"]).await;
    assert!(ok && text.contains("Missing: the key"), "{text}");
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Passes everything on to Postgres while it is switched on.
async fn proxy(to: String) -> (u16, tokio::sync::watch::Sender<bool>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (switch, on) = tokio::sync::watch::channel(true);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let (mut on, to) = (on.clone(), to.clone());
            tokio::spawn(async move {
                if !*on.borrow() {
                    return;
                }
                let mut server = tokio::net::TcpStream::connect(to).await.unwrap();
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
                    _ = on.wait_for(|on| !on) => {}
                }
            });
        }
    });
    (port, switch)
}

/// Takes Postgres away in the middle of an answer, and brings it back.
#[tokio::test]
async fn an_outage_of_postgres_is_survived() {
    let (mut db, mock) = (TestDb::new().await, MockServer::start().await);
    let direct = db.app_url.clone();
    let mut url = reqwest::Url::parse(&db.app_url).unwrap();
    let real = format!("{}:{}", url.host_str().unwrap(), url.port().unwrap_or(5432));
    let (port, switch) = proxy(real).await;
    url.set_host(Some("127.0.0.1")).unwrap();
    url.set_port(Some(port)).unwrap();
    db.app_url = url.into();
    let (mut child, url) = start(&db, &["--dev"]).await;
    let client = reqwest::Client::new();
    let ask = async |method: &str, path: &str, body: Value| -> (u16, Value) {
        let request = client.request(method.parse().unwrap(), format!("{url}{path}"));
        let reply = request.json(&body).send().await.unwrap();
        let status = reply.status().as_u16();
        (status, reply.json().await.unwrap_or(Value::Null))
    };
    let endpoint =
        json!({ "name": "m", "base_url": mock.url, "api_key": KEY, "max_concurrent": 1 });
    let id = ask("POST", "/v1/endpoints", endpoint).await.1["id"].clone();
    ask(
        "POST",
        &format!("/v1/endpoints/{}/test", id.as_str().unwrap()),
        Value::Null,
    )
    .await;
    let models = ask("GET", "/v1/models", Value::Null).await.1;
    let use_model = async |name: &str| {
        let mut all = models["items"].as_array().unwrap().iter();
        let model = all.find(|m| m["name"] == name).unwrap();
        ask(
            "PUT",
            "/v1/model-roles/chat",
            json!({ "models": [model["id"]] }),
        )
        .await;
    };
    use_model("slow").await;
    let cut_off = ask("POST", "/v1/chats", json!({ "text": "1" })).await.1;
    use_model("echo").await;
    let waiting = ask("POST", "/v1/chats", json!({ "text": "2" })).await.1;
    let state = async |run: &Value| {
        let path = format!("/v1/chats/{}", run["chat_id"].as_str().unwrap());
        let chat = ask("GET", &path, Value::Null).await.1;
        chat["messages"][1]["status"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    for _ in 0..100 {
        if state(&cut_off).await == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    switch.send_replace(false);
    assert_eq!(ask("GET", "/health/ready", Value::Null).await.0, 503);
    assert_eq!(ask("GET", "/health/live", Value::Null).await.0, 200);
    tokio::time::sleep(Duration::from_secs(6)).await;
    switch.send_replace(true);
    let mut states = Vec::new();
    for _ in 0..300 {
        states = vec![state(&cut_off).await, state(&waiting).await];
        if states[1] == "complete" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(states[1], "complete", "{states:?}");
    assert!(
        ["failed", "interrupted"].contains(&states[0].as_str()),
        "{states:?}"
    );
    assert_eq!(ask("GET", "/health/ready", Value::Null).await.0, 200);
    // It is still the only server that may use this database.
    let mut claimed = false;
    for _ in 0..100 {
        claimed = secret_db::claim_server(&direct).await.unwrap().is_none();
        if claimed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(claimed);
    child.kill().await.unwrap();
}
