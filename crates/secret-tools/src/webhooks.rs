//! Webhooks: addresses that others send things to, and what happens then.
//! What arrives is never trusted, however well its sender is known.

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use secret_db::webhooks::{self as store, Delivery, Webhook};
use secret_db::{DbError, PgPool, audit, begin, begin_system, lock};
use secret_settings::{SettingsService, keys};
use secret_types::Actor;
use secret_vault::Vault;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::commands::internal;
use crate::{Check, Policy, Tool, ToolContext, ToolError, arguments};

const MAX_WEBHOOKS: usize = 100;
const MAX_CODE: usize = 200_000;
/// How many may wait, for example for a chat that waits for the user.
const MAX_PENDING: i64 = 1000;
/// How far a sender's clock may be off, in seconds.
const TOLERANCE: i64 = 300;
/// Headers that are not stored.
const NOT_KEPT: [&str; 4] = [
    "authorization",
    "cookie",
    "proxy-authorization",
    "x-forwarded-for",
];

pub struct NewWebhook {
    /// Replaces this one.
    pub id: Option<Uuid>,
    pub name: String,
    pub source: String,
    pub verification: String,
    /// For the verification `header`.
    pub header: Option<String>,
    /// `None` keeps the one there is.
    pub secret: Option<String>,
    pub code: Option<String>,
    pub text: Option<String>,
    pub profile_id: Option<Uuid>,
    pub model_id: Option<Uuid>,
    pub chat_id: Option<Uuid>,
    pub enabled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum HookError {
    #[error("there is no such webhook")]
    NotFound,
    #[error("the sender could not be verified: {0}")]
    Refused(&'static str),
    #[error("too many deliveries; try again in a minute")]
    TooMany,
    #[error("it is larger than {0} KB")]
    TooLarge(i64),
    #[error(transparent)]
    Settings(#[from] secret_settings::SettingsError),
    #[error(transparent)]
    Db(#[from] DbError),
}

fn said(text: impl Into<String>) -> ToolError {
    ToolError::Said(text.into())
}

fn seal_name(id: Uuid) -> String {
    format!("webhook:{id}")
}

pub(crate) fn token() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("the operating system provides randomness");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Saves it. For a new address, also returns the secret in it, which is not
/// kept.
pub async fn save(
    pool: &PgPool,
    vault: &Vault,
    actor: &Actor,
    new: NewWebhook,
) -> Result<(Webhook, Option<String>), ToolError> {
    let user_id = actor.user_id.expect("webhooks belong to users");
    let name = new.name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() || name.chars().count() > 200 || name.contains('\0') {
        return Err(said("name must be 1 to 200 characters"));
    }
    if !["address", "email"].contains(&new.source.as_str()) {
        return Err(said("source must be address or email"));
    }
    let secret_needed = match (new.source.as_str(), new.verification.as_str()) {
        (_, "none") => false,
        ("address", "header" | "github" | "standard") => true,
        ("email", _) => return Err(said("mail has no verification")),
        _ => {
            return Err(said(
                "verification must be none, header, github, or standard",
            ));
        }
    };
    let named = |h: &String| {
        !h.is_empty() && h.len() <= 100 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let header = match (new.verification.as_str(), new.header) {
        ("header", Some(header)) if named(&header) => Some(header.to_ascii_lowercase()),
        ("header", _) => return Err(said("header must name the header with the secret")),
        _ => None,
    };
    let code = new.code.filter(|c| !c.trim().is_empty());
    if let Some(code) = &code
        && (code.len() > MAX_CODE || code.contains('\0') || !code.contains("def run("))
    {
        let text = "code must define a function named run, in at most 200,000 characters";
        return Err(said(text));
    }
    let text = new.text.filter(|t| !t.trim().is_empty());
    if text
        .as_ref()
        .is_some_and(|t| t.chars().count() > 20_000 || t.contains('\0'))
    {
        return Err(said("text must be 1 to 20,000 characters"));
    }
    if code.is_none() && text.is_none() {
        return Err(said("give code, text, or both"));
    }

    let mut tx = begin(pool, actor).await?;
    let all = store::list(&mut tx, user_id).await?;
    let old = match new.id {
        Some(id) => {
            let found = all.iter().find(|w| w.id == id);
            Some(found.ok_or_else(|| said("there is no such webhook"))?)
        }
        None if all.len() >= MAX_WEBHOOKS => {
            return Err(said("there are too many webhooks; delete some first"));
        }
        None => None,
    };
    if let Some(id) = new.chat_id {
        let chat = secret_db::chats::get(&mut tx, user_id, id).await?;
        let chat = chat.ok_or_else(|| said("there is no such chat"))?;
        if chat.profile_id != new.profile_id {
            return Err(said("the chat belongs to another profile"));
        }
    }
    let id = old.map_or_else(Uuid::now_v7, |w| w.id);
    let kept = old.filter(|w| w.verification == new.verification);
    let secret = match (secret_needed, new.secret) {
        (false, _) => None,
        (true, Some(s)) if (8..=500).contains(&s.len()) && !s.contains('\0') => {
            if new.verification == "standard" && standard_key(&s).is_none() {
                return Err(said("secret must be like whsec_ and base64"));
            }
            Some(vault.seal(&seal_name(id), &s))
        }
        (true, Some(_)) => return Err(said("secret must be 8 to 500 characters")),
        (true, None) => {
            let kept = kept.and_then(|w| w.secret.clone());
            Some(kept.ok_or_else(|| said("secret is missing"))?)
        }
    };
    // It keeps its address.
    let old_token = old.and_then(|w| w.token_hash.clone());
    let (token_hash, shown) = match (new.source.as_str(), old_token) {
        ("email", _) => (None, None),
        (_, Some(hash)) => (Some(hash), None),
        (_, None) => {
            let token = token();
            (Some(Sha256::digest(token.as_bytes()).to_vec()), Some(token))
        }
    };
    let webhook = Webhook {
        id,
        user_id,
        profile_id: new.profile_id,
        name,
        source: new.source,
        token_hash,
        verification: new.verification,
        header,
        secret,
        code,
        text,
        model_id: new.model_id,
        chat_id: new.chat_id,
        enabled: new.enabled,
        permissions: actor.permissions.names(),
        created_at: OffsetDateTime::now_utc(),
        updated_at: OffsetDateTime::now_utc(),
    };
    let saved = store::save(&mut tx, &webhook).await?;
    let detail = json!({
        "name": saved.name, "source": saved.source, "verification": saved.verification,
        "code": saved.code.is_some(),
    });
    audit::record(&mut tx, actor, "webhook.save", &id.to_string(), detail).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok((saved, shown))
}

fn standard_key(secret: &str) -> Option<Vec<u8>> {
    let key = secret.strip_prefix("whsec_").unwrap_or(secret);
    BASE64_STANDARD.decode(key).ok().filter(|k| !k.is_empty())
}

fn mac(key: &[u8], pieces: &[&[u8]]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("any length will do");
    pieces.iter().for_each(|p| mac.update(p));
    mac
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() || !text.len().is_multiple_of(2) {
        return None;
    }
    let pairs = (0..text.len()).step_by(2);
    pairs
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// Checks who sent it. Returns what the sender calls this delivery, if it
/// says, so that the same one is not taken twice.
fn verify(
    webhook: &Webhook,
    secret: &str,
    headers: &Map<String, Value>,
    body: &[u8],
    now: i64,
) -> Result<Option<String>, HookError> {
    let refused = |why| Err(HookError::Refused(why));
    let get = |name: &str| headers.get(name).and_then(Value::as_str);
    let short = |id: &str| id.chars().take(200).collect::<String>();
    match webhook.verification.as_str() {
        "header" => {
            let given = get(webhook.header.as_deref().unwrap_or_default());
            let given = given.unwrap_or_default();
            // Comparing hashes gives nothing away through how long it takes.
            if Sha256::digest(given) != Sha256::digest(secret) {
                return refused("the secret header is missing or wrong");
            }
            Ok(None)
        }
        "github" => {
            let given = get("x-hub-signature-256").and_then(|s| s.strip_prefix("sha256="));
            let Some(given) = given.and_then(from_hex) else {
                return refused("X-Hub-Signature-256 is missing");
            };
            if mac(secret.as_bytes(), &[body])
                .verify_slice(&given)
                .is_err()
            {
                return refused("the signature is wrong");
            }
            // The signature does not cover GitHub's own id, so it cannot tell
            // a replay. The signature itself can, as bodies hold times and ids.
            Ok(Some(format!("signature:{}", BASE64_STANDARD.encode(given))))
        }
        "standard" => {
            let (Some(id), Some(at), Some(signatures)) = (
                get("webhook-id"),
                get("webhook-timestamp"),
                get("webhook-signature"),
            ) else {
                return refused("webhook-id, webhook-timestamp, or webhook-signature is missing");
            };
            let time: i64 = at.parse().unwrap_or(0);
            if (now - time).abs() > TOLERANCE {
                return refused("it is too old, or a clock is wrong");
            }
            let key = standard_key(secret).unwrap_or_default();
            let mut given = signatures.split(' ').filter_map(|s| s.strip_prefix("v1,"));
            let good = given.any(|s| {
                let signature = BASE64_STANDARD.decode(s).unwrap_or_default();
                let pieces = [id.as_bytes(), b".", at.as_bytes(), b".", body];
                mac(&key, &pieces).verify_slice(&signature).is_ok()
            });
            match good {
                true => Ok(Some(format!("id:{}", short(id)))),
                false => refused("the signature is wrong"),
            }
        }
        _ => Ok(None),
    }
}

/// Takes in what was sent to an address. False if it was there already.
pub async fn receive(
    pool: &PgPool,
    settings: &SettingsService,
    vault: &Vault,
    token: &str,
    mut headers: Map<String, Value>,
    body: &[u8],
) -> Result<bool, HookError> {
    let mut tx = begin_system(pool).await?;
    let found = store::by_token(&mut tx, &Sha256::digest(token.as_bytes())).await?;
    let webhook = found.ok_or(HookError::NotFound)?;
    drop(tx);
    let number = async |key| {
        let value = settings.system(key).await?;
        Ok::<_, HookError>(value.as_i64().expect("validated as an integer"))
    };
    let most = number(keys::WEBHOOK_BODY).await?;
    if body.len() as i64 > most << 10 {
        return Err(HookError::TooLarge(most));
    }
    let secret = match &webhook.secret {
        None => None,
        Some(sealed) => {
            let open = vault.unseal(&seal_name(webhook.id), sealed);
            Some(open.map_err(|_| HookError::Refused("its secret cannot be read"))?)
        }
    };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let secret = secret.as_ref().map_or("", |s| s.as_str());
    let key = verify(&webhook, secret, &headers, body, now)?;

    let private = webhook.header.as_deref().unwrap_or_default();
    headers.retain(|name, _| name != private && !NOT_KEPT.contains(&name.as_str()));
    let rate = number(keys::WEBHOOK_RATE).await?;
    let mut tx = begin_system(pool).await?;
    lock(&mut tx, &format!("webhook {}", webhook.id)).await?;
    if store::last_minute(&mut tx, webhook.id).await? >= rate
        || store::count_pending(&mut tx, webhook.id).await? >= MAX_PENDING
    {
        return Err(HookError::TooMany);
    }
    let delivery = delivery(&webhook, key, Value::Object(headers), body.to_vec(), false);
    let new = store::add_delivery(&mut tx, &delivery).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(new)
}

fn delivery(
    webhook: &Webhook,
    key: Option<String>,
    headers: Value,
    body: Vec<u8>,
    test: bool,
) -> Delivery {
    // Postgres cannot keep this character in text.
    let clean = headers.to_string().replace("\\u0000", "");
    Delivery {
        id: Uuid::now_v7(),
        webhook_id: webhook.id,
        user_id: webhook.user_id,
        key: key.map(|k| k.replace('\0', "")),
        headers: serde_json::from_str(&clean).unwrap_or_default(),
        body,
        test,
        state: "pending".into(),
        output: None,
        chat_id: None,
        run_id: None,
        received_at: OffsetDateTime::now_utc(),
        finished_at: None,
    }
}

/// Pretends that something arrived.
pub async fn test(
    pool: &PgPool,
    actor: &Actor,
    webhook: &Webhook,
    headers: Value,
    body: &[u8],
) -> Result<Uuid, DbError> {
    let delivery = delivery(webhook, None, headers, body.to_vec(), true);
    let mut tx = begin(pool, actor).await?;
    store::add_delivery(&mut tx, &delivery).await?;
    tx.commit().await?;
    Ok(delivery.id)
}

/// Tells a user's webhooks for mail that some arrived, in the transaction
/// that stores it.
pub(crate) async fn announce_mail(
    conn: &mut secret_db::Transaction<'static, secret_db::Postgres>,
    user_id: Uuid,
    mail: &Value,
) -> Result<(), DbError> {
    for webhook in store::for_email(conn, user_id).await? {
        let body = mail.to_string().into_bytes();
        let new = delivery(&webhook, None, json!({}), body, false);
        store::add_delivery(conn, &new).await?;
    }
    Ok(())
}

/// What arrived, as code gets it.
pub fn describe(delivery: &Delivery) -> Value {
    let text = String::from_utf8_lossy(&delivery.body).into_owned();
    let data: Value = serde_json::from_str(&text).unwrap_or_default();
    json!({ "headers": delivery.headers, "body": text, "data": data })
}

/// Runs a webhook's code, and returns what it prints or returns.
pub async fn run_handler(
    ctx: &ToolContext,
    name: &str,
    code: &str,
    sent: &Value,
) -> Result<String, ToolError> {
    crate::run::run_handler(ctx, name, code, sent).await
}

pub(crate) fn tools() -> Vec<Tool> {
    let id = json!({ "type": "string", "format": "uuid" });
    vec![
        Tool {
            name: "list_webhooks",
            description: "List the user's webhooks with their code and text, and how their last deliveries went.",
            properties: json!({}),
            required: &[],
            uses_memory: false,
            runs_code: false,
            check: Check::free,
            run: |ctx, args| Box::pin(list(ctx, args)),
        },
        Tool {
            name: "save_webhook",
            description: "Make something happen when others send data to an address, or when mail arrives. With code, it runs first, and can look at what was sent. With text, you then get that as your task in a new chat, together with what the code returned, or all that was sent if there is no code. If the code returns nothing, there is no chat.",
            properties: json!({
                "id": { "type": "string", "format": "uuid", "description": "To change one. It keeps its address, how senders are verified, and what you leave out. An empty text removes it." },
                "name": { "type": "string", "minLength": 1, "maxLength": 200 },
                "source": { "enum": ["address", "email"], "description": "address if left out." },
                "code": { "type": "string", "description": "Python with run(headers, body, data): a dict with lowercase names, the text, and the text read as JSON or None. For mail, data has id, from, to, subject, text, and attachments. `import secret` has your tools." },
                "text": { "type": "string", "maxLength": 20_000 },
            }),
            required: &["name"],
            uses_memory: false,
            runs_code: false,
            check: |ctx, args| Check {
                default: Policy::Ask,
                always_ask: args["code"].is_string(),
                reason: match args["code"].is_string() {
                    true => format!(
                        "This code would run by itself whenever something arrives, {}.",
                        match ctx.place {
                            crate::Place::Host => "on this machine, outside the sandbox",
                            crate::Place::Sandbox => "in your sandbox",
                        }
                    ),
                    false => "This lets others start the assistant by sending something.".into(),
                },
            },
            run: |ctx, args| Box::pin(save_tool(ctx, args)),
        },
        Tool {
            name: "delete_webhook",
            description: "Delete a webhook and its address.",
            properties: json!({ "id": id }),
            required: &["id"],
            uses_memory: false,
            runs_code: false,
            check: |_, _| Check {
                default: Policy::Ask,
                always_ask: false,
                reason: "This deletes one of your webhooks.".into(),
            },
            run: |ctx, args| Box::pin(delete_tool(ctx, args)),
        },
    ]
}

async fn list(ctx: &ToolContext, _: Value) -> Result<String, ToolError> {
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut tx = begin(&ctx.pool, &ctx.actor).await?;
    let mut lines = Vec::new();
    for w in store::list(&mut tx, user_id).await? {
        if w.profile_id != ctx.profile_id && !(w.profile_id.is_none() && ctx.space.global) {
            continue;
        }
        let last = store::deliveries(&mut tx, user_id, w.id, None, 3).await?;
        let last = last.iter().map(|d| {
            let output: Option<String> = d.output.as_ref().map(|o| o.chars().take(300).collect());
            json!({ "received": d.received_at.to_string(), "state": d.state, "output": output })
        });
        let line = json!({
            "id": w.id, "name": w.name, "source": w.source, "verification": w.verification,
            "enabled": w.enabled, "text": w.text, "code": w.code, "last": last.collect::<Vec<_>>(),
        });
        lines.push(line.to_string());
    }
    Ok(match lines.is_empty() {
        true => "There are none.".into(),
        false => lines.join("\n"),
    })
}

async fn save_tool(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Option<Uuid>,
        name: String,
        source: Option<String>,
        code: Option<String>,
        text: Option<String>,
    }
    let args: Args = arguments(args)?;
    let user_id = ctx.actor.user_id.expect("chats belong to users");
    let mut old = None;
    if let Some(id) = args.id {
        let mut tx = begin(&ctx.pool, &ctx.actor).await?;
        let all = store::list(&mut tx, user_id).await?;
        old = all.into_iter().find(|w| {
            w.id == id
                && (w.profile_id == ctx.profile_id || (w.profile_id.is_none() && ctx.space.global))
        });
        if old.is_none() {
            return Err(said("There is no such webhook."));
        }
    }
    let kept = old.as_ref();
    let new = NewWebhook {
        id: args.id,
        name: args.name,
        source: args
            .source
            .unwrap_or_else(|| kept.map_or("address".into(), |w| w.source.clone())),
        // Only people set up how senders are verified, since they have to
        // know the secret, and the assistant must not weaken it.
        verification: kept.map_or("none".into(), |w| w.verification.clone()),
        header: kept.and_then(|w| w.header.clone()),
        secret: None,
        code: args.code.or_else(|| kept?.code.clone()),
        text: args.text.or_else(|| kept?.text.clone()),
        profile_id: kept.map_or(ctx.profile_id, |w| w.profile_id),
        model_id: kept.and_then(|w| w.model_id),
        chat_id: kept.and_then(|w| w.chat_id),
        enabled: kept.is_none_or(|w| w.enabled),
    };
    let (saved, token) = save(&ctx.pool, ctx.tools.vault(), &ctx.actor, new).await?;
    let address = match token {
        Some(token) => {
            let base = ctx
                .settings
                .system(keys::PUBLIC_URL)
                .await
                .map_err(internal)?;
            let base = base.as_str().unwrap_or_default().to_owned();
            format!(" Its address, shown only now: {base}{PATH}{token}")
        }
        None => String::new(),
    };
    Ok(format!("Saved as {}.{address}", saved.id))
}

/// Followed by the secret of an address.
pub const PATH: &str = "/v1/hooks/";

pub async fn delete(pool: &PgPool, actor: &Actor, id: Uuid) -> Result<(), ToolError> {
    let user_id = actor.user_id.expect("webhooks belong to users");
    let mut tx = begin(pool, actor).await?;
    if !store::delete(&mut tx, user_id, id).await? {
        return Err(said("There is no such webhook."));
    }
    audit::record(&mut tx, actor, "webhook.delete", &id.to_string(), json!({})).await?;
    Ok(tx.commit().await.map_err(DbError::from)?)
}

/// Gives it another address, and returns the secret in it.
pub async fn renew(pool: &PgPool, actor: &Actor, id: Uuid) -> Result<String, ToolError> {
    let user_id = actor.user_id.expect("webhooks belong to users");
    let mut tx = begin(pool, actor).await?;
    let all = store::list(&mut tx, user_id).await?;
    let found = all
        .into_iter()
        .find(|w| w.id == id && w.token_hash.is_some());
    let mut webhook = found.ok_or_else(|| said("this webhook has no address"))?;
    let token = token();
    webhook.token_hash = Some(Sha256::digest(token.as_bytes()).to_vec());
    store::save(&mut tx, &webhook).await?;
    audit::record(
        &mut tx,
        actor,
        "webhook.address",
        &id.to_string(),
        json!({}),
    )
    .await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(token)
}

async fn delete_tool(ctx: &ToolContext, args: Value) -> Result<String, ToolError> {
    #[derive(Deserialize)]
    struct Args {
        id: Uuid,
    }
    let args: Args = arguments(args)?;
    delete(&ctx.pool, &ctx.actor, args.id).await?;
    Ok("Deleted.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn webhook(verification: &str) -> Webhook {
        Webhook {
            id: Uuid::nil(),
            user_id: Uuid::nil(),
            profile_id: None,
            name: "w".into(),
            source: "address".into(),
            token_hash: None,
            verification: verification.into(),
            header: Some("x-gitlab-token".into()),
            secret: None,
            code: None,
            text: None,
            model_id: None,
            chat_id: None,
            enabled: true,
            permissions: Vec::new(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn check(kind: &str, secret: &str, headers: Value, body: &str, now: i64) -> bool {
        let headers = headers.as_object().unwrap();
        verify(&webhook(kind), secret, headers, body.as_bytes(), now).is_ok()
    }

    #[test]
    fn signatures_are_checked_as_published() {
        // From GitHub's documentation on validating webhook deliveries.
        let secret = "It's a Secret to Everybody";
        let good = json!({ "x-hub-signature-256":
            "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17" });
        assert!(check("github", secret, good.clone(), "Hello, World!", 0));
        assert!(!check("github", secret, good, "Hello, World?", 0));
        assert!(!check("github", secret, json!({}), "Hello, World!", 0));

        // From the Standard Webhooks reference libraries.
        let secret = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
        let headers = json!({
            "webhook-id": "msg_p5jXN8AQM9LWM0D4loKWxJek", "webhook-timestamp": "1614265330",
            "webhook-signature": "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=",
        });
        let body = r#"{"test": 2432232314}"#;
        assert!(check("standard", secret, headers.clone(), body, 1614265330));
        assert!(!check(
            "standard",
            secret,
            headers.clone(),
            body,
            1614265330 + 301
        ));
        assert!(!check("standard", secret, headers, "{}", 1614265330));

        let right = json!({ "x-gitlab-token": "open sesame" });
        assert!(check("header", "open sesame", right, "", 0));
        assert!(!check("header", "open sesame", json!({}), "", 0));
    }
}
