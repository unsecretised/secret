//! Nobody may learn of, or change, what is another's, through any route. The
//! routes come from the API's own description, so new ones are covered too.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use secret_api::{AppState, AuthMode, router};
use secret_auth::AuthService;
use secret_core::Engine;
use secret_db::testing::TestDb;
use secret_db::{auth, begin};
use secret_models::ModelService;
use secret_scheduler::{Load, LoadSource};
use secret_settings::{Registry, SettingsService};
use secret_types::{Actor, Permission};
use secret_vault::Vault;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::AssertSqlSafe;
use tower::ServiceExt;
use uuid::Uuid;

/// In everything of Ann's that has text.
const PRIVATE: &str = "annsonly";

struct NoLoad;

impl LoadSource for NoLoad {
    fn sample(&self) -> Load {
        Load::default()
    }
}

/// One of everything, for one user. `$1` is the user, `{n}` the start of the
/// ids, and `{t}` a text.
const ROWS: &str = "
INSERT INTO profiles (id, user_id, name, description, uses_global_memory) VALUES ('{profile}', $1, '{t}', '{t}', true);
INSERT INTO endpoints (id, user_id, name, base_url, is_local, allow_private, max_concurrent) VALUES ('{endpoint}', $1, '{t}', 'http://127.0.0.1:9/{t}', false, true, 1);
INSERT INTO models (id, endpoint_id, user_id, name) VALUES ('{model}', '{endpoint}', $1, '{t}');
INSERT INTO chats (id, user_id, title, profile_id, head_message_id) VALUES ('{chat}', $1, '{t}', '{profile}', '{message}');
INSERT INTO messages (id, chat_id, user_id, role, status, parts, body) VALUES ('{question}', '{chat}', $1, 'user', 'complete', '[{\"type\":\"text\",\"text\":\"{t}\"}]', '{t}');
INSERT INTO messages (id, chat_id, user_id, parent_id, role, status, parts, body) VALUES ('{message}', '{chat}', $1, '{question}', 'assistant', 'waiting', '[{\"type\":\"text\",\"text\":\"{t}\"}]', '{t}');
INSERT INTO runs (id, chat_id, user_id, message_id, state, trigger, candidates) VALUES ('{run}', '{chat}', $1, '{message}', 'waiting', 'user', ARRAY['{model}'::uuid]);
INSERT INTO run_events (run_id, seq, user_id, kind, data) VALUES ('{run}', 1, $1, 'text', '{\"text\":\"{t}\"}');
INSERT INTO core_memory (id, user_id, kind, body, author) VALUES ('{core}', $1, 'soul', '{t}', 'user');
INSERT INTO memories (id, user_id, kind, title, body, author) VALUES ('{memory}', $1, 'fact', '{t}', '{t}', 'user');
INSERT INTO chunks (id, user_id, source, memory_id, position, body) VALUES ('{chunk}', $1, 'fact', '{memory}', 0, '{t}');
INSERT INTO memory_uses (message_id, user_id, memory_id) VALUES ('{message}', $1, '{memory}');
INSERT INTO commands (id, user_id, chat_id, tool, command, place, background, state, delivered, permissions) VALUES ('{command}', $1, '{chat}', 'bash', '{t}', 'sandbox', false, 'ended', true, '{}');
INSERT INTO approvals (id, user_id, chat_id, run_id, call_id, tool, arguments, reason) VALUES ('{approval}', $1, '{chat}', '{run}', 'a', '{t}', '{}', '{t}');
INSERT INTO questions (id, user_id, chat_id, run_id, call_id, questions) VALUES ('{ask}', $1, '{chat}', '{run}', 'q', '[{\"question\":\"{t}\",\"options\":[]}]');
INSERT INTO tool_policies (user_id, tool, policy) VALUES ($1, '{t}', 'allow');
INSERT INTO custom_tools (id, user_id, name) VALUES ('{tool}', $1, '{t}');
INSERT INTO custom_tool_versions (tool_id, version, user_id, description, parameters, code, author) VALUES ('{tool}', 1, $1, '{t}', '{}', '{t}', 'user');
INSERT INTO artifacts (id, user_id, name, media_type, version, size_bytes) VALUES ('{artifact}', $1, '{t}', 'text/plain', 1, 8);
INSERT INTO artifact_versions (artifact_id, version, user_id, size_bytes, sha256, author) VALUES ('{artifact}', 1, $1, 8, '{t}', 'user');
INSERT INTO skills (user_id, name, description, body, enabled, author) VALUES ($1, '{t}', '{t}', '{t}', true, 'user');
INSERT INTO mcp_servers (id, user_id, name, enabled, url, policy, tools) VALUES ('{mcp}', $1, '{t}', false, 'http://127.0.0.1:9/{t}', 'ask', '[]');
INSERT INTO secrets (id, user_id, name, description, value) VALUES ('{secret}', $1, '{t}', '{t}', 'x');
INSERT INTO dictionary (id, user_id, word, say, heard, author) VALUES ('{word}', $1, '{t}', '{t}', ARRAY['{t}'], 'user');
INSERT INTO email_addresses (user_id, token_hash) VALUES ($1, '{t}');
INSERT INTO emails (id, user_id, sender, recipients, subject, received_at, size_bytes, attachments, body, sha256, raw) VALUES ('{email}', $1, '{t}', '{t}', '{t}', now(), 1, 0, '{t}', '{t}', 'Subject: {t}');
INSERT INTO schedules (id, user_id, name, cron, time_zone, text, answer, missed, overlap, enabled, permissions) VALUES ('{schedule}', $1, '{t}', '0 0 1 1 *', 'UTC', '{t}', true, 'run', 'skip', false, '{}');
INSERT INTO schedule_runs (id, schedule_id, user_id, due_at, state, manual, reason) VALUES ('{occurrence}', '{schedule}', $1, now(), 'skipped', false, '{t}');
INSERT INTO webhooks (id, user_id, name, source, verification, token_hash, text, enabled, permissions) VALUES ('{webhook}', $1, '{t}', 'address', 'none', '{t}', '{t}', false, '{}');
INSERT INTO webhook_deliveries (id, webhook_id, user_id, headers, body, test, state, output) VALUES ('{delivery}', '{webhook}', $1, '{}', '{t}', false, 'done', '{t}');
INSERT INTO services (id, user_id, name, command, restart, enabled, permissions, command_id) VALUES ('{service}', $1, '{t}', '{t}', 'never', false, '{}', '{command}');
INSERT INTO sessions (id, user_id, token_hash, client) VALUES ('{session}', $1, '{t}', '{t}');
INSERT INTO api_tokens (id, user_id, name, token_hash, scopes) VALUES ('{token}', $1, '{t}', '{t}', '{}');
INSERT INTO passkeys (id, user_id, name, domain, credential_id, credential) VALUES ('{passkey}', $1, '{t}', 'd', '{t}', '{}');
INSERT INTO devices (id, user_id, session_id, token, sandbox, name) VALUES ('{device}', $1, '{session}', '{t}', false, '{t}');
INSERT INTO notifications (id, user_id, key, event, title, body, chat_id) VALUES ('{notification}', $1, 'k', 'waiting', '{t}', '{t}', '{chat}');
INSERT INTO shares (id, user_id, token_hash, name, artifact_id, artifact_version) VALUES ('{share}', $1, '{t}', '{t}', '{artifact}', 1);
INSERT INTO settings (key, scope, scope_id, user_id, value) VALUES ('api.default_page_size', 'user', $1, $1, '77');
INSERT INTO setting_changes (id, key, scope, scope_id, user_id, new_value) VALUES ('{change}', 'api.default_page_size', 'user', $1, $1, '77');
";

/// Only for looking after Secret itself.
const ADMINS_ONLY: [Permission; 3] = [
    Permission::SystemConfigure,
    Permission::UsersManage,
    Permission::PermissionsManage,
];

/// Somebody with one of everything.
struct Person {
    id: Uuid,
    /// Signs them in.
    session: String,
    /// By the names in [`ROWS`].
    ids: BTreeMap<String, Uuid>,
}

impl Person {
    async fn new(
        db: &TestDb,
        data: &std::path::Path,
        handle: &str,
        text: &str,
        admin: bool,
    ) -> Person {
        let id = db.add_user(handle).await;
        let mut ids: BTreeMap<String, Uuid> = BTreeMap::new();
        let mut sql = String::new();
        for (i, part) in ROWS.replace("{t}", text).split('{').enumerate() {
            let name = part.split('}').next().unwrap();
            let is_name = !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase());
            if i > 0 && is_name && part.contains('}') {
                let id = ids.entry(name.to_owned()).or_insert_with(Uuid::new_v4);
                sql += &format!("{id}{}", &part[name.len() + 1..]);
            } else if i > 0 {
                sql += &format!("{{{part}");
            } else {
                sql += part;
            }
        }
        let mut owner = sqlx::PgPool::connect(&db.owner_url)
            .await
            .unwrap()
            .begin()
            .await
            .unwrap();
        for statement in sql.lines().filter(|l| !l.is_empty()) {
            let statement = statement.replace("$1", &format!("'{id}'"));
            let done = sqlx::query(AssertSqlSafe(statement.clone()))
                .execute(&mut *owner)
                .await;
            done.unwrap_or_else(|e| panic!("{e}: {statement}"));
        }
        let role = if admin { "admin" } else { "user" };
        sqlx::query("UPDATE users SET role = $2 WHERE id = $1")
            .bind(id)
            .bind(role)
            .execute(&mut *owner)
            .await
            .unwrap();
        // All that a user can have, so that nothing stops at a permission.
        for permission in Permission::ALL {
            let allow = "INSERT INTO permission_overrides (user_id, permission, allowed) VALUES ($1, $2, true)";
            if admin || !ADMINS_ONLY.contains(permission) {
                sqlx::query(allow)
                    .bind(id)
                    .bind(permission.as_str())
                    .execute(&mut *owner)
                    .await
                    .unwrap();
            }
        }
        owner.commit().await.unwrap();

        let session = format!("secret_session_{handle}");
        let mut tx = begin(&db.app, &Actor::user(id)).await.unwrap();
        let hash = Sha256::digest(session.as_bytes());
        auth::insert_session(&mut tx, id, &hash, "test")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let file = data.join(format!("artifacts/{id}/{}/1", ids["artifact"]));
        let output = data.join(format!("commands/{}", ids["command"]));
        for path in [file, output] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        Person { id, session, ids }
    }

    /// Which of their things a route or a field is about.
    fn of(&self, name: &str) -> Option<Uuid> {
        let kind = match name {
            "api-tokens" => "token",
            "messages" => "question",
            "commands" => "command",
            "questions" => "ask",
            "setting-changes" => "change",
            "webhook-deliveries" => "delivery",
            "memories" => "memory",
            "users" | "actor_id" => return Some(self.id),
            "attachments" => "artifact",
            other => {
                let other = other.trim_end_matches("_ids").trim_end_matches("_id");
                other.trim_end_matches('s')
            }
        };
        self.ids.get(kind).copied()
    }
}

struct Api {
    app: Router,
    spec: Value,
}

impl Api {
    async fn ask(
        &self,
        who: &Person,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> (u16, String) {
        let request = Request::builder()
            .method(method.to_uppercase().as_str())
            .uri(path)
            .header("host", "localhost:8420")
            .header("authorization", format!("Bearer {}", who.session))
            .header("content-type", "application/json")
            .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 1 << 24).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn schema<'a>(&'a self, mut schema: &'a Value) -> &'a Value {
        while let Some(name) = schema["$ref"].as_str() {
            schema = &self.spec["components"]["schemas"][name.rsplit('/').next().unwrap()];
        }
        // What may also be null.
        for either in ["oneOf", "anyOf"] {
            if let Some(all) = schema[either].as_array()
                && let Some(one) = all.iter().find(|s| s["type"] != "null")
            {
                return self.schema(one);
            }
        }
        schema
    }

    fn is_id(&self, schema: &Value) -> bool {
        let schema = self.schema(schema);
        schema["format"] == "uuid" || (schema["items"].is_object() && self.is_id(&schema["items"]))
    }

    /// Something that fits, with ids from `id`.
    fn fill(&self, name: &str, schema: &Value, id: &dyn Fn(&str) -> Option<Uuid>) -> Value {
        let schema = self.schema(schema);
        if let Some(value) = schema["enum"].as_array() {
            return value[0].clone();
        }
        if let Some(all) = schema["allOf"].as_array() {
            return self.fill(name, &all[0], id);
        }
        let kind = match &schema["type"] {
            Value::Array(all) => all.iter().find(|t| *t != "null").unwrap(),
            kind => kind,
        };
        match kind.as_str() {
            Some("array") => json!([self.fill(name, &schema["items"], id)]),
            Some("boolean") => json!(true),
            Some("integer" | "number") => json!(1),
            Some("string") if schema["format"] == "uuid" => json!(id(name).unwrap_or(Uuid::max())),
            Some("string") => json!(match name {
                "code" => "def run():\n    pass",
                "cron" => "0 9 * * *",
                "time_zone" => "UTC",
                "url" | "base_url" => "http://127.0.0.1:9/",
                "scopes" => "settings.read",
                "policy" => "allow",
                "role" => "user",
                _ => "text",
            }),
            _ => {
                let mut all = Map::new();
                let required = schema["required"].as_array();
                let required = required.into_iter().flatten().filter_map(Value::as_str);
                // Often needed too, though the description cannot say so.
                let more = ["cron", "text", "confirm"].into_iter().filter(|name| {
                    let with = if *name == "chat_id" {
                        "message_ids"
                    } else {
                        name
                    };
                    schema["properties"][with].is_object()
                });
                for name in required.chain(more) {
                    all.insert(
                        name.into(),
                        self.fill(name, &schema["properties"][name], id),
                    );
                }
                Value::Object(all)
            }
        }
    }
}

/// Without what differs from answer to answer.
fn code((status, body): &(u16, String)) -> (u16, Value) {
    let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    (*status, body["error"]["code"].clone())
}

/// All rows of a user, except for when they were last seen.
async fn rows(db: &TestDb, user: Uuid) -> BTreeMap<String, Vec<String>> {
    let pool = sqlx::PgPool::connect(&db.owner_url).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.columns WHERE table_schema = 'public' AND column_name = 'user_id'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut all = BTreeMap::new();
    for table in tables {
        let sql = format!(
            "SELECT (to_jsonb(t) - 'last_used_at')::text FROM {table} t WHERE user_id = $1 ORDER BY 1"
        );
        let rows = sqlx::query_scalar(AssertSqlSafe(sql))
            .bind(user)
            .fetch_all(&pool)
            .await
            .unwrap();
        all.insert(table, rows);
    }
    pool.close().await;
    all
}

/// Rows that point to a row of somebody else.
async fn crossing(db: &TestDb) -> Vec<String> {
    let pool = sqlx::PgPool::connect(&db.owner_url).await.unwrap();
    let links: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT c.conrelid::regclass::text, a.attname::text, c.confrelid::regclass::text
         FROM pg_constraint c JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = c.conkey[1]
         WHERE c.contype = 'f' AND a.attname <> 'user_id'
           AND EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = c.conrelid AND attname = 'user_id')
           AND EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = c.confrelid AND attname = 'user_id')
           AND EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = c.confrelid AND attname = 'id')",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(links.len() > 30, "{}", links.len());
    let mut found = Vec::new();
    for (from, column, to) in links.iter().filter(|l| l.1 != "artifact_id") {
        let sql = format!(
            "SELECT count(*) FROM {from} f JOIN {to} t ON t.id = f.{column} WHERE f.user_id <> t.user_id"
        );
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&pool)
            .await
            .unwrap();
        if count > 0 {
            found.push(format!("{from}.{column}"));
        }
    }
    pool.close().await;
    found
}

/// Has no ids in it, and does something to this machine or signs `who` out.
const LEFT_OUT: [&str; 9] = [
    "post /v1/auth/sign-out",
    "post /v1/recovery-codes",
    "delete /v1/sandbox",
    "get /v1/sandbox",
    "delete /v1/browser",
    "get /v1/integrations",
    "delete /v1/integrations/tangled",
    "post /v1/integrations/tangled/sign-in",
    "delete /v1/push/key",
];

async fn try_everything(admin: bool) {
    let db = TestDb::new().await;
    let data = tempfile::tempdir().unwrap();
    let settings = SettingsService::new(db.app.clone(), Arc::new(Registry::builtin()));
    let auth = AuthService::new(db.app.clone(), settings.clone());
    let models = ModelService::new(db.app.clone(), settings.clone(), Vault::from_key(&[7; 32]));
    let engine = Engine::new(
        db.app.clone(),
        settings.clone(),
        models,
        Arc::new(NoLoad),
        data.path().into(),
    );
    let app = router(AppState::new(
        db.app.clone(),
        settings,
        auth,
        engine,
        AuthMode::Normal,
    ));
    let ann = Person::new(&db, data.path(), "ann", PRIVATE, false).await;
    let bob = Person::new(&db, data.path(), "bob", "bobs", admin).await;
    let mut api = Api {
        app,
        spec: Value::Null,
    };
    api.spec =
        serde_json::from_str(&api.ask(&bob, "get", "/v1/openapi.json", None).await.1).unwrap();
    // The test would prove nothing if what is private could not be seen by Ann.
    let own = api
        .ask(&ann, "get", &format!("/v1/chats/{}", ann.ids["chat"]), None)
        .await;
    assert!(own.0 == 200 && own.1.contains(PRIVATE), "{own:?}");
    let before = rows(&db, ann.id).await;

    let nobody = |_: &str| Some(Uuid::from_u128(12345));
    let anns = |name: &str| ann.of(name);
    let bobs = |name: &str| bob.of(name);
    let mut wrong = Vec::new();
    let (mut tried, mut reached) = (0, BTreeSet::new());
    let paths = api.spec["paths"].as_object().unwrap().clone();
    let of_settings = |p: &str| p.starts_with("/v1/settings/") && !p.ends_with("default_page_size");
    for (template, methods) in paths.iter().filter(|(p, _)| !of_settings(p)) {
        let is_users = template.starts_with("/v1/users");
        if admin && is_users {
            continue; // Admins manage accounts.
        }
        let kind = template.split('/').nth(2).unwrap_or_default();
        let path = |id: Option<Uuid>, name: &str| {
            template
                .replace("{id}", &id.unwrap_or(Uuid::max()).to_string())
                .replace("{name}", name)
                .replace("{permission}", "settings.read")
                .replace("{role}", "chat")
                .replace("{kind}", "soul")
                .replace("{number}", "0")
                .replace("{token}", "wrong")
        };
        for (method, operation) in methods.as_object().unwrap() {
            let route = format!("{method} {template}");
            if LEFT_OUT.contains(&route.as_str()) {
                continue;
            }
            let content = &operation["requestBody"]["content"]["application/json"]["schema"];
            let schema = api.schema(content);
            let body = |id: &dyn Fn(&str) -> Option<Uuid>, more: Option<&str>| {
                let mut body = content.is_object().then(|| api.fill("", content, id))?;
                if let Some(more) = more {
                    if more == "message_ids" {
                        body["chat_id"] = json!(bobs("chat_id"));
                    }
                    body[more] = api.fill(more, &schema["properties"][more], id);
                }
                Some(body)
            };
            let mut required = String::new();
            for p in operation["parameters"].as_array().into_iter().flatten() {
                if p["in"] == "query" && p["required"] == true {
                    let name = p["name"].as_str().unwrap();
                    let value = api.fill(name, &p["schema"], &bobs);
                    let value = value.as_str().map_or(value.to_string(), str::to_owned);
                    required += &format!("{name}={value}&");
                }
            }
            // Pairs of a request about Ann's things, and the same about things
            // that nobody has.
            let mut pairs = Vec::new();
            let has_id = template.contains("{id}") || template.contains("{name}");
            if has_id {
                if template.contains("{id}") {
                    assert!(ann.of(kind).is_some(), "nothing of Ann's for {template}");
                }
                pairs.push((
                    (
                        format!("{}?{required}", path(ann.of(kind), PRIVATE)),
                        body(&bobs, None),
                    ),
                    (
                        format!("{}?{required}", path(nobody(""), "nothing")),
                        body(&bobs, None),
                    ),
                ));
            }
            let own = format!("{}?{required}", path(bob.of(kind), "bobs"));
            let parameters = operation["parameters"].as_array().into_iter().flatten();
            for p in parameters.filter(|p| p["in"] == "query") {
                let name = p["name"].as_str().unwrap();
                // Where to go on in a list; whose it is does not matter.
                if api.is_id(&p["schema"]) && name != "cursor" {
                    let with = |id: Uuid| (format!("{own}&{name}={id}"), body(&bobs, None));
                    let theirs =
                        anns(name).unwrap_or_else(|| panic!("nothing of Ann's for {name}"));
                    pairs.push((with(theirs), with(Uuid::from_u128(12345))));
                }
            }
            if schema["properties"].is_object() || schema["type"] == "array" {
                let properties = schema["properties"].as_object();
                let ids = properties
                    .into_iter()
                    .flatten()
                    .filter(|(_, s)| api.is_id(s));
                for (name, _) in ids {
                    let name = Some(name.as_str());
                    pairs.push((
                        (own.clone(), body(&anns, name)),
                        (own.clone(), body(&nobody, name)),
                    ));
                }
            }
            if !has_id && method == "get" {
                let answer = api.ask(&bob, method, &own, None).await;
                tried += 1;
                if answer.1.contains(PRIVATE)
                    || ann
                        .ids
                        .values()
                        .any(|id| answer.1.contains(&id.to_string()))
                {
                    wrong.push(format!("{route} shows what is Ann's: {}", answer.1));
                }
            }
            for (theirs, nothing) in pairs {
                let first = api.ask(&bob, method, &theirs.0, theirs.1.as_ref()).await;
                let second = api.ask(&bob, method, &nothing.0, nothing.1.as_ref()).await;
                tried += 1;
                if first.0 == 404 {
                    reached.insert(route.clone());
                }
                let named = template.contains("{name}");
                // Bob may use the same name for something of their own.
                let shown = first.1.replace(&format!("\"name\":\"{PRIVATE}\""), "");
                let shown = shown.replace(&format!("\"tool\":\"{PRIVATE}\""), "");
                let shown = shown.replace(&format!("\"word\":\"{PRIVATE}\""), "");
                if code(&first) != code(&second) || shown.contains(PRIVATE) || first.0 >= 500 {
                    wrong.push(format!(
                        "{route} {theirs:?}\n  {first:?}\n  but for nothing: {second:?}"
                    ));
                } else if first.0 < 300 && method != "get" && !named {
                    wrong.push(format!("{route} accepts {theirs:?}: {first:?}"));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} problems:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert_eq!(
        rows(&db, ann.id).await,
        before,
        "something of Ann's was changed"
    );
    assert_eq!(crossing(&db).await, Vec::<String>::new());
    assert!(
        tried > 150 && reached.len() > 60,
        "{tried} tried, {} reached",
        reached.len()
    );
}

#[tokio::test]
async fn nothing_of_another_user_can_be_seen_or_changed() {
    try_everything(false).await;
}

#[tokio::test]
async fn admins_cannot_either() {
    try_everything(true).await;
}
