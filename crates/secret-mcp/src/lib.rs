//! Speaking with MCP servers. Where they run, who may use them, and what is
//! remembered about them is decided elsewhere.

mod sign_in;

pub use sign_in::{Keep, Kept, SignIn};

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use reqwest::Client as Http;
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, ClientConfig, ContentBlock, GetPromptRequestParams, Implementation,
    ReadResourceRequestParams, ResourceContents,
};
use rmcp::service::{
    ClientInitializeError, NotificationContext, RoleClient, RunningService, serve_client,
};
use rmcp::transport::DynamicTransportError;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::auth::{AuthClient, AuthError};
use rmcp::transport::streamable_http_client::{
    AuthRequiredError, StreamableHttpClientTransportConfig, StreamableHttpError,
};
use secret_models::PublicOnly;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite};

/// More would drown anything else.
const MAX_TOOLS: usize = 500;

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("this server needs you to sign in")]
    SignInNeeded,
    #[error("{0}")]
    Failed(String),
}

pub type Result<T> = std::result::Result<T, McpError>;

/// The error inside another, also where the library does not say so.
fn inside<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a (dyn std::error::Error + 'static)> {
    if let Some(ClientInitializeError::TransportError { error, .. }) = error.downcast_ref() {
        return Some(error);
    }
    if let Some(StreamableHttpError::<reqwest::Error>::Client(error)) = error.downcast_ref() {
        return Some(error);
    }
    error.source()
}

/// Sorts out errors by whether signing in would help. The library wraps them
/// in several layers.
fn explain(error: impl std::error::Error + 'static) -> McpError {
    let mut texts: Vec<String> = Vec::new();
    let mut next: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    while let Some(e) = next {
        let refused = matches!(
            e.downcast_ref::<AuthError>(),
            Some(AuthError::AuthorizationRequired | AuthError::TokenRefreshRejected(_))
        );
        if refused || e.is::<AuthRequiredError>() {
            return McpError::SignInNeeded;
        }
        // This layer only names the library's types.
        let named = e.is::<ClientInitializeError>() || e.is::<DynamicTransportError>();
        let text = match named && inside(e).is_some() {
            true => String::new(),
            false => e.to_string(),
        };
        // Most repeat the one inside.
        if !texts.iter().any(|t| t.contains(&text)) {
            texts.push(text);
        }
        next = inside(e);
    }
    let text: String = texts.join(": ").chars().take(1000).collect();
    McpError::Failed(text)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResourceInfo {
    pub uri: String,
    pub name: String,
    pub description: Option<String>,
    pub media_type: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptInfo {
    pub name: String,
    pub description: Option<String>,
    pub arguments: Vec<PromptArgumentInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptArgumentInfo {
    pub name: String,
    pub description: Option<String>,
    pub required: bool,
}

/// A piece of what a server answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    File { data: Vec<u8>, media_type: String },
}

/// Where a server on the network is.
pub struct Remote {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    /// Refuse addresses inside this network.
    pub public_only: bool,
    /// Where a sign-in is kept, if there was one.
    pub sign_in: Option<Arc<dyn Keep>>,
}

struct Handler {
    changed: Arc<AtomicBool>,
}

impl ClientHandler for Handler {
    fn get_info(&self) -> ClientConfig {
        // Offers servers nothing: they cannot ask for files, models, or input.
        let name = Implementation::new("Secret", env!("CARGO_PKG_VERSION"));
        ClientConfig::new(Default::default(), name)
    }

    async fn on_tool_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.changed.store(true, Ordering::Relaxed);
    }
}

/// A server that is connected. Dropping it disconnects.
pub struct Client {
    service: RunningService<RoleClient, Handler>,
    changed: Arc<AtomicBool>,
}

fn http(public_only: bool) -> Http {
    // A redirect could take the headers, which may be keys, elsewhere.
    let builder = Http::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(Policy::none());
    let builder = match public_only {
        // A proxy would resolve names itself, avoiding the check.
        true => builder.no_proxy().dns_resolver(Arc::new(PublicOnly)),
        false => builder,
    };
    builder.build().expect("a valid HTTP client")
}

impl Client {
    /// A server that is spoken with over its input and output.
    pub async fn over_streams(
        read: impl AsyncRead + Send + Unpin + 'static,
        write: impl AsyncWrite + Send + Unpin + 'static,
    ) -> Result<Client> {
        let changed = Arc::<AtomicBool>::default();
        let handler = Handler {
            changed: changed.clone(),
        };
        let service = serve_client(handler, (read, write))
            .await
            .map_err(explain)?;
        Ok(Client { service, changed })
    }

    pub async fn over_http(remote: Remote) -> Result<Client> {
        let mut headers = std::collections::HashMap::new();
        for (name, value) in &remote.headers {
            let bad = |_| McpError::Failed(format!("the header {name} is not valid"));
            let key = HeaderName::try_from(name.as_str()).map_err(|_| bad(()))?;
            let mut value = HeaderValue::try_from(value.as_str()).map_err(|_| bad(()))?;
            value.set_sensitive(true);
            headers.insert(key, value);
        }
        let config = StreamableHttpClientTransportConfig::with_uri(remote.url.as_str())
            .custom_headers(headers);
        let http = http(remote.public_only);
        let changed = Arc::<AtomicBool>::default();
        let handler = Handler {
            changed: changed.clone(),
        };
        let service = match remote.sign_in {
            None => {
                let transport = StreamableHttpClientTransport::with_client(http, config);
                serve_client(handler, transport).await
            }
            Some(keep) => {
                let manager = sign_in::restore(&remote.url, remote.public_only, keep).await?;
                let client = AuthClient::new(http, manager);
                let transport = StreamableHttpClientTransport::with_client(client, config);
                serve_client(handler, transport).await
            }
        };
        let service = service.map_err(explain)?;
        Ok(Client { service, changed })
    }

    pub fn is_closed(&self) -> bool {
        self.service.is_closed() || self.service.is_transport_closed()
    }

    /// Whether the server said, since this was last asked, that its tools
    /// are different now.
    pub fn tools_changed(&self) -> bool {
        self.changed.swap(false, Ordering::Relaxed)
    }

    fn offers(&self, what: &str) -> bool {
        let Some(info) = self.service.peer_info() else {
            return false;
        };
        match what {
            "tools" => info.capabilities.tools.is_some(),
            "resources" => info.capabilities.resources.is_some(),
            _ => info.capabilities.prompts.is_some(),
        }
    }

    pub async fn tools(&self) -> Result<Vec<ToolInfo>> {
        if !self.offers("tools") {
            return Ok(Vec::new());
        }
        let all = self.service.list_all_tools().await.map_err(explain)?;
        let tools = all.into_iter().take(MAX_TOOLS).map(|t| {
            let mut parameters = Value::Object((*t.input_schema).clone());
            parameters["type"] = json!("object");
            let description = t.description.as_deref().or(t.title.as_deref());
            ToolInfo {
                name: t.name.into_owned(),
                description: description.unwrap_or_default().chars().take(4000).collect(),
                parameters,
            }
        });
        Ok(tools.collect())
    }

    pub async fn resources(&self) -> Result<Vec<ResourceInfo>> {
        if !self.offers("resources") {
            return Ok(Vec::new());
        }
        let all = self.service.list_all_resources().await.map_err(explain)?;
        let resources = all.into_iter().map(|r| ResourceInfo {
            uri: r.uri,
            name: r.title.unwrap_or(r.name),
            description: r.description,
            media_type: r.mime_type,
        });
        Ok(resources.collect())
    }

    pub async fn prompts(&self) -> Result<Vec<PromptInfo>> {
        if !self.offers("prompts") {
            return Ok(Vec::new());
        }
        let all = self.service.list_all_prompts().await.map_err(explain)?;
        let prompts = all.into_iter().map(|p| PromptInfo {
            name: p.name,
            description: p.description.or(p.title),
            arguments: p
                .arguments
                .unwrap_or_default()
                .into_iter()
                .map(|a| PromptArgumentInfo {
                    name: a.name,
                    description: a.description,
                    required: a.required.unwrap_or(false),
                })
                .collect(),
        });
        Ok(prompts.collect())
    }

    /// The answer, and whether the tool says it worked.
    pub async fn call(
        &self,
        tool: &str,
        arguments: Map<String, Value>,
    ) -> Result<(bool, Vec<Part>)> {
        let params = CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments);
        let result = self.service.call_tool(params).await.map_err(explain)?;
        let mut parts: Vec<Part> = result.content.into_iter().map(part).collect();
        // Servers that send both are meant to repeat it as text.
        if parts.is_empty()
            && let Some(value) = result.structured_content
        {
            parts.push(Part::Text(value.to_string()));
        }
        Ok((result.is_error != Some(true), parts))
    }

    pub async fn read(&self, uri: &str) -> Result<Vec<Part>> {
        let params = ReadResourceRequestParams::new(uri);
        let result = self.service.read_resource(params).await.map_err(explain)?;
        Ok(result.contents.into_iter().map(contents).collect())
    }

    /// The messages of a prompt, each with who says it.
    pub async fn prompt(
        &self,
        name: &str,
        arguments: Map<String, Value>,
    ) -> Result<Vec<(String, Part)>> {
        let params = GetPromptRequestParams::new(name).with_arguments(arguments);
        let result = self.service.get_prompt(params).await.map_err(explain)?;
        let messages = result.messages.into_iter().map(|m| {
            let role = serde_json::to_value(&m.role).ok();
            let role = role.and_then(|r| r.as_str().map(str::to_owned));
            (role.unwrap_or_else(|| "user".into()), part(m.content))
        });
        Ok(messages.collect())
    }
}

fn file(data: &str, media_type: Option<String>) -> Part {
    match BASE64_STANDARD.decode(data.trim()) {
        Ok(data) => Part::File {
            data,
            media_type: media_type.unwrap_or_else(|| "application/octet-stream".into()),
        },
        Err(_) => Part::Text("[a file that could not be decoded]".into()),
    }
}

fn unknown() -> Part {
    Part::Text("[something this version of Secret cannot show]".into())
}

fn contents(contents: ResourceContents) -> Part {
    match contents {
        ResourceContents::TextResourceContents { text, .. } => Part::Text(text),
        ResourceContents::BlobResourceContents {
            blob, mime_type, ..
        } => file(&blob, mime_type),
        _ => unknown(),
    }
}

fn part(block: ContentBlock) -> Part {
    match block {
        ContentBlock::Text(text) => Part::Text(text.text),
        ContentBlock::Image(image) => file(&image.data, Some(image.mime_type)),
        ContentBlock::Audio(audio) => file(&audio.data, Some(audio.mime_type)),
        ContentBlock::Resource(embedded) => contents(embedded.resource),
        ContentBlock::ResourceLink(link) => {
            Part::Text(format!("[resource {}: {}]", link.name, link.uri))
        }
        _ => unknown(),
    }
}
