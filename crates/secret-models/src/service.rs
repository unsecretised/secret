//! Managing endpoints, models, and the jobs models are assigned to.

use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use reqwest::redirect::Policy;
use secret_db::models::{self as store, Endpoint, Model};
use secret_db::{DbError, PgPool, audit, begin, begin_system};
use secret_settings::{SettingsError, SettingsService, keys};
use secret_types::{Actor, Permission};
use serde_json::json;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use secret_vault::{Vault, VaultError};

use crate::address::{PublicOnly, is_allowed_literal};
use crate::client::{self, ChatMessage, ChatStream, ModelError, SpeechStream, ToolSpec, Voice};

/// What a model can do beyond writing text.
pub const CAPABILITIES: [&str; 7] = [
    "tools",
    "vision",
    "reasoning",
    "embeddings",
    "reranking",
    "transcription",
    "speech",
];

/// A job that models are assigned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Answers people.
    Chat,
    /// Small jobs, such as titles and summaries.
    Utility,
    Embeddings,
    Reranking,
    /// Writes down what people say.
    Transcription,
    /// Reads answers aloud.
    Speech,
}

impl Role {
    pub const ALL: [Role; 6] = [
        Role::Chat,
        Role::Utility,
        Role::Embeddings,
        Role::Reranking,
        Role::Transcription,
        Role::Speech,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Chat => "chat",
            Role::Utility => "utility",
            Role::Embeddings => "embeddings",
            Role::Reranking => "reranking",
            Role::Transcription => "transcription",
            Role::Speech => "speech",
        }
    }

    pub fn parse(s: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.as_str() == s)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ModelServiceError {
    #[error("{0}")]
    Invalid(String),
    #[error("this needs the {} permission", .0.as_str())]
    NotPermitted(Permission),
    #[error("there is no such {0}")]
    NotFound(&'static str),
    #[error("you already have an endpoint with that name")]
    NameTaken,
    #[error("the address changed, so enter the API key again, or remove it")]
    KeyNeeded,
    #[error("no model is set up for this; add an endpoint and assign the {} role", .0.as_str())]
    NoModel(Role),
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Db(#[from] DbError),
}

pub type Result<T> = std::result::Result<T, ModelServiceError>;

pub struct NewEndpoint {
    pub name: String,
    pub base_url: String,
    pub api_key: Option<String>,
    /// Available to everyone.
    pub shared: bool,
    /// Runs on this machine.
    pub is_local: bool,
    pub max_concurrent: i32,
}

#[derive(Default)]
pub struct EndpointChanges {
    pub name: Option<String>,
    pub base_url: Option<String>,
    /// `Some(None)` removes the key.
    pub api_key: Option<Option<String>>,
    pub is_local: Option<bool>,
    pub max_concurrent: Option<i32>,
}

pub struct TestReport {
    pub milliseconds: u64,
    pub models: usize,
}

/// A model that is ready to be called.
#[derive(Clone)]
pub struct Target {
    pub model_id: Uuid,
    pub model: String,
    pub context_length: Option<i32>,
    pub endpoint_id: Uuid,
    pub endpoint: String,
    pub base_url: String,
    pub is_local: bool,
    pub max_concurrent: i32,
    pub allow_private: bool,
    /// Offer tools in the server's own format.
    pub native_tools: bool,
    /// It can see images.
    pub vision: bool,
    pub api_key: Option<Zeroizing<String>>,
}

#[derive(Clone)]
pub struct ModelService {
    pool: PgPool,
    settings: SettingsService,
    vault: Vault,
    any_address: Client,
    public_only: Client,
}

fn require(actor: &Actor, permission: Permission) -> Result<()> {
    if actor.can(permission) {
        Ok(())
    } else {
        Err(ModelServiceError::NotPermitted(permission))
    }
}

/// Shared endpoints belong to the system, others to their user.
fn may_change(actor: &Actor, owner: Option<Uuid>) -> Result<()> {
    match owner {
        None => require(actor, Permission::SystemConfigure),
        Some(_) => require(actor, Permission::SettingsWrite),
    }
}

fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(ModelServiceError::Invalid(
            "name must be 1 to 100 characters".into(),
        ));
    }
    Ok(name.to_owned())
}

fn check_url(text: &str, allow_private: bool) -> Result<String> {
    let bad = |why: &str| ModelServiceError::Invalid(format!("base_url {why}"));
    let url = Url::parse(text.trim())
        .map_err(|_| bad("must be a full address, like https://api.example.com/v1"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(bad("must start with http:// or https://"));
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(bad("must not contain a user name, query, or fragment"));
    }
    if !allow_private {
        if url.scheme() != "https" {
            return Err(bad("must use https"));
        }
        if !is_allowed_literal(&url) {
            return Err(bad("must be a public address"));
        }
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn check_key(key: Option<String>) -> Result<Option<String>> {
    let key = key.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty());
    if key
        .as_ref()
        .is_some_and(|k| k.len() > 4096 || !k.bytes().all(|b| b.is_ascii_graphic()))
    {
        return Err(ModelServiceError::Invalid(
            "api_key must be printable text without spaces".into(),
        ));
    }
    Ok(key)
}

fn origin(url: &str) -> Option<url::Origin> {
    Url::parse(url).ok().map(|u| u.origin())
}

/// A first guess from the name. Users can correct it.
fn guess_capabilities(name: &str) -> Vec<String> {
    let name = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    let guess = if has(&["rerank"]) {
        "reranking"
    } else if has(&["embed"]) {
        "embeddings"
    } else if has(&["whisper", "parakeet", "transcri"]) {
        "transcription"
    } else if has(&["tts", "kokoro", "chatterbox", "orpheus"]) {
        "speech"
    } else {
        // Most current chat models can. If the server objects, tools are
        // described in the prompt instead.
        "tools"
    };
    vec![guess.to_owned()]
}

impl ModelService {
    pub fn new(pool: PgPool, settings: SettingsService, vault: Vault) -> Self {
        // A redirect could carry the request, though not the key, somewhere
        // unchecked. Model servers have no need for them.
        let builder = || {
            Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .redirect(Policy::none())
        };
        let build = |b: reqwest::ClientBuilder| b.build().expect("a valid HTTP client");
        ModelService {
            pool,
            settings,
            vault,
            any_address: build(builder()),
            // A proxy would resolve names itself, avoiding the address check.
            public_only: build(builder().no_proxy().dns_resolver(Arc::new(PublicOnly))),
        }
    }

    /// What keys are encrypted with.
    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    fn client(&self, allow_private: bool) -> &Client {
        if allow_private {
            &self.any_address
        } else {
            &self.public_only
        }
    }

    fn seal(&self, id: Uuid, key: Option<String>) -> Option<Vec<u8>> {
        key.map(|k| self.vault.seal(&format!("endpoint:{id}"), &k))
    }

    fn unseal(&self, e: &Endpoint) -> Result<Option<Zeroizing<String>>> {
        let open = |sealed: &Vec<u8>| self.vault.unseal(&format!("endpoint:{}", e.id), sealed);
        Ok(e.api_key.as_ref().map(open).transpose()?)
    }

    // ---- Endpoints ----

    pub async fn endpoints(&self, actor: &Actor) -> Result<Vec<Endpoint>> {
        let mut tx = begin(&self.pool, actor).await?;
        Ok(store::endpoints(&mut tx).await?)
    }

    pub async fn endpoint(&self, actor: &Actor, id: Uuid) -> Result<Endpoint> {
        let mut tx = begin(&self.pool, actor).await?;
        store::endpoint(&mut tx, id)
            .await?
            .ok_or(ModelServiceError::NotFound("endpoint"))
    }

    pub async fn add_endpoint(&self, actor: &Actor, new: NewEndpoint) -> Result<Endpoint> {
        let owner = if new.shared { None } else { actor.user_id };
        may_change(actor, owner)?;
        // Only someone who configures this machine may point Secret at it.
        let trusted = actor.can(Permission::SystemConfigure);
        if new.is_local && !trusted {
            return Err(ModelServiceError::NotPermitted(Permission::SystemConfigure));
        }
        let id = Uuid::now_v7();
        let endpoint = Endpoint {
            id,
            user_id: owner,
            name: check_name(&new.name)?,
            base_url: check_url(&new.base_url, trusted)?,
            is_local: new.is_local,
            allow_private: trusted,
            max_concurrent: check_limit(new.max_concurrent)?,
            api_key: self.seal(id, check_key(new.api_key)?),
        };
        self.save(actor, &endpoint, "endpoint.add").await?;
        Ok(endpoint)
    }

    pub async fn change_endpoint(
        &self,
        actor: &Actor,
        id: Uuid,
        changes: EndpointChanges,
    ) -> Result<Endpoint> {
        let mut endpoint = self.endpoint(actor, id).await?;
        may_change(actor, endpoint.user_id)?;
        let trusted = actor.can(Permission::SystemConfigure);
        if let Some(name) = changes.name {
            endpoint.name = check_name(&name)?;
        }
        if let Some(limit) = changes.max_concurrent {
            endpoint.max_concurrent = check_limit(limit)?;
        }
        if let Some(is_local) = changes.is_local
            && is_local != endpoint.is_local
        {
            require(actor, Permission::SystemConfigure)?;
            endpoint.is_local = is_local;
        }
        if let Some(url) = changes.base_url {
            let url = check_url(&url, trusted)?;
            // Otherwise, changing the address would reveal the key to
            // whoever runs the new one.
            let moved = origin(&url) != origin(&endpoint.base_url);
            if moved && endpoint.api_key.is_some() && changes.api_key.is_none() {
                return Err(ModelServiceError::KeyNeeded);
            }
            endpoint.base_url = url;
            endpoint.allow_private = trusted;
        }
        if let Some(key) = changes.api_key {
            endpoint.api_key = self.seal(id, check_key(key)?);
        }
        self.save(actor, &endpoint, "endpoint.change").await?;
        Ok(endpoint)
    }

    async fn save(&self, actor: &Actor, endpoint: &Endpoint, action: &str) -> Result<()> {
        let mut tx = begin(&self.pool, actor).await?;
        store::save_endpoint(&mut tx, endpoint).await.map_err(|e| {
            if e.is_unique_violation() {
                ModelServiceError::NameTaken
            } else {
                e.into()
            }
        })?;
        let detail = json!({
            "name": endpoint.name, "base_url": endpoint.base_url,
            "shared": endpoint.user_id.is_none(), "has_key": endpoint.api_key.is_some(),
        });
        audit::record(&mut tx, actor, action, &endpoint.id.to_string(), detail).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    pub async fn delete_endpoint(&self, actor: &Actor, id: Uuid) -> Result<()> {
        let endpoint = self.endpoint(actor, id).await?;
        may_change(actor, endpoint.user_id)?;
        let mut tx = begin(&self.pool, actor).await?;
        store::delete_endpoint(&mut tx, id).await?;
        let detail = json!({ "name": endpoint.name });
        audit::record(&mut tx, actor, "endpoint.delete", &id.to_string(), detail).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// Connects to an endpoint and records the models it offers.
    pub async fn test_endpoint(&self, actor: &Actor, id: Uuid) -> Result<TestReport> {
        let endpoint = self.endpoint(actor, id).await?;
        may_change(actor, endpoint.user_id)?;
        let key = self.unseal(&endpoint)?;
        let started = Instant::now();
        let client = self.client(endpoint.allow_private);
        let key = key.as_ref().map(|k| k.as_str());
        let found = client::list_models(client, &endpoint.base_url, key).await?;
        let milliseconds = started.elapsed().as_millis() as u64;
        let found: Vec<_> = found
            .into_iter()
            .take(2000)
            .map(|m| {
                let capabilities = guess_capabilities(&m.name);
                (m.name, m.context_length, capabilities)
            })
            .collect();
        let mut tx = begin(&self.pool, actor).await?;
        store::record_models(&mut tx, &endpoint, &found).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok(TestReport {
            milliseconds,
            models: found.len(),
        })
    }

    // ---- Models ----

    pub async fn models(&self, actor: &Actor) -> Result<Vec<Model>> {
        let mut tx = begin(&self.pool, actor).await?;
        Ok(store::models(&mut tx).await?)
    }

    pub async fn model(&self, actor: &Actor, id: Uuid) -> Result<Model> {
        let mut tx = begin(&self.pool, actor).await?;
        store::model(&mut tx, id)
            .await?
            .ok_or(ModelServiceError::NotFound("model"))
    }

    /// Corrects what is known about a model.
    pub async fn edit_model(
        &self,
        actor: &Actor,
        id: Uuid,
        context_length: Option<i32>,
        capabilities: &[String],
    ) -> Result<Model> {
        let model = self.model(actor, id).await?;
        may_change(actor, model.user_id)?;
        if context_length.is_some_and(|n| n < 512) {
            return Err(ModelServiceError::Invalid(
                "context_length must be at least 512".into(),
            ));
        }
        if let Some(bad) = capabilities
            .iter()
            .find(|c| !CAPABILITIES.contains(&c.as_str()))
        {
            return Err(ModelServiceError::Invalid(format!(
                "there is no capability named {bad}; use: {}",
                CAPABILITIES.join(", ")
            )));
        }
        let mut tx = begin(&self.pool, actor).await?;
        store::edit_model(&mut tx, id, context_length, capabilities).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.model(actor, id).await
    }

    // ---- Roles ----

    /// Your own assignment for a role, or the shared one if `shared`.
    pub async fn role(&self, actor: &Actor, role: Role, shared: bool) -> Result<Vec<Uuid>> {
        let owner = if shared { None } else { actor.user_id };
        let mut tx = begin(&self.pool, actor).await?;
        Ok(store::role(&mut tx, owner, role.as_str()).await?)
    }

    /// Assigns models to a role, in order of preference. An empty list clears
    /// it, so that the shared assignment applies.
    pub async fn set_role(
        &self,
        actor: &Actor,
        role: Role,
        models: &[Uuid],
        shared: bool,
    ) -> Result<()> {
        let owner = if shared { None } else { actor.user_id };
        may_change(actor, owner)?;
        if models.len() > 10 {
            return Err(ModelServiceError::Invalid(
                "a role can have at most 10 models".into(),
            ));
        }
        for (i, id) in models.iter().enumerate() {
            if models[..i].contains(id) {
                return Err(ModelServiceError::Invalid("a model is listed twice".into()));
            }
            let model = self.model(actor, *id).await?;
            if shared && model.user_id.is_some() {
                return Err(ModelServiceError::Invalid(format!(
                    "{} is on a private endpoint, so not everyone can use it",
                    model.name
                )));
            }
        }
        let mut tx = begin(&self.pool, actor).await?;
        store::set_role(&mut tx, owner, role.as_str(), models).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// The models to try for a job, best first: the one asked for, then the
    /// user's own choices, or the shared ones if they have made none.
    pub async fn candidates(
        &self,
        actor: &Actor,
        role: Role,
        preferred: Option<Uuid>,
    ) -> Result<Vec<Uuid>> {
        let mut assigned = self.role(actor, role, false).await?;
        if assigned.is_empty() {
            assigned = self.role(actor, role, true).await?;
        }
        let visible = self.models(actor).await?;
        let mut result: Vec<Uuid> = Vec::new();
        for id in preferred.into_iter().chain(assigned) {
            if visible.iter().any(|m| m.id == id) && !result.contains(&id) {
                result.push(id);
            }
        }
        // Skip models known to be gone, unless there is nothing else.
        let available = |id: &Uuid| visible.iter().any(|m| m.id == *id && m.available);
        if result.iter().any(available) {
            result.retain(available);
        }
        if result.is_empty() {
            return Err(ModelServiceError::NoModel(role));
        }
        Ok(result)
    }

    pub async fn target(&self, actor: &Actor, model_id: Uuid) -> Result<Target> {
        let model = self.model(actor, model_id).await?;
        let endpoint = self.endpoint(actor, model.endpoint_id).await?;
        let can = |what: &str| model.capabilities.iter().any(|c| c == what);
        let (native_tools, vision) = (can("tools"), can("vision"));
        Ok(Target {
            model_id,
            model: model.name,
            context_length: model.context_length,
            endpoint_id: endpoint.id,
            api_key: self.unseal(&endpoint)?,
            endpoint: endpoint.name,
            base_url: endpoint.base_url,
            is_local: endpoint.is_local,
            max_concurrent: endpoint.max_concurrent,
            allow_private: endpoint.allow_private,
            native_tools,
            vision,
        })
    }

    /// Asks a model for an answer.
    pub async fn chat(
        &self,
        target: &Target,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
    ) -> Result<ChatStream> {
        let idle = self.settings.system(keys::MODEL_IDLE_TIMEOUT).await?;
        let idle = Duration::from_secs(idle.as_u64().expect("validated as an integer"));
        let client = self.client(target.allow_private);
        Ok(client::start_chat(client, target, messages, tools, idle).await?)
    }

    /// One vector for each text, in the same order.
    pub async fn embed(
        &self,
        target: &Target,
        texts: &[&str],
        limit: Duration,
    ) -> Result<Vec<Vec<f32>>> {
        let client = self.client(target.allow_private);
        Ok(client::embed(client, target, texts, limit).await?)
    }

    /// Indexes into `documents`, most relevant first.
    pub async fn rerank(
        &self,
        target: &Target,
        query: &str,
        documents: &[&str],
        limit: Duration,
    ) -> Result<Vec<usize>> {
        let client = self.client(target.allow_private);
        Ok(client::rerank(client, target, query, documents, limit).await?)
    }

    /// What is said in a WAV file. `hint` has words that may come up.
    pub async fn transcribe(
        &self,
        target: &Target,
        wav: Vec<u8>,
        hint: &str,
        limit: Duration,
    ) -> Result<String> {
        let client = self.client(target.allow_private);
        Ok(client::transcribe(client, target, wav, hint, limit).await?)
    }

    /// Reads text aloud. `speed` is 1 for the voice's own pace.
    pub async fn speak(&self, target: &Target, text: &str, voice: &Voice) -> Result<SpeechStream> {
        let idle = self.settings.system(keys::MODEL_IDLE_TIMEOUT).await?;
        let idle = Duration::from_secs(idle.as_u64().expect("validated as an integer"));
        let client = self.client(target.allow_private);
        Ok(client::speak(client, target, text, voice, idle).await?)
    }
}

fn check_limit(limit: i32) -> Result<i32> {
    if (1..=1000).contains(&limit) {
        Ok(limit)
    } else {
        Err(ModelServiceError::Invalid(
            "max_concurrent must be from 1 to 1000".into(),
        ))
    }
}

/// Whether any stored credential needs the master key.
pub async fn vault_in_use(pool: &PgPool) -> Result<bool> {
    let mut tx = begin_system(pool).await?;
    Ok(store::any_sealed(&mut tx).await?)
}

/// Opens the vault, creating the master key only if nothing is encrypted yet.
pub async fn open_vault(pool: &PgPool, source: &secret_vault::KeySource) -> Result<Vault> {
    let may_create = !vault_in_use(pool).await?;
    Ok(Vault::open(source, may_create)?)
}
