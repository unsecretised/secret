//! Against a small server that behaves like a real one.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use secret_mcp::{Client, Keep, McpError, Part, Remote, SignIn};
use serde_json::{Value, json};

#[derive(Default)]
struct Log {
    /// Which tokens are good now.
    tokens: Vec<String>,
    renewals: usize,
    /// Refuse to renew.
    revoked: bool,
}

#[derive(Clone)]
struct Fake {
    base: String,
    /// Ask for a token.
    locked: bool,
    log: Arc<Mutex<Log>>,
}

async fn start(locked: bool) -> Fake {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let fake = Fake {
        base,
        locked,
        log: Arc::default(),
    };
    let app = Router::new()
        .route(
            "/mcp",
            post(rpc).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
        )
        .route("/.well-known/oauth-protected-resource/mcp", get(resource))
        .route("/.well-known/oauth-authorization-server", get(metadata))
        .route("/register", post(register))
        .route("/token", post(token))
        .with_state(fake.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    fake
}

async fn resource(State(fake): State<Fake>) -> Response {
    if !fake.locked {
        return StatusCode::NOT_FOUND.into_response();
    }
    let base = &fake.base;
    axum::Json(json!({ "resource": format!("{base}/mcp"), "authorization_servers": [base] }))
        .into_response()
}

async fn metadata(State(fake): State<Fake>) -> Response {
    if !fake.locked {
        return StatusCode::NOT_FOUND.into_response();
    }
    let base = &fake.base;
    axum::Json(json!({
        "issuer": base, "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"), "registration_endpoint": format!("{base}/register"),
        "response_types_supported": ["code"], "code_challenge_methods_supported": ["S256"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post", "client_secret_basic"],
    }))
    .into_response()
}

async fn register(axum::Json(body): axum::Json<Value>) -> Response {
    assert_eq!(body["client_name"], "Secret");
    let body = json!({ "client_id": "app", "client_secret": "hush", "redirect_uris": body["redirect_uris"] });
    (StatusCode::CREATED, axum::Json(body)).into_response()
}

async fn token(
    State(fake): State<Fake>,
    headers: HeaderMap,
    Form(form): Form<BTreeMap<String, String>>,
) -> Response {
    // The secret must still be there after a restart.
    let basic = headers.contains_key(header::AUTHORIZATION);
    let known = basic || form.get("client_secret").is_some_and(|s| s == "hush");
    let good = match form["grant_type"].as_str() {
        "authorization_code" => form["code"] == "good" && form.contains_key("code_verifier"),
        _ => form["refresh_token"] == "again" && !fake.log.lock().unwrap().revoked,
    };
    if !good || !known {
        let body = json!({ "error": "invalid_grant" });
        return (StatusCode::BAD_REQUEST, axum::Json(body)).into_response();
    }
    let mut log = fake.log.lock().unwrap();
    log.renewals += usize::from(form["grant_type"] == "refresh_token");
    let token = format!("token{}", log.renewals);
    log.tokens = vec![token.clone()];
    // The first has already expired.
    let life = if log.renewals == 0 { 0 } else { 3600 };
    axum::Json(json!({
        "access_token": token, "token_type": "Bearer", "expires_in": life, "refresh_token": "again",
    }))
    .into_response()
}

async fn rpc(
    State(fake): State<Fake>,
    headers: HeaderMap,
    axum::Json(call): axum::Json<Value>,
) -> Response {
    let sent = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok());
    let sent = sent.unwrap_or_default().trim_start_matches("Bearer ");
    if fake.locked && !fake.log.lock().unwrap().tokens.iter().any(|t| t == sent) {
        let challenge = format!(
            "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
            fake.base
        );
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, challenge)],
        )
            .into_response();
    }
    let Some(id) = call.get("id") else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match call["method"].as_str().unwrap() {
        "initialize" => json!({
            "protocolVersion": "2025-06-18", "serverInfo": { "name": "fake", "version": "1" },
            "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
        }),
        "tools/list" if call["params"]["cursor"].is_null() => json!({
            "tools": [{ "name": "echo", "description": "Says it", "inputSchema": { "type": "object" } }],
            "nextCursor": "2",
        }),
        "tools/list" => json!({ "tools": [{ "name": "fail", "inputSchema": {} }] }),
        "tools/call" if call["params"]["name"] == "fail" => json!({
            "content": [{ "type": "text", "text": "no" }], "isError": true,
        }),
        "tools/call" => json!({ "content": [
            { "type": "text", "text": call["params"]["arguments"]["text"] },
            { "type": "text", "text": headers.get("x-key").map(|h| h.to_str().unwrap()).unwrap_or("none") },
            { "type": "image", "data": "aGk=", "mimeType": "image/png" },
        ] }),
        "resources/list" => json!({ "resources": [{ "uri": "note://1", "name": "One" }] }),
        "resources/read" => json!({ "contents": [{ "uri": "note://1", "text": "first note" }] }),
        "prompts/list" => json!({ "prompts": [
            { "name": "greet", "arguments": [{ "name": "who", "required": true }] },
        ] }),
        "prompts/get" => json!({ "messages": [
            { "role": "user", "content": { "type": "text", "text": "Hello Ann" } },
        ] }),
        other => panic!("unexpected {other}"),
    };
    axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

fn remote(fake: &Fake, sign_in: Option<Arc<dyn Keep>>) -> Remote {
    Remote {
        url: format!("{}/mcp", fake.base),
        headers: BTreeMap::from([("x-key".into(), "k1".into())]),
        public_only: false,
        sign_in,
    }
}

struct Memory(Mutex<Option<String>>);

impl Keep for Memory {
    fn load(
        &self,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + '_>> {
        Box::pin(async { Ok(self.0.lock().unwrap().clone()) })
    }
    fn save(
        &self,
        new: Option<String>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        *self.0.lock().unwrap() = new;
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn tools_resources_and_prompts_are_found_and_used() {
    let fake = start(false).await;
    let client = Client::over_http(remote(&fake, None)).await.unwrap();
    let tools = client.tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["echo", "fail"]);
    assert_eq!(tools[1].parameters, json!({ "type": "object" }));

    let arguments = json!({ "text": "hey" }).as_object().unwrap().clone();
    let (ok, parts) = client.call("echo", arguments).await.unwrap();
    let image = Part::File {
        data: b"hi".to_vec(),
        media_type: "image/png".into(),
    };
    assert!(ok);
    assert_eq!(
        parts,
        [Part::Text("hey".into()), Part::Text("k1".into()), image]
    );
    let (ok, parts) = client.call("fail", Default::default()).await.unwrap();
    assert_eq!((ok, parts), (false, vec![Part::Text("no".into())]));

    assert_eq!(client.resources().await.unwrap()[0].uri, "note://1");
    let note = client.read("note://1").await.unwrap();
    assert_eq!(note, [Part::Text("first note".into())]);
    assert!(client.prompts().await.unwrap()[0].arguments[0].required);
    let greeting = client.prompt("greet", Default::default()).await.unwrap();
    assert_eq!(greeting, [("user".into(), Part::Text("Hello Ann".into()))]);

    // Someone else's server may not lead into this network.
    let mut inside = remote(&fake, None);
    inside.url = inside.url.replace("127.0.0.1", "localhost");
    inside.public_only = true;
    let error = Client::over_http(inside).await.err().unwrap().to_string();
    assert!(error.contains("public address"), "{error}");
}

#[tokio::test]
async fn people_sign_in_once_and_it_is_renewed() {
    let fake = start(true).await;
    let error = Client::over_http(remote(&fake, None)).await.err().unwrap();
    assert!(matches!(error, McpError::SignInNeeded), "{error}");

    let back = "https://secret.example.com/oauth/callback";
    let url = format!("{}/mcp", fake.base);
    let begin = async || SignIn::begin(&url, false, back, None).await.unwrap();
    let sign_in = begin().await;
    let page = url::Url::parse(&sign_in.url).unwrap();
    let asked: BTreeMap<_, _> = page.query_pairs().into_owned().collect();
    assert_eq!(
        (
            asked["redirect_uri"].as_str(),
            asked["code_challenge_method"].as_str()
        ),
        (back, "S256")
    );
    let state = &asked["state"];

    let error = sign_in
        .finish(&format!("{back}?error=access_denied&state={state}"))
        .await;
    assert!(error.unwrap_err().to_string().contains("access_denied"));
    // One that was begun by someone else.
    assert!(
        sign_in
            .finish(&format!("{back}?code=good&state=other"))
            .await
            .is_err()
    );
    let kept = sign_in
        .finish(&format!("{back}?code=good&state={state}"))
        .await
        .unwrap();

    // As after a restart. The token has expired, so it is renewed.
    let memory = Arc::new(Memory(Mutex::new(Some(kept))));
    let client = Client::over_http(remote(&fake, Some(memory.clone())))
        .await
        .unwrap();
    assert_eq!(client.tools().await.unwrap().len(), 2);
    assert_eq!(fake.log.lock().unwrap().renewals, 1);
    assert!(
        memory
            .0
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains("token1")
    );

    // The server drops the token before its time.
    fake.log.lock().unwrap().tokens.clear();
    let say = || json!({ "text": "hey" }).as_object().unwrap().clone();
    assert!(client.call("echo", say()).await.unwrap().0);
    assert_eq!(fake.log.lock().unwrap().renewals, 2);

    // The person takes the access back.
    fake.log.lock().unwrap().tokens.clear();
    fake.log.lock().unwrap().revoked = true;
    let error = client.call("echo", say()).await.unwrap_err();
    assert!(matches!(error, McpError::SignInNeeded), "{error}");

    // One that has no sign-in says so.
    let open = start(false).await;
    let error = SignIn::begin(&format!("{}/mcp", open.base), false, back, None)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("how to sign in"), "{error}");
}
