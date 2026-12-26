use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use secret_api::{AppState, AuthMode, router};
use secret_auth::testing::Device;
use secret_auth::{AuthService, SetupCode};
use secret_core::Engine;
use secret_db::settings::Target;
use secret_db::testing::TestDb;
use secret_db::users::ensure_development_user;
use secret_models::ModelService;
use secret_models::testing::{KEY, MODELS, MockServer};
use secret_scheduler::{Load, LoadSource};
use secret_settings::{Registry, SettingsService};
use secret_types::Actor;
use secret_vault::Vault;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

fn app(db: &TestDb, mode: AuthMode) -> Router {
    let settings = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
    app_with_engine(db, settings, mode).0
}

/// An idle machine.
struct NoLoad;

impl LoadSource for NoLoad {
    fn sample(&self) -> Load {
        Load::default()
    }
}

/// The engine does nothing until it is started.
fn app_with_engine(db: &TestDb, settings: SettingsService, mode: AuthMode) -> (Router, Engine) {
    let auth = AuthService::new(db.app.clone(), settings.clone());
    let models = ModelService::new(db.app.clone(), settings.clone(), Vault::from_key(&[7; 32]));
    let engine = Engine::new(
        db.app.clone(),
        settings.clone(),
        models,
        Arc::new(NoLoad),
        std::env::temp_dir().join("secret-api-tests"),
    );
    let state = AppState::new(db.app.clone(), settings, auth, engine.clone(), mode);
    (router(state), engine)
}

async fn dev_app(db: &TestDb) -> Router {
    let user_id = ensure_development_user(&db.app).await.unwrap();
    app(db, AuthMode::Development { user_id })
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).expect("every response is JSON"),
    )
}

async fn call(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost:8420")
        .header("content-type", "application/json");
    let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
    send(app, request.body(body).unwrap()).await
}

#[tokio::test]
async fn health_reveals_nothing_and_reflects_the_database() {
    let db = TestDb::unmigrated().await;
    let app = app(&db, AuthMode::Normal);
    let unavailable = (
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "status": "unavailable" }),
    );
    let ok = (StatusCode::OK, json!({ "status": "ok" }));

    assert_eq!(
        call(&app, "GET", "/health", None).await,
        unavailable,
        "not migrated"
    );
    secret_db::migrate(&db.owner_url).await.unwrap();
    assert_eq!(call(&app, "GET", "/health", None).await, ok);
    assert_eq!(call(&app, "GET", "/health/ready", None).await, ok);

    db.app.close().await;
    assert_eq!(
        call(&app, "GET", "/health/ready", None).await,
        unavailable,
        "database gone"
    );
    assert_eq!(call(&app, "GET", "/health/live", None).await, ok);
}

/// Walks the generated document. Every route outside `setting_routes` and
/// `pages` is registered from it, so a new private route is covered here.
#[tokio::test]
async fn every_route_is_private_unless_listed_here() {
    const PUBLIC: [&str; 12] = [
        "get /health",
        "get /health/live",
        "get /health/ready",
        "get /v1/auth/info",
        "post /v1/auth/recovery/finish",
        "post /v1/auth/recovery/start",
        "post /v1/auth/sign-in/finish",
        "post /v1/auth/sign-in/start",
        "post /v1/auth/sign-up/finish",
        "post /v1/auth/sign-up/start",
        "post /v1/hooks/{token}",
        "post /v1/inbound-email/{token}",
    ];
    let db = TestDb::new().await;
    let app = app(&db, AuthMode::Normal);
    let (_, spec) = call(&app, "GET", "/v1/openapi.json", None).await;
    let mut public = Vec::new();
    let mut operation_ids = std::collections::HashSet::new();
    let mut private = 0;
    for (template, methods) in spec["paths"].as_object().unwrap() {
        let path = template
            .replace("{id}", "00000000-0000-0000-0000-000000000000")
            .replace("{permission}", "settings.read")
            .replace("{role}", "chat")
            .replace("{kind}", "soul")
            .replace("{name}", "anything")
            .replace("{number}", "1");
        for (method, operation) in methods.as_object().unwrap() {
            let id = operation["operationId"].as_str().unwrap();
            assert!(
                operation_ids.insert(id.to_owned()),
                "duplicate operation {id}"
            );
            if operation["security"] == json!([{}]) {
                public.push(format!("{method} {template}"));
                continue;
            }
            let (status, body) = call(
                &app,
                &method.to_uppercase(),
                &path,
                Some(json!({ "value": 1 })),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
            assert_eq!(body["error"]["code"], "unauthenticated");
            private += 1;
            // Clients are made from this description.
            let described = operation["requestBody"].is_object();
            assert!(
                described || !["put", "patch"].contains(&method.as_str()),
                "{method} {path}"
            );
        }
    }
    public.sort();
    assert_eq!(public, PUBLIC);
    assert!(private > 50, "only {private} private routes checked");
}

#[tokio::test]
async fn development_mode_rejects_other_hosts_and_sites() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let cases = [
        (Some("localhost:8420"), None, true),
        (Some("127.0.0.1:8420"), Some("http://localhost:3000"), true),
        (Some("[::1]:8420"), None, true),
        (Some("evil.example"), None, false),
        (Some("localhost.evil.example"), None, false),
        (Some("localhost:8420"), Some("https://evil.example"), false),
        (Some("localhost:8420"), Some("null"), false),
        (None, None, false),
    ];
    for (host, origin, allowed) in cases {
        let mut request = Request::builder().uri("/v1/settings");
        if let Some(host) = host {
            request = request.header("host", host);
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let (status, _) = send(&app, request.body(Body::empty()).unwrap()).await;
        assert_eq!(status == StatusCode::OK, allowed, "{host:?} {origin:?}");
    }
}

#[tokio::test]
async fn settings_can_be_read_changed_reset_and_undone() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let path = "/v1/settings/api.default_page_size";
    let read = async || {
        let (_, body) = call(&app, "GET", path, None).await;
        (
            body["value"].clone(),
            body["source"].as_str().unwrap().to_owned(),
        )
    };
    let put = async |scope: &str, value: i64| {
        let path = format!("{path}?scope={scope}");
        let (status, body) = call(&app, "PUT", &path, Some(json!({ "value": value }))).await;
        assert_eq!(status, StatusCode::OK);
        body["change_id"].as_str().unwrap().to_owned()
    };

    assert_eq!(read().await, (json!(50), "default".into()));
    put("system", 2).await;
    assert_eq!(read().await, (json!(2), "system".into()));
    let change = put("user", 3).await;
    assert_eq!(read().await, (json!(3), "user".into()));

    let (status, _) = call(
        &app,
        "POST",
        &format!("/v1/setting-changes/{change}/undo"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read().await, (json!(2), "system".into()));

    // The page size now in effect is 2, and there are 3 changes.
    let (_, first) = call(&app, "GET", "/v1/setting-changes", None).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    assert_eq!(first["items"][0]["undo_of"], json!(change));
    let cursor = first["next_cursor"].as_str().unwrap();
    let (_, last) = call(
        &app,
        "GET",
        &format!("/v1/setting-changes?cursor={cursor}"),
        None,
    )
    .await;
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["next_cursor"], json!(null));

    call(&app, "DELETE", &format!("{path}?scope=system"), None).await;
    assert_eq!(read().await, (json!(50), "default".into()));
}

#[tokio::test]
async fn bad_requests_get_consistent_errors() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let bind = "/v1/settings/server.bind_address?scope=system";
    let cases = [
        ("GET", "/nope", None, 404, "not_found"),
        ("POST", "/v1/settings", None, 405, "method_not_allowed"),
        (
            "PUT",
            bind,
            Some(json!({ "value": "0.0.0.0" })),
            409,
            "confirmation_required",
        ),
        (
            "PUT",
            bind,
            Some(json!({ "value": "nonsense" })),
            422,
            "invalid_value",
        ),
        ("PUT", bind, Some(json!({})), 422, "invalid_request"),
        ("PUT", bind, None, 400, "invalid_request"),
        (
            "DELETE",
            "/v1/settings/server.port",
            None,
            422,
            "invalid_request",
        ),
        (
            "DELETE",
            "/v1/settings/server.port?scope=chat",
            None,
            422,
            "invalid_request",
        ),
        (
            "DELETE",
            "/v1/settings/server.port?scope=user",
            None,
            422,
            "wrong_scope",
        ),
        (
            "GET",
            "/v1/setting-changes?limit=0",
            None,
            422,
            "invalid_request",
        ),
        (
            "GET",
            "/v1/setting-changes?cursor=x",
            None,
            422,
            "invalid_request",
        ),
        (
            "POST",
            "/v1/setting-changes/not-a-uuid/undo",
            None,
            400,
            "invalid_request",
        ),
    ];
    for (method, path, body, status, code) in cases {
        let (got, response) = call(&app, method, path, body).await;
        assert_eq!(
            (got.as_u16(), &response["error"]["code"]),
            (status, &json!(code)),
            "{method} {path}"
        );
    }

    let confirmed = json!({ "value": "0.0.0.0", "confirm": true });
    let (status, body) = call(&app, "PUT", bind, Some(confirmed)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["needs_restart"], json!(true));
}

#[tokio::test]
async fn openapi_covers_every_setting_and_has_no_dangling_references() {
    let db = TestDb::new().await;
    let (_, spec) = call(&app(&db, AuthMode::Normal), "GET", "/v1/openapi.json", None).await;
    for def in Registry::builtin().iter() {
        let path = &spec["paths"][format!("/v1/settings/{}", def.key)];
        assert!(
            ["get", "put", "delete"].iter().all(|m| path[m].is_object()),
            "{}",
            def.key
        );
    }
    let text = spec.to_string();
    for reference in text.split("\"#/components/schemas/").skip(1) {
        let name = reference.split('"').next().unwrap();
        assert!(
            spec["components"]["schemas"][name].is_object(),
            "missing schema {name}"
        );
    }
}

/// Sends a request with a bearer token.
async fn as_user(
    app: &Router,
    token: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost:8420")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
        .unwrap();
    send(app, request).await
}

async fn sign_up(app: &Router, handle: &str, code: Option<&str>) -> (Device, Value) {
    let request = json!({ "handle": handle, "setup_code": code });
    let (status, start) = call(app, "POST", "/v1/auth/sign-up/start", Some(request)).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let mut device = Device::new("http://localhost:8420");
    let credential = device.register(serde_json::from_value(start["options"].clone()).unwrap());
    let answer = json!({ "ceremony_id": start["ceremony_id"], "credential": credential });
    let (status, result) = call(app, "POST", "/v1/auth/sign-up/finish", Some(answer)).await;
    assert_eq!(status, StatusCode::CREATED, "{result}");
    (device, result)
}

async fn setup_code(db: &TestDb) -> String {
    let settings = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
    let auth = AuthService::new(db.app.clone(), settings);
    match auth.new_setup_code().await.unwrap() {
        SetupCode::New(code) => code,
        SetupCode::NotNeeded => panic!("setup is already done"),
    }
}

#[tokio::test]
async fn a_person_can_sign_up_be_approved_and_manage_their_account() {
    let db = TestDb::new().await;
    let app = app(&db, AuthMode::Normal);
    let info = call(&app, "GET", "/v1/auth/info", None).await.1;
    assert_eq!(info, json!({ "setup_needed": true, "sign_ups_open": true }));
    let (_, admin) = sign_up(&app, "alice", Some(&setup_code(&db).await)).await;
    let admin = admin["session_token"].as_str().unwrap();

    let (_, bob) = sign_up(&app, "bob", None).await;
    assert_eq!(bob["session_token"], json!(null));
    let id = bob["user"]["id"].as_str().unwrap();
    let (_, pending) = as_user(&app, admin, "GET", "/v1/users?status=pending", None).await;
    assert_eq!(pending["items"][0]["id"], json!(id));
    let approve = format!("/v1/users/{id}/approve");
    let (status, approved) = as_user(&app, admin, "POST", &approve, None).await;
    assert_eq!(
        (status, &approved["status"]),
        (StatusCode::OK, &json!("active"))
    );

    // Bob gets in with a recovery code.
    let request = json!({ "handle": "bob", "recovery_code": bob["recovery_codes"][0] });
    let (_, start) = call(&app, "POST", "/v1/auth/recovery/start", Some(request)).await;
    let mut device = Device::new("http://localhost:8420");
    let credential = device.register(serde_json::from_value(start["options"].clone()).unwrap());
    let answer = json!({ "ceremony_id": start["ceremony_id"], "credential": credential });
    let (_, recovered) = call(&app, "POST", "/v1/auth/recovery/finish", Some(answer)).await;
    let bob = recovered["session_token"].as_str().unwrap();

    // And with his new passkey.
    let (_, start) = call(&app, "POST", "/v1/auth/sign-in/start", None).await;
    let options = serde_json::from_value(start["options"].clone()).unwrap();
    let credential = device.sign_in(options, &credential.raw_id);
    let answer = json!({ "ceremony_id": start["ceremony_id"], "credential": credential });
    let (status, signed_in) = call(&app, "POST", "/v1/auth/sign-in/finish", Some(answer)).await;
    assert_eq!(status, StatusCode::OK, "{signed_in}");

    let (_, me) = as_user(&app, bob, "GET", "/v1/me", None).await;
    assert_eq!(
        me["permissions"],
        json!(["settings.read", "settings.write"])
    );
    for path in ["/v1/users", "/v1/status"] {
        let (status, _) = as_user(&app, bob, "GET", path, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    let system = "/v1/settings/api.default_page_size?scope=system";
    let (status, _) = as_user(&app, bob, "PUT", system, Some(json!({ "value": 5 }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A script with a read-only token.
    let request = json!({ "name": "script", "scopes": ["settings.read"] });
    let (_, token) = as_user(&app, bob, "POST", "/v1/api-tokens", Some(request)).await;
    let token = token["token"].as_str().unwrap();
    assert_eq!(
        as_user(&app, token, "GET", "/v1/settings", None).await.0,
        StatusCode::OK
    );
    let own = "/v1/settings/api.default_page_size?scope=user";
    let (status, _) = as_user(&app, token, "PUT", own, Some(json!({ "value": 5 }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for (method, path) in [
        ("GET", "/v1/passkeys"),
        ("POST", "/v1/passkeys/start"),
        ("POST", "/v1/recovery-codes"),
        ("GET", "/v1/sessions"),
        ("POST", "/v1/api-tokens"),
        ("PUT", "/v1/secrets/SITE_KEY"),
        ("DELETE", "/v1/secrets/SITE_KEY"),
    ] {
        let body = Some(json!({ "name": "x", "scopes": ["settings.read"] }));
        let (status, error) = as_user(&app, token, method, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(error["error"]["code"], "session_required");
    }

    let (_, sessions) = as_user(&app, bob, "GET", "/v1/sessions", None).await;
    let current = sessions["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["current"] == json!(true));
    assert_eq!(current.count(), 1);
    let suspend = format!("/v1/users/{id}/suspend");
    as_user(&app, admin, "POST", &suspend, None).await;
    assert_eq!(
        as_user(&app, bob, "GET", "/v1/me", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, _) = as_user(&app, admin, "DELETE", &format!("/v1/users/{id}"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "deleting needs confirmation");
}

async fn configure(db: &TestDb, key: &str, value: Value) {
    SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()))
        .set(&Actor::CONSOLE, &Target::SYSTEM, key, Some(value), true)
        .await
        .unwrap();
}

#[tokio::test]
async fn attempts_are_limited_per_client() {
    let db = TestDb::new().await;
    configure(&db, "auth.attempts_per_minute", json!(3)).await;
    configure(&db, "server.client_ip_header", json!("cf-connecting-ip")).await;
    let app = app(&db, AuthMode::Normal);
    let attempt = async |peer: &str, header: &str| {
        let peer: std::net::SocketAddr = peer.parse().unwrap();
        let request = Request::builder()
            .method("POST")
            .uri("/v1/auth/sign-in/start")
            .header("cf-connecting-ip", header)
            .extension(axum::extract::ConnectInfo(peer))
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    };
    let tunnel = "127.0.0.1:5000";
    for _ in 0..3 {
        assert_eq!(
            attempt(tunnel, "203.0.113.1").await.status(),
            StatusCode::OK
        );
    }
    let refused = attempt(tunnel, "203.0.113.1").await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let wait: u64 = refused.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=60).contains(&wait));
    assert_eq!(
        attempt(tunnel, "203.0.113.2").await.status(),
        StatusCode::OK
    );

    // A client that is not the proxy cannot pretend to be many people.
    for n in 0..3 {
        let status = attempt("198.51.100.7:5000", &format!("203.0.113.{n}"))
            .await
            .status();
        assert_eq!(status, StatusCode::OK);
    }
    let status = attempt("198.51.100.7:5000", "203.0.113.99").await.status();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // Neither can one that picks new IPv6 addresses from its own network.
    for n in 0..3 {
        attempt(tunnel, &format!("2001:db8:1:1::{n}")).await;
    }
    let status = attempt(tunnel, "2001:db8:1:1:ffff::1").await.status();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn pages_are_locked_down_and_apple_apps_are_linked() {
    let db = TestDb::new().await;
    let app = app(&db, AuthMode::Normal);
    let get = async |path: &str| {
        let request = Request::builder().uri(path).body(Body::empty()).unwrap();
        app.clone().oneshot(request).await.unwrap()
    };
    let page = get("/register").await;
    let policy = page.headers()["content-security-policy"].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none'") && !policy.contains("unsafe"));
    assert_eq!(page.headers()["x-content-type-options"], "nosniff");
    let html = to_bytes(page.into_body(), 1 << 20).await.unwrap();
    let html = String::from_utf8(html.to_vec()).unwrap();
    assert!(!html.contains("style=") && !html.contains("<script>") && !html.contains("onclick"));

    let path = "/.well-known/apple-app-site-association";
    assert_eq!(get(path).await.status(), StatusCode::NOT_FOUND);
    let app_id = "ABCDE12345.com.example.secret";
    configure(&db, "auth.apple_app_ids", json!([app_id])).await;
    let response = get(path).await;
    assert_eq!(response.headers()["content-type"], "application/json");
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body, json!({ "webcredentials": { "apps": [app_id] } }));
}

#[tokio::test]
async fn development_mode_still_checks_tokens_it_is_given() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    assert_eq!(
        as_user(&app, "wrong", "GET", "/v1/me", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (_, me) = call(&app, "GET", "/v1/me", None).await;
    assert_eq!(me["credential"], "development");
    // The development user is not a person: it is not listed, and the first
    // real sign-up still becomes the admin.
    let (_, users) = call(&app, "GET", "/v1/users", None).await;
    assert_eq!(users["items"], json!([]));
    let (_, first) = sign_up(&app, "alice", Some(&setup_code(&db).await)).await;
    assert_eq!(first["user"]["role"], "admin");
}

#[tokio::test]
async fn a_chat_works_from_adding_a_model_to_reading_the_answer() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let user_id = ensure_development_user(&db.app).await.unwrap();
    let settings = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
    let (app, engine) = app_with_engine(&db, settings, AuthMode::Development { user_id });
    engine.start().await.unwrap();
    let ok = async |method: &str, path: &str, body: Value| {
        let (status, reply) = call(&app, method, path, Some(body)).await;
        assert!(status.is_success(), "{method} {path}: {status} {reply}");
        reply
    };
    let ask =
        async |text: &str| call(&app, "POST", "/v1/chats", Some(json!({ "text": text }))).await;

    let (status, body) = ask("too early").await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::CONFLICT, &json!("no_model"))
    );

    // The key can come later, and is never shown.
    let endpoint = json!({ "name": "house", "base_url": mock.url, "shared": true });
    let endpoint = ok("POST", "/v1/endpoints", endpoint).await;
    let path = format!("/v1/endpoints/{}", endpoint["id"].as_str().unwrap());
    let (status, body) = call(&app, "POST", &format!("{path}/test"), None).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::BAD_GATEWAY, &json!("model_server"))
    );
    let changed = ok("PATCH", &path, json!({ "api_key": KEY })).await;
    assert_eq!(changed["has_api_key"], true);
    assert!(!changed.to_string().contains(KEY));
    assert_eq!(
        ok("POST", &format!("{path}/test"), json!(null)).await["models"],
        MODELS.len()
    );

    let models = ok("GET", "/v1/models", json!(null)).await;
    let models = models["items"].as_array().unwrap();
    let echo = &models.iter().find(|m| m["name"] == "echo").unwrap()["id"];
    let role = json!({ "models": [echo], "shared": true });
    let request = Request::put("/v1/model-roles/chat")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(role.to_string()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );

    let started = ok("POST", "/v1/chats", json!({ "text": "hello" })).await;
    let run = format!("/v1/runs/{}/events", started["run_id"].as_str().unwrap());
    let follow = async |last: Option<i32>| {
        let mut request = Request::get(&run).header("host", "localhost");
        if let Some(last) = last {
            request = request.header("last-event-id", last);
        }
        let request = request.body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    };
    let (_, all) = follow(None).await;
    let events: Vec<&str> = all.split("\n\n").filter(|e| !e.is_empty()).collect();
    assert!(
        events[0].contains("id: 1\n") && events[0].contains("event: start\n"),
        "{all}"
    );
    assert!(events.last().unwrap().contains("event: done\n"), "{all}");
    let (_, rest) = follow(Some(2)).await;
    assert_eq!(rest, all[all.find("id: 3\n").unwrap()..]);
    assert_eq!(
        follow(Some(events.len() as i32)).await,
        (StatusCode::NO_CONTENT, String::new())
    );

    let path = format!("/v1/chats/{}", started["chat_id"].as_str().unwrap());
    let chat = ok("GET", &path, json!(null)).await;
    let answer = &chat["messages"][1];
    assert_eq!(
        answer["parts"][1],
        json!({ "type": "text", "text": "You said: hello" })
    );
    assert_eq!(
        (&answer["status"], &chat["active_run_id"]),
        (&json!("complete"), &json!(null))
    );

    // Leaving a field out is not the same as null.
    let changed = ok("PATCH", &path, json!({ "model_id": echo, "pinned": true })).await;
    assert_eq!(
        (&changed["model_id"], &changed["title"]),
        (echo, &json!("hello"))
    );
    assert_eq!(
        &ok("PATCH", &path, json!({ "title": "Hi" })).await["model_id"],
        echo
    );
    assert_eq!(
        ok("PATCH", &path, json!({ "model_id": null })).await["model_id"],
        json!(null)
    );

    for i in 0..3 {
        ok("POST", "/v1/chats", json!({ "title": format!("chat {i}") })).await;
    }
    let mut titles = Vec::new();
    let mut page = "/v1/chats?limit=2".to_owned();
    loop {
        let list = ok("GET", &page, json!(null)).await;
        let items = list["items"].as_array().unwrap();
        titles.extend(
            items
                .iter()
                .map(|c| c["title"].as_str().unwrap().to_owned()),
        );
        match list["next_cursor"].as_str() {
            Some(cursor) => page = format!("/v1/chats?limit=2&cursor={cursor}"),
            None => break,
        }
    }
    assert_eq!(titles, ["chat 2", "chat 1", "chat 0", "Hi"]);

    let found = ok("GET", "/v1/chats/search?q=hello", json!(null)).await;
    let excerpt = found["items"][0]["excerpt"].as_array().unwrap();
    assert!(
        excerpt.contains(&json!({ "text": "hello", "matched": true })),
        "{found}"
    );
    let queue = ok("GET", "/v1/queue", json!(null)).await;
    assert_eq!(
        (&queue["total_waiting"], &queue["load"]["gpu"]),
        (&json!(0), &json!(null))
    );
    let export = ok("GET", &format!("{path}/export"), json!(null)).await;
    assert_eq!(export["format"], "secret.chat.v1");
}

#[tokio::test]
async fn profiles_and_memory_can_be_managed() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let ok = async |method: &str, path: &str, body: Value| {
        let (status, reply) = call_any(&app, method, path, Some(body)).await;
        assert!(status.is_success(), "{method} {path}: {status} {reply}");
        reply
    };
    let fails = async |method: &str, path: &str, body: Value| {
        let (status, reply) = call_any(&app, method, path, Some(body)).await;
        (
            status.as_u16(),
            reply["error"]["code"].as_str().unwrap().to_owned(),
        )
    };
    let none = || json!(null);

    let tools = ok("GET", "/v1/tools", none()).await;
    assert!(tools["items"].as_array().unwrap().len() >= 7);
    let bad = json!({ "name": "work", "tools": ["fly"] });
    assert_eq!(
        fails("POST", "/v1/profiles", bad).await,
        (422, "invalid_value".into())
    );
    let work = json!({ "name": "work", "description": "Office", "tools": ["search_memory"], "uses_global_memory": false });
    let work = ok("POST", "/v1/profiles", work).await;
    let id = work["id"].as_str().unwrap();
    let path = format!("/v1/profiles/{id}");
    assert_eq!(
        fails("POST", "/v1/profiles", json!({ "name": "work" })).await,
        (409, "name_taken".into())
    );
    let changed = ok("PATCH", &path, json!({ "tools": null })).await;
    assert_eq!(
        (&changed["tools"], &changed["description"]),
        (&json!(null), &json!("Office"))
    );

    // Settings: chat, then profile, then user, then system.
    let chat = ok("POST", "/v1/chats", json!({ "profile_id": id })).await;
    let chat_id = chat["chat_id"].as_str().unwrap();
    let setting = "/v1/settings/memory.recall_token_limit";
    let places = [
        "scope=system".to_owned(),
        "scope=user".into(),
        format!("scope=profile&profile_id={id}"),
        format!("scope=chat&chat_id={chat_id}"),
    ];
    for (i, place) in places.iter().enumerate() {
        ok(
            "PUT",
            &format!("{setting}?{place}"),
            json!({ "value": 200 + i }),
        )
        .await;
        let seen = ok("GET", &format!("{setting}?chat_id={chat_id}"), none()).await;
        let scope = ["system", "user", "profile", "chat"][i];
        assert_eq!(
            (&seen["value"], &seen["source"]),
            (&json!(200 + i), &json!(scope))
        );
    }
    assert_eq!(ok("GET", setting, none()).await["value"], 201);
    let all = ok("GET", &format!("/v1/settings?profile_id={id}"), none()).await;
    let seen = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "memory.recall_token_limit")
        .unwrap();
    assert_eq!(seen["value"], 202);
    let nobody = "00000000-0000-0000-0000-000000000000";
    for place in [
        format!("scope=profile&profile_id={nobody}"),
        format!("scope=chat&chat_id={nobody}"),
    ] {
        let got = fails(
            "PUT",
            &format!("{setting}?{place}"),
            json!({ "value": 300 }),
        )
        .await;
        assert_eq!(got, (404, "not_found".into()));
    }
    assert_eq!(
        fails(
            "PUT",
            &format!("{setting}?scope=profile"),
            json!({ "value": 300 })
        )
        .await
        .0,
        422
    );

    let core = format!("/v1/core-memory/soul?profile_id={id}");
    ok("PUT", &core, json!({ "text": "Be brief." })).await;
    ok("PUT", &core, json!({ "text": "Be very brief." })).await;
    let long = json!({ "text": "long ".repeat(5000) });
    assert_eq!(
        fails("PUT", &core, long).await,
        (422, "core_memory_too_long".into())
    );
    let seen = ok("GET", &format!("/v1/core-memory?profile_id={id}"), none()).await;
    assert_eq!(
        (&seen["soul"], &seen["rules"]),
        (&json!("Be very brief."), &json!(""))
    );
    let versions = ok(
        "GET",
        &format!("/v1/core-memory/versions?profile_id={id}&limit=1"),
        none(),
    )
    .await;
    assert_eq!(versions["items"][0]["text"], "Be very brief.");
    assert!(versions["next_cursor"].is_string());

    // A document larger than most request limits.
    let text = "The quick brown fox. ".repeat(150_000);
    let document = json!({ "title": "Foxes", "text": text, "profile_id": id });
    let document = ok("POST", "/v1/memories", document).await;
    assert_eq!(document["characters"], text.trim().len());
    let fact = ok(
        "POST",
        "/v1/memories",
        json!({ "text": "The office is in Oslo", "profile_id": id }),
    )
    .await;
    let fact_id = fact["id"].as_str().unwrap();
    let newer = ok(
        "POST",
        "/v1/memories",
        json!({ "text": "The office is in Bergen", "replaces": fact_id }),
    )
    .await;
    assert_eq!(newer["profile_id"], json!(id));
    let old = ok("GET", &format!("/v1/memories/{fact_id}"), none()).await;
    assert_eq!(old["replaced_by"], newer["id"]);
    let search = async |q: &str| {
        let found = ok(
            "GET",
            &format!("/v1/memories/search?profile_id={id}&source=fact&q={q}"),
            none(),
        )
        .await;
        found["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["text"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(search("office").await, ["The office is in Bergen"]);
    ok("POST", &format!("/v1/memories/{fact_id}/restore"), none()).await;
    assert_eq!(search("oslo").await, ["The office is in Oslo"]);
    ok("DELETE", &format!("/v1/memories/{fact_id}"), none()).await;
    assert!(search("oslo").await.is_empty());
    let list = ok(
        "GET",
        &format!("/v1/memories?profile_id={id}&limit=1"),
        none(),
    )
    .await;
    let next = list["next_cursor"].as_str().unwrap();
    let rest = ok(
        "GET",
        &format!("/v1/memories?profile_id={id}&cursor={next}"),
        none(),
    )
    .await;
    assert_eq!(
        rest["items"][0]["text"].as_str().unwrap().len(),
        500,
        "cut in lists"
    );
    assert!(
        ok("GET", "/v1/memories", none()).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let index = ok("GET", "/v1/memories/index", none()).await;
    assert!(index["pieces"].as_i64().unwrap() > 1000 && index["model_id"].is_null());

    // A copy, and a trip through a file.
    let copy = ok(
        "POST",
        &format!("{path}/duplicate"),
        json!({ "name": "copy", "include_memories": true }),
    )
    .await;
    let file = ok(
        "GET",
        &format!(
            "/v1/profiles/{}/export?include_memories=true",
            copy["profile"]["id"].as_str().unwrap()
        ),
        none(),
    )
    .await;
    assert_eq!(
        (
            &file["soul"],
            &file["settings"]["memory.recall_token_limit"]
        ),
        (&json!("Be very brief."), &json!(202))
    );
    assert_eq!(file["memories"].as_array().unwrap().len(), 2);
    let imported = ok(
        "POST",
        "/v1/profiles/import",
        json!({ "profile": file, "name": "third" }),
    )
    .await;
    let mut broken = file.clone();
    broken["settings"]["server.bind_address"] = json!("0.0.0.0:80");
    let got = fails(
        "POST",
        "/v1/profiles/import",
        json!({ "profile": broken, "name": "fourth" }),
    )
    .await;
    assert_eq!(got.0, 422);
    let names = ok("GET", "/v1/profiles", none()).await;
    let names: Vec<&Value> = names["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["name"])
        .collect();
    assert_eq!(
        names,
        ["work", "copy", "third"],
        "a refused import leaves nothing"
    );
    let third = imported["profile"]["id"].as_str().unwrap();
    ok("DELETE", &format!("/v1/profiles/{third}"), none()).await;

    assert_eq!(
        fails("DELETE", &path, none()).await,
        (409, "profile_has_chats".into())
    );
    assert_eq!(
        ok("GET", &format!("/v1/chats?profile_id={id}"), none()).await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    ok("DELETE", &format!("{path}?delete_chats=true"), none()).await;
    assert!(
        ok("GET", "/v1/chats", none()).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

/// Like `call`, for replies that may be large or empty.
async fn call_any(
    app: &Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost:8420")
        .header("content-type", "application/json")
        .body(
            body.filter(|b| !b.is_null())
                .map_or(Body::empty(), |b| Body::from(b.to_string())),
        )
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 64 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn commands_are_approved_by_people_and_audited() {
    let (db, mock) = (TestDb::new().await, MockServer::start().await);
    let user_id = ensure_development_user(&db.app).await.unwrap();
    let settings = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
    let (app, engine) = app_with_engine(&db, settings, AuthMode::Development { user_id });
    engine.start().await.unwrap();
    let ok = async |method: &str, path: &str, body: Value| {
        let (status, reply) = call_any(&app, method, path, Some(body)).await;
        assert!(status.is_success(), "{method} {path}: {status} {reply}");
        reply
    };
    let none = || Value::Null;
    let endpoint = json!({ "name": "house", "base_url": mock.url, "api_key": KEY, "shared": true });
    let endpoint = ok("POST", "/v1/endpoints", endpoint).await;
    let id = endpoint["id"].as_str().unwrap();
    ok("POST", &format!("/v1/endpoints/{id}/test"), none()).await;
    let models = ok("GET", "/v1/models", none()).await;
    let models = models["items"].as_array().unwrap();
    let caller = &models.iter().find(|m| m["name"] == "caller").unwrap()["id"];
    let role = json!({ "models": [caller], "shared": true });
    ok("PUT", "/v1/model-roles/chat", role).await;

    let text = "call run_command {\"command\":\"echo from the host\"}";
    let started = ok("POST", "/v1/chats", json!({ "text": text })).await;
    let mut asked = json!([]);
    for _ in 0..200 {
        asked = ok("GET", "/v1/approvals", none()).await["items"].clone();
        if asked != json!([]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(asked[0]["tool"], "run_command");
    assert!(
        asked[0]["arguments"]
            .as_str()
            .unwrap()
            .contains("from the host")
    );
    let chat = format!("/v1/chats/{}", started["chat_id"].as_str().unwrap());
    let run = format!("/v1/runs/{}", started["run_id"].as_str().unwrap());
    assert_eq!(ok("GET", &run, none()).await["state"], "waiting");

    // A script cannot decide, nor make rules, whatever its token may do.
    let token = json!({ "name": "script", "scopes": ["settings.read", "settings.write", "system.configure", "host.execute"] });
    let token = ok("POST", "/v1/api-tokens", token).await;
    let token = token["token"].as_str().unwrap();
    let approval = format!("/v1/approvals/{}", asked[0]["id"].as_str().unwrap());
    let rule = json!({ "policy": "allow", "confirm": true });
    for (method, path, body) in [
        ("POST", format!("{approval}/approve"), json!({})),
        ("POST", format!("{approval}/deny"), json!({})),
        ("PUT", "/v1/tool-policies/run_command".into(), rule.clone()),
        ("DELETE", "/v1/tool-policies/run_command".into(), json!({})),
    ] {
        let (status, body) = as_user(&app, token, method, &path, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(body["error"]["code"], "session_required");
    }
    let decided = ok("POST", &format!("{approval}/approve"), json!({})).await;
    assert_eq!(decided["state"], "approved");
    for _ in 0..200 {
        if ok("GET", &run, none()).await["state"] == "complete" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let answer = ok("GET", &chat, none()).await["messages"][1].clone();
    assert!(
        answer["parts"].to_string().contains("from the host"),
        "{answer}"
    );

    let commands = ok("GET", "/v1/commands?running=false", none()).await;
    let command = &commands["items"][0];
    assert_eq!(
        (&command["place"], &command["exit_code"]),
        (&json!("host"), &json!(0))
    );
    let path = format!("/v1/commands/{}", command["id"].as_str().unwrap());
    let output = ok("GET", &format!("{path}/output?offset=5"), none()).await;
    assert_eq!(output, json!({ "text": "the host\n", "next_offset": null }));
    assert_eq!(
        ok("POST", &format!("{path}/stop"), none()).await["state"],
        "ended"
    );

    let log = ok("GET", "/v1/audit-log?action=host", none()).await;
    assert_eq!(log["items"][0]["detail"]["command"], "echo from the host");
    let log = ok("GET", "/v1/audit-log?limit=1", none()).await;
    assert!(log["next_cursor"].is_i64());

    // Rules and custom tools.
    let (status, _) = call(
        &app,
        "PUT",
        "/v1/tool-policies/run_command",
        Some(json!({ "policy": "allow" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    ok("PUT", "/v1/tool-policies/run_command", rule).await;
    let rules = ok("GET", "/v1/tool-policies", none()).await;
    assert_eq!(rules["items"][0]["policy"], "allow");
    ok("DELETE", "/v1/tool-policies/run_command", none()).await;
    let (status, _) = call(
        &app,
        "PUT",
        "/v1/tool-policies/nothing",
        Some(json!({ "policy": "ask" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let tool = json!({ "description": "Adds.", "code": "def run(a, b): return a + b", "parameters": { "type": "object", "properties": { "a": { "type": "integer" }, "b": { "type": "integer" } } } });
    let saved = ok("PUT", "/v1/custom-tools/add", tool.clone()).await;
    assert_eq!(
        (&saved["version"], &saved["author"]),
        (&json!(1), &json!("user"))
    );
    let (status, _) = call(&app, "PUT", "/v1/custom-tools/run_command", Some(tool)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let sum = ok(
        "POST",
        "/v1/custom-tools/add/test",
        json!({ "arguments": { "a": 2, "b": 3 } }),
    )
    .await;
    assert!(sum["output"].as_str().unwrap().starts_with("5\n"), "{sum}");
    ok("DELETE", "/v1/custom-tools/add", none()).await;

    let (status, body) = call(&app, "DELETE", "/v1/sandbox?erase=true", None).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::CONFLICT, &json!("confirmation_required"))
    );
    engine.shut_down().await;
}

#[tokio::test]
async fn files_are_downloads_that_cannot_run_here() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let send = async |method: &str, path: &str, range: Option<&str>, body: &[u8]| {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost");
        if let Some(range) = range {
            request = request.header("range", range);
        }
        let request = request.body(Body::from(body.to_vec())).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, headers, body)
    };
    let page = b"<script>alert(1)</script>";
    let (status, _, made) = send("POST", "/v1/artifacts?name=a%20b.html", None, page).await;
    assert_eq!(status, StatusCode::CREATED);
    let made: Value = serde_json::from_slice(&made).unwrap();
    assert_eq!(
        (&made["version"], &made["media_type"]),
        (&json!(1), &json!("text/html"))
    );
    let path = format!("/v1/artifacts/{}", made["id"].as_str().unwrap());
    let content = format!("{path}/content");

    let (status, headers, body) = send("GET", &content, None, b"").await;
    assert_eq!((status, &body[..]), (StatusCode::OK, &page[..]));
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename*=UTF-8''a%20b.html"
    );
    assert_eq!(
        headers["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["cache-control"], "no-store");
    let (status, _, body) = send("GET", &content, Some("bytes=1-6"), b"").await;
    assert_eq!(
        (status, &body[..]),
        (StatusCode::PARTIAL_CONTENT, &b"script"[..])
    );

    assert_eq!(send("PUT", &content, None, b"two").await.0, StatusCode::OK);
    let (_, _, old) = send("GET", &format!("{content}?version=1"), None, b"").await;
    assert_eq!(&old[..], page);
    let gone = send("GET", &format!("{content}?version=9"), None, b"").await;
    assert_eq!(gone.0, StatusCode::NOT_FOUND);
    let (status, back) = call(
        &app,
        "POST",
        &format!("{path}/restore"),
        Some(json!({ "version": 1 })),
    )
    .await;
    assert_eq!((status, &back["version"]), (StatusCode::OK, &json!(3)));
    let (_, versions) = call(&app, "GET", &format!("{path}/versions"), None).await;
    assert_eq!(versions["items"].as_array().unwrap().len(), 3);
    let (_, storage) = call(&app, "GET", "/v1/storage", None).await;
    assert_eq!(storage["used_bytes"], 2 * page.len() + 3);

    let (status, _, _) = send("POST", "/v1/artifacts?name=..%2Fx", None, b"x").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, page) = call(&app, "GET", "/v1/artifacts?limit=1&search=HTML", None).await;
    assert_eq!(
        (status, &page["items"][0]["name"]),
        (StatusCode::OK, &json!("a b.html"))
    );
    let (status, _) = call(&app, "PATCH", &path, Some(json!({ "name": "c.txt" }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        send("DELETE", &path, None, b"").await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send("GET", &content, None, b"").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn skills_can_be_kept_through_the_api() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let body = json!({ "description": "When writing letters", "instructions": "Be brief." });
    let (status, saved) = call(&app, "PUT", "/v1/skills/letters", Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        (&saved["enabled"], &saved["author"]),
        (&json!(true), &json!("user"))
    );
    let (_, list) = call(&app, "GET", "/v1/skills", None).await;
    assert_eq!(list["items"][0]["name"], "letters");
    assert!(list["items"][0].get("instructions").is_none());
    let (status, _) = call(&app, "PUT", "/v1/skills/No%20Way", Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, one) = call(&app, "GET", "/v1/skills/letters", None).await;
    assert_eq!(one["instructions"], "Be brief.");
    let gone = call_any(&app, "DELETE", "/v1/skills/letters", None).await;
    assert_eq!(gone.0, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, "GET", "/v1/skills/letters", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// As the Cloudflare Email Worker does it: the whole message, with nothing
/// but the address to say whose it is. It counts only 201 as stored.
async fn deliver(app: &Router, url: &str, message: &[u8]) -> StatusCode {
    let path = url.split_once("//").unwrap().1;
    let path = &path[path.find('/').unwrap()..];
    let request = Request::post(path)
        .header("host", "localhost")
        .header("content-type", "message/rfc822")
        .body(Body::from(message.to_vec()))
        .unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn forwarded_mail_is_stored_once_and_can_be_read() {
    const MESSAGE: &str = "From: =?UTF-8?Q?Zo=C3=AB?= <zoe@example.com>\r\nTo: me@example.org\r\n\
        Subject: The =?utf-8?B?cGxhbiDwn5iK?=\r\nDate: Mon, 21 Dec 2026 10:00:00 +0100\r\n\
        MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b1\r\n\r\n\
        --b1\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>See the <b>file</b>.</p><script>x()</script>\r\n\
        --b1\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: base64\r\n\
        Content-Disposition: attachment; filename=\"../../plan.txt\"\r\n\r\naGVsbG8=\r\n--b1--\r\n";
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let (status, made) = call(&app, "POST", "/v1/email-address", None).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let url = made["url"].as_str().unwrap().to_owned();
    let bytes = MESSAGE.as_bytes();

    assert_eq!(deliver(&app, &url, bytes).await, StatusCode::CREATED);
    // Again, because the first answer was lost.
    assert_eq!(deliver(&app, &url, bytes).await, StatusCode::CREATED);
    let (_, list) = call(&app, "GET", "/v1/emails", None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let mail = &list["items"][0];
    assert_eq!(mail["from"], "Zoë <zoe@example.com>");
    assert_eq!(mail["subject"], "The plan 😊");
    let id = mail["id"].as_str().unwrap();
    let (_, mail) = call(&app, "GET", &format!("/v1/emails/{id}"), None).await;
    assert!(
        mail["text"].as_str().unwrap().contains("See the file."),
        "{mail}"
    );
    let attachment = &mail["attachments"][0];
    assert_eq!(attachment["size_bytes"], 5, "{mail}");
    assert!(!attachment["name"].as_str().unwrap().contains('/'));
    for (path, expected) in [("attachments/1", "hello"), ("raw", MESSAGE)] {
        let request = Request::get(format!("/v1/emails/{id}/{path}")).header("host", "localhost");
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let shown = response.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(shown.starts_with("attachment"));
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        assert_eq!(body, expected.as_bytes());
    }
    for (word, count) in [("FILE", 1), ("nothing", 0)] {
        let (_, found) = call(&app, "GET", &format!("/v1/emails?search={word}"), None).await;
        assert_eq!(found["items"].as_array().unwrap().len(), count);
    }

    // What makes no sense is kept too, but not more than there is room for.
    assert_eq!(
        deliver(&app, &url, b"\xff\x00\x01 junk").await,
        StatusCode::CREATED
    );
    assert_eq!(
        deliver(&app, &url, b"").await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let small = json!({ "value": 1 });
    let (status, _) = call(
        &app,
        "PUT",
        "/v1/settings/email.user_limit_mb?scope=system",
        Some(small),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let large = vec![b'x'; 2 << 20];
    assert_eq!(
        deliver(&app, &url, &large).await,
        StatusCode::INSUFFICIENT_STORAGE
    );

    // A new address ends the old one.
    let (_, made) = call(&app, "POST", "/v1/email-address", None).await;
    assert_eq!(deliver(&app, &url, b"late").await, StatusCode::NOT_FOUND);
    let url = made["url"].as_str().unwrap();
    assert_eq!(
        deliver(&app, url, b"Subject: hi\r\n\r\nhi").await,
        StatusCode::CREATED
    );
    let gone = call_any(&app, "DELETE", "/v1/email-address", None).await;
    assert_eq!(gone.0, StatusCode::NO_CONTENT);
    assert_eq!(deliver(&app, url, b"later").await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mcp_servers_can_be_kept_through_the_api() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let path = "/v1/mcp-servers/notes";
    let both = json!({ "command": "true", "url": "https://example.com/mcp" });
    let (status, _) = call(&app, "PUT", path, Some(both)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let body = json!({
        "url": "http://127.0.0.1:1/mcp", "secrets": { "Authorization": "Bearer hidden-value" },
    });
    let (status, saved) = call(&app, "PUT", path, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["secret_names"], json!(["Authorization"]));
    assert_eq!(
        (&saved["allow"], &saved["enabled"]),
        (&json!(false), &json!(true))
    );

    // A server that cannot be reached is kept, with the reason.
    let (status, checked) = call(&app, "POST", &format!("{path}/check"), None).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert!(checked["error"].is_string(), "{checked}");
    let (_, list) = call(&app, "GET", "/v1/mcp-servers", None).await;
    assert!(list.to_string().contains("notes"));
    assert!(!list.to_string().contains("hidden-value"), "{list}");

    // Its keys do not follow it to another address.
    let moved = json!({ "url": "https://elsewhere.example/mcp" });
    let (status, _) = call(&app, "PUT", path, Some(moved)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let finish = json!({ "callback_url": "http://localhost/oauth/callback?code=a&state=b" });
    let (status, _) = call(
        &app,
        "POST",
        &format!("{path}/sign-in/finish"),
        Some(finish),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let gone = call_any(&app, "DELETE", path, None).await;
    assert_eq!(gone.0, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, "GET", path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn schedules_can_be_kept_through_the_api() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let zone = json!({ "value": "Asia/Tokyo" });
    let path = "/v1/settings/general.time_zone?scope=user";
    let (status, _) = call(&app, "PUT", path, Some(zone)).await;
    assert_eq!(status, StatusCode::OK);
    let body = json!({ "name": "Tea", "cron": "0 15 * * *", "text": "Tea!", "answer": false });
    let (status, made) = call(&app, "POST", "/v1/schedules", Some(body.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["time_zone"], "Asia/Tokyo");
    let next = made["next"].as_array().unwrap();
    assert_eq!(next.len(), 5);
    assert!(
        next.iter()
            .all(|t| t.as_str().unwrap().contains("T06:00:00")),
        "{made}"
    );

    let path = format!("/v1/schedules/{}", made["id"].as_str().unwrap());
    let (status, run) = call(&app, "POST", &format!("{path}/run"), None).await;
    assert_eq!(status, StatusCode::CREATED, "{run}");
    let (_, runs) = call(&app, "GET", &format!("{path}/runs"), None).await;
    assert_eq!(runs["items"][0]["manual"], true);
    assert_eq!(runs["items"][0]["chat_id"], run["chat_id"]);

    let mut off = body.clone();
    off["enabled"] = json!(false);
    let (_, off) = call(&app, "PUT", &path, Some(off)).await;
    assert_eq!(off["next"], json!([]));
    for (key, bad) in [
        ("cron", json!("every day")),
        ("cron", json!("0 0 31 2 *")),
        ("time_zone", json!("Mars/Base")),
        ("at", json!("2030-01-01T00:00:00Z")),
        ("overlap", json!("maybe")),
        ("missed", json!("maybe")),
    ] {
        let mut body = body.clone();
        body[key] = bad;
        let (status, _) = call(&app, "POST", "/v1/schedules", Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{key}");
    }
    let gone = call_any(&app, "DELETE", &path, None).await;
    assert_eq!(gone.0, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, "GET", &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn webhooks_can_be_kept_through_the_api() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let body = json!({
        "name": "CI", "text": "Look", "verification": "header", "header": "X-Token", "secret": "open sesame",
    });
    let (status, made) = call(&app, "POST", "/v1/webhooks", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let url = made["url"].as_str().unwrap();
    let send = async |token: &str| {
        let path = &url[url.find("/v1/").unwrap()..];
        let request = Request::post(path)
            .header("host", "localhost")
            .header("x-token", token)
            .body(Body::from("{}"))
            .unwrap();
        app.clone().oneshot(request).await.unwrap().status()
    };
    assert_eq!(send("wrong").await, StatusCode::UNAUTHORIZED);
    assert_eq!(send("open sesame").await, StatusCode::ACCEPTED);

    let path = format!("/v1/webhooks/{}", made["id"].as_str().unwrap());
    let (_, shown) = call(&app, "GET", &path, None).await;
    assert!(shown["url"].is_null() && !shown.to_string().contains("sesame"));
    let (_, page) = call(&app, "GET", &format!("{path}/deliveries"), None).await;
    let first = &page["items"][0];
    assert!(first["headers"]["x-token"].is_null(), "{page}");
    let one = format!("/v1/webhook-deliveries/{}", first["id"].as_str().unwrap());
    let (_, one) = call(&app, "GET", &one, None).await;
    assert_eq!(one["body"], "{}");
    let test = json!({ "body": "hi" });
    let (status, _) = call(&app, "POST", &format!("{path}/test"), Some(test)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    for bad in [
        json!({ "name": "x" }),
        json!({ "name": "x", "text": "t", "verification": "github" }),
        json!({ "name": "x", "code": "print(1)" }),
        json!({ "name": "x", "text": "t", "source": "email", "verification": "github", "secret": "long enough" }),
    ] {
        let (status, _) = call(&app, "POST", "/v1/webhooks", Some(bad.clone())).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    let gone = call_any(&app, "DELETE", &path, None).await;
    assert_eq!(gone.0, StatusCode::NO_CONTENT);
    assert_eq!(send("open sesame").await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn services_can_be_kept_through_the_api() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let body = json!({
        "name": "web", "command": "true", "needs_port": true, "enabled": false, "env": { "KEY": "swordfish" },
    });
    let (status, made) = call(&app, "POST", "/v1/services", Some(body.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["env_names"], json!(["KEY"]));
    assert!(made["port"].as_i64().unwrap() >= 18_000 && !made.to_string().contains("swordfish"));
    let path = format!("/v1/services/{}", made["id"].as_str().unwrap());
    let (_, log) = call(&app, "GET", &format!("{path}/log"), None).await;
    assert_eq!(log["text"], "");
    let (_, list) = call(&app, "GET", "/v1/services", None).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    for bad in [
        body,
        json!({ "name": "No spaces", "command": "true" }),
        json!({ "name": "x", "command": " " }),
        json!({ "name": "x", "command": "true", "health_path": "/" }),
        json!({ "name": "x", "command": "true", "env": { "PORT": "1" } }),
        json!({ "name": "x", "command": "true", "restart": "sometimes" }),
    ] {
        let (status, _) = call(&app, "POST", "/v1/services", Some(bad.clone())).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    let (status, _) = call_any(&app, "POST", &format!("{path}/stop"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call_any(&app, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, "GET", &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn push_is_set_up_through_the_api_and_the_key_never_shown() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let (_, before) = call(&app, "GET", "/v1/push", None).await;
    assert_eq!(before["ready"], false);
    assert_eq!(before["missing"][0], "the key");
    let (status, _) = call(
        &app,
        "PUT",
        "/v1/push/key",
        Some(json!({ "key": "nonsense" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let key = json!({ "key": secret_push::TEST_KEY });
    let (status, _) = call_any(&app, "PUT", "/v1/push/key", Some(key)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, after) = call(&app, "GET", "/v1/push", None).await;
    assert!(!after["key_saved_at"].is_null() && !after.to_string().contains("PRIVATE"));

    let device = json!({ "token": "AB".repeat(32), "name": "Phone", "environment": "sandbox" });
    let (status, device) = call(&app, "POST", "/v1/devices", Some(device)).await;
    assert_eq!(status, StatusCode::OK, "{device}");
    assert_eq!(device["environment"], "sandbox");
    let path = format!("/v1/devices/{}", device["id"].as_str().unwrap());
    // Its IDs are still missing, so nothing goes to Apple.
    let (status, _) = call(&app, "POST", &format!("{path}/test"), None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call_any(&app, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, page) = call(&app, "GET", "/v1/notifications", None).await;
    assert_eq!(page["items"], json!([]));
    let (status, _) = call_any(&app, "DELETE", "/v1/push/key", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn shares_show_files_and_chats_only_as_far_as_allowed() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let post = async |url: &str, password: Option<&str>| {
        let path = &url[url.find("/s/").unwrap()..];
        let builder = Request::builder().uri(path).header("host", "localhost");
        let request = match password {
            None => builder.method("GET").body(Body::empty()),
            Some(p) => builder
                .method("POST")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(format!("password={p}"))),
        };
        let response = app.clone().oneshot(request.unwrap()).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        (
            parts.status,
            parts.headers,
            String::from_utf8(bytes.to_vec()).unwrap(),
        )
    };
    let upload = Request::post("/v1/artifacts?name=evil.html")
        .header("host", "localhost")
        .body(Body::from("<script>alert(1)</script>"))
        .unwrap();
    let made = app.clone().oneshot(upload).await.unwrap();
    assert_eq!(made.status(), StatusCode::CREATED);
    let made = axum::body::to_bytes(made.into_body(), 1 << 20)
        .await
        .unwrap();
    let made: Value = serde_json::from_slice(&made).unwrap();
    let share = json!({ "artifact_id": made["id"], "password": "open sesame", "max_uses": 1 });
    let (status, share) = call(&app, "POST", "/v1/shares", Some(share)).await;
    assert_eq!(status, StatusCode::CREATED, "{share}");
    let url = share["url"].as_str().unwrap();

    // Nothing is told before the password, and looking does not use it up.
    let (status, headers, page) = post(url, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains("Password") && !page.contains("evil"),
        "{page}"
    );
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("default-src 'none'")
    );
    let (status, _, page) = post(url, Some("wrong")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(page.contains("not the password") && !page.contains("evil"));
    let (status, headers, body) = post(url, Some("open+sesame")).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "<script>alert(1)</script>")
    );
    assert!(
        headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    assert!(
        headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("sandbox")
    );
    assert_eq!(
        post(url, Some("open+sesame")).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, all) = call(&app, "GET", "/v1/shares", None).await;
    assert_eq!(
        (&all["items"][0]["uses"], &all["items"][0]["active"]),
        (&json!(1), &json!(false))
    );
    assert!(all["items"][0]["url"].is_null());

    // A chat is a copy, and gone once its link is deleted.
    let id = chat_with(&db, "Say **hello** <script>x</script>").await;
    let (status, preview) = call(&app, "GET", &format!("/v1/chats/{id}/share-preview"), None).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["messages"][0]["role"], "user");
    let (_, share) = call(&app, "POST", "/v1/shares", Some(json!({ "chat_id": id }))).await;
    let url = share["url"].as_str().unwrap();
    call_any(&app, "DELETE", &format!("/v1/chats/{id}"), None).await;
    let (status, _, page) = post(url, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.contains("<strong>hello</strong>") && !page.contains("<script"),
        "{page}"
    );
    let path = format!("/v1/shares/{}", share["id"].as_str().unwrap());
    assert_eq!(
        call_any(&app, "DELETE", &path, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(post(url, None).await.0, StatusCode::NOT_FOUND);
    for bad in [
        json!({}),
        json!({ "chat_id": id, "artifact_id": made["id"] }),
    ] {
        let (status, _) = call(&app, "POST", "/v1/shares", Some(bad)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
}

/// A chat of the development user with one message, without any model.
async fn chat_with(db: &TestDb, text: &str) -> Uuid {
    let mut tx = secret_db::begin_system(&db.app).await.unwrap();
    let user: Uuid = sqlx::query_scalar("SELECT id FROM users")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let (chat, message) = (Uuid::now_v7(), Uuid::now_v7());
    let parts = json!([{ "type": "text", "text": text }]);
    let insert = "INSERT INTO chats (id, user_id, title, title_is_custom, memory, pinned, archived)
        VALUES ($1, $2, 'Greeting', true, true, false, false)";
    sqlx::query(insert)
        .bind(chat)
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
    let insert = "INSERT INTO messages (id, chat_id, user_id, role, status, parts, body)
        VALUES ($1, $2, $3, 'user', 'complete', $4, $5)";
    let message_row = sqlx::query(insert)
        .bind(message)
        .bind(chat)
        .bind(user)
        .bind(parts)
        .bind(text);
    message_row.execute(&mut *tx).await.unwrap();
    let head = "UPDATE chats SET head_message_id = $2 WHERE id = $1";
    sqlx::query(head)
        .bind(chat)
        .bind(message)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    chat
}

#[tokio::test]
async fn secrets_are_kept_but_never_shown() {
    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let path = "/v1/secrets/SITE_KEY";
    let body = json!({ "value": "hidden-value", "description": "for the site" });
    let (status, saved) = call(&app, "PUT", path, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["allow"], json!(false));
    let (status, _) = call(&app, "PUT", path, Some(json!({ "allow": true }))).await;
    assert_eq!(status, StatusCode::OK, "the value may be left out");
    let (_, list) = call(&app, "GET", "/v1/secrets", None).await;
    assert_eq!(list["items"][0]["allow"], json!(true));
    assert!(!(saved.to_string() + &list.to_string()).contains("hidden-value"));
    for (name, value) in [
        ("SITE_KEY", "short"),
        ("PATH", "long enough"),
        ("lower", "long enough"),
    ] {
        let body = Some(json!({ "value": value }));
        let (status, _) = call(&app, "PUT", &format!("/v1/secrets/{name}"), body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{name}");
    }
    let gone = call_any(&app, "DELETE", path, None).await;
    assert_eq!(gone.0, StatusCode::NO_CONTENT);
    let again = call_any(&app, "DELETE", path, None).await;
    assert_eq!(again.0, StatusCode::NOT_FOUND);
}

/// Over a real connection, as nothing else can become a WebSocket.
#[tokio::test]
async fn a_microphone_and_a_speaker_can_be_connected() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let db = TestDb::new().await;
    let app = dev_app(&db).await;
    let mock = MockServer::start().await;
    let ok = async |method: &str, path: &str, body: Value| {
        let (status, body) = call(&app, method, path, Some(body)).await;
        assert!(status.is_success(), "{method} {path}: {body}");
        body
    };
    let endpoint = json!({ "name": "m", "base_url": mock.url, "api_key": KEY, "shared": true });
    let endpoint = ok("POST", "/v1/endpoints", endpoint).await;
    let test = format!("/v1/endpoints/{}/test", endpoint["id"].as_str().unwrap());
    ok("POST", &test, json!(null)).await;

    let word = json!({ "say": "see plus plus", "heard": ["coober netties"] });
    let saved = ok("PUT", "/v1/dictionary/C%2B%2B", word).await;
    assert_eq!(
        (&saved["word"], &saved["author"]),
        (&json!("C++"), &json!("user"))
    );
    let (_, list) = call(&app, "GET", "/v1/dictionary", None).await;
    assert_eq!(list["items"][0]["say"], "see plus plus");

    // Not a WebSocket, and then without a model.
    let (status, body) = call(&app, "GET", "/v1/voice/transcribe", None).await;
    assert!(status.is_client_error());
    assert_eq!(body["error"]["code"], "websocket_required");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(secret_api::serve(listener, app.clone(), async move {
        let _ = stopped.await;
    }));
    let url = format!("ws://{address}/v1/voice/transcribe");
    assert!(tokio_tungstenite::connect_async(&url).await.is_err());

    let models = ok("GET", "/v1/models", json!(null)).await;
    let id = |name: &str| {
        let all = models["items"].as_array().unwrap();
        let found = all.iter().find(|m| m["name"] == name).unwrap();
        // Guessed from the name.
        let role = if name == "tts" {
            "speech"
        } else {
            "transcription"
        };
        assert_eq!(found["capabilities"], json!([role]));
        found["id"].clone()
    };
    for (role, name) in [("speech", "tts"), ("transcription", "whisper")] {
        let body = json!({ "models": [id(name)], "shared": true });
        let path = format!("/v1/model-roles/{role}");
        let (status, _) = call_any(&app, "PUT", &path, Some(body)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    let (mut socket, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let loud = [5000i16, -5000].repeat(16_000);
    let loud: Vec<u8> = loud.iter().flat_map(|s| s.to_le_bytes()).collect();
    for part in loud.chunks(3200) {
        socket.send(Message::binary(part.to_vec())).await.unwrap();
    }
    let end = Message::text(json!({ "type": "end" }).to_string());
    socket.send(end).await.unwrap();
    let mut last = Vec::new();
    while let Some(Ok(message)) = socket.next().await {
        if let Message::Text(text) = message {
            last.push(serde_json::from_str::<Value>(&text).unwrap());
        }
    }
    let done = json!({ "type": "done", "text": "please ask C++" });
    assert_eq!(last.last(), Some(&done), "{last:?}");
    let last = &last[last.len() - 2];
    assert_eq!(last["type"], "final");

    let speak = async |format: &str| {
        let request = Request::post(format!("/v1/voice/speak{format}"))
            .header("host", "localhost")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "text": "In C++" }).to_string()));
        let response = app.clone().oneshot(request.unwrap()).await.unwrap();
        let kind = response.headers()["content-type"]
            .to_str()
            .unwrap()
            .to_owned();
        (kind, to_bytes(response.into_body(), 1 << 20).await.unwrap())
    };
    let (kind, wav) = speak("").await;
    assert_eq!(
        (kind.as_str(), &wav[..4]),
        ("audio/wav", b"RIFF".as_slice())
    );
    let (kind, pcm) = speak("?format=pcm").await;
    assert_eq!(kind, "audio/pcm;rate=24000;channels=1");
    assert_eq!(wav[44..], pcm);
    let said: Vec<u8> = pcm.chunks(2).map(|b| b[0]).collect();
    assert_eq!(said, b"In see plus plus");

    // An open microphone does not keep the server from stopping.
    let open = tokio_tungstenite::connect_async(&url).await.unwrap();
    stop.send(()).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(5), server).await;
    ended.unwrap().unwrap();
    drop(open);
}
