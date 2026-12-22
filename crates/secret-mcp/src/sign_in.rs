//! Signing in to a server with OAuth. A person approves it in a browser, and
//! their own app then hands over the address they were sent back to, so that
//! nobody can be tricked into connecting their account for someone else.

use std::pin::Pin;
use std::sync::Arc;

use rmcp::transport::auth::{
    AuthError, AuthorizationCallback, AuthorizationManager, CredentialStore,
    InMemoryCredentialStore, OAuthClientConfig, StoredCredentials,
};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{McpError, Result, explain};

type Later<'a, T> = Pin<Box<dyn Future<Output = std::result::Result<T, String>> + Send + 'a>>;

/// Where a sign-in is kept. It holds keys, so it must be encrypted.
pub trait Keep: Send + Sync {
    fn load(&self) -> Later<'_, Option<String>>;
    /// `None` when it is of no use any more.
    fn save(&self, sign_in: Option<String>) -> Later<'_, ()>;
}

/// What is kept.
#[derive(Serialize, Deserialize)]
pub struct Kept {
    client_secret: Option<String>,
    credentials: StoredCredentials,
}

struct Store {
    keep: Arc<dyn Keep>,
    client_secret: Option<String>,
}

fn parse(text: &str) -> std::result::Result<Kept, AuthError> {
    serde_json::from_str(text).map_err(|e| AuthError::CredentialStoreError(e.to_string()))
}

#[async_trait::async_trait]
impl CredentialStore for Store {
    async fn load(&self) -> std::result::Result<Option<StoredCredentials>, AuthError> {
        let text = self
            .keep
            .load()
            .await
            .map_err(AuthError::CredentialStoreError)?;
        Ok(text.map(|t| parse(&t)).transpose()?.map(|k| k.credentials))
    }

    async fn save(&self, credentials: StoredCredentials) -> std::result::Result<(), AuthError> {
        let kept = Kept {
            client_secret: self.client_secret.clone(),
            credentials,
        };
        let text = serde_json::to_string(&kept).expect("plain data");
        let saved = self.keep.save(Some(text)).await;
        saved.map_err(AuthError::CredentialStoreError)
    }

    async fn clear(&self) -> std::result::Result<(), AuthError> {
        self.keep
            .save(None)
            .await
            .map_err(AuthError::CredentialStoreError)
    }
}

async fn manager(url: &str, public_only: bool) -> Result<AuthorizationManager> {
    // Both check the addresses of whatever the server refers to.
    let manager = match public_only {
        true => AuthorizationManager::new(url).await,
        false => AuthorizationManager::new_allowing_private_addresses(url).await,
    };
    manager.map_err(explain)
}

/// Uses an earlier sign-in, renewing it when needed.
pub(crate) async fn restore(
    url: &str,
    public_only: bool,
    keep: Arc<dyn Keep>,
) -> Result<AuthorizationManager> {
    let text = keep.load().await.map_err(McpError::Failed)?;
    let kept = parse(&text.ok_or(McpError::SignInNeeded)?).map_err(explain)?;
    let mut manager = manager(url, public_only).await?;
    manager.set_credential_store(Store {
        keep,
        client_secret: kept.client_secret.clone(),
    });
    if !manager.initialize_from_store().await.map_err(explain)? {
        return Err(McpError::SignInNeeded);
    }
    if let Some(secret) = kept.client_secret {
        // Not sent anywhere: only new sign-ins have a page to return to.
        let config = OAuthClientConfig::new(kept.credentials.client_id, url);
        let config = config.with_client_secret(secret);
        manager.configure_client(config).map_err(explain)?;
    }
    Ok(manager)
}

/// A sign-in that waits for the person to approve it.
pub struct SignIn {
    manager: AuthorizationManager,
    store: InMemoryCredentialStore,
    client_secret: Option<String>,
    /// The page to open in a browser.
    pub url: String,
}

impl SignIn {
    /// `return_to` is where the browser goes afterwards. `client` is an id
    /// and perhaps a secret, for servers that do not give them out freely.
    pub async fn begin(
        url: &str,
        public_only: bool,
        return_to: &str,
        client: Option<(String, Option<String>)>,
    ) -> Result<SignIn> {
        let mut manager = manager(url, public_only).await?;
        let found = manager.resolve_metadata().await.map_err(explain)?;
        if !found.source.is_discovered() {
            return Err(McpError::Failed(
                "this server does not say how to sign in".into(),
            ));
        }
        manager.set_metadata(found.metadata);
        let store = InMemoryCredentialStore::new();
        manager.set_credential_store(store.clone());

        // Servers tell apps on a website from those on a device by this.
        let kind = if return_to.starts_with("https:") {
            "web"
        } else {
            "native"
        };
        let config = |id: String| OAuthClientConfig::new(id, return_to).with_application_type(kind);
        let scopes = manager.select_initial_scopes(&[]).await;
        let scopes: Vec<&str> = scopes.iter().map(String::as_str).collect();
        let client_secret = match client {
            Some((id, secret)) => {
                let mut config = config(id);
                config.client_secret = secret.clone();
                manager.configure_client(config).map_err(explain)?;
                secret
            }
            None => {
                // The only way to set the kind before there is an id.
                let unnamed = config("unregistered".into());
                manager.configure_client(unnamed).map_err(explain)?;
                let registered = manager.register_client("Secret", return_to, &scopes).await;
                registered.map_err(explain)?.client_secret
            }
        };
        let url = manager
            .get_authorization_url(&scopes)
            .await
            .map_err(explain)?;
        // It is opened on the person's device, so it must be a web page.
        if !Url::parse(&url).is_ok_and(|u| matches!(u.scheme(), "https" | "http")) {
            return Err(McpError::Failed(
                "this server's sign-in page is not a web page".into(),
            ));
        }
        Ok(SignIn {
            manager,
            store,
            client_secret,
            url,
        })
    }

    /// `returned` is the address the browser was sent to. Returns what to
    /// [`Keep`].
    pub async fn finish(&self, returned: &str) -> Result<String> {
        let refused = Url::parse(returned).ok().and_then(|url| {
            let error = url.query_pairs().find(|(name, _)| name == "error");
            error.map(|(_, why)| why.into_owned())
        });
        if let Some(why) = refused {
            let why: String = why.chars().take(200).collect();
            return Err(McpError::Failed(format!("the sign-in was refused: {why}")));
        }
        let back = AuthorizationCallback::from_redirect_url(returned).map_err(explain)?;
        let exchange = self.manager.exchange_code_for_token_with_issuer(
            &back.code,
            &back.csrf_token,
            back.issuer.as_deref(),
        );
        exchange.await.map_err(explain)?;
        let credentials = self.store.load().await.map_err(explain)?;
        let kept = Kept {
            client_secret: self.client_secret.clone(),
            credentials: credentials.ok_or(McpError::SignInNeeded)?,
        };
        Ok(serde_json::to_string(&kept).expect("plain data"))
    }
}
