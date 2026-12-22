//! Searching the web and reading pages, without a browser. Only public
//! addresses can be reached, so this cannot be used to look around the
//! network that Secret runs in.

pub mod browser;
mod search;

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::{Client, redirect};
use secret_models::{PublicOnly, is_allowed_literal};
use url::Url;

pub use search::{DuckDuckGo, Hit, SearchProvider};

/// The most that is read of a page.
const MAX_BYTES: usize = 10 << 20;
/// Says what this is, and does not pretend to be a browser.
const NAME: &str = "Mozilla/5.0 (compatible; Secret/0.1)";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct WebError(String);

pub type Result<T> = std::result::Result<T, WebError>;

fn failed(text: impl Into<String>) -> WebError {
    WebError(text.into())
}

/// Something fetched from the web.
pub struct Fetched {
    /// After any redirects.
    pub url: String,
    /// Without parameters, such as `text/html`.
    pub media_type: String,
    pub body: Vec<u8>,
}

/// Cheap to clone.
#[derive(Clone)]
pub struct Web {
    client: Client,
    provider: Arc<dyn SearchProvider>,
}

impl Default for Web {
    fn default() -> Web {
        let client = client();
        Web {
            provider: Arc::new(DuckDuckGo::new(client.clone())),
            client,
        }
    }
}

fn client() -> Client {
    let redirects = redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            attempt.error("too many redirects")
        } else if !is_allowed(attempt.url()) {
            attempt.error("it redirects to an address that is not public")
        } else {
            attempt.follow()
        }
    });
    Client::builder()
        .user_agent(NAME)
        .redirect(redirects)
        .dns_resolver(Arc::new(PublicOnly))
        // A proxy would look names up itself.
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("a valid HTTP client")
}

fn is_allowed(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && is_allowed_literal(url)
}

/// An error with its causes, which say more than the error itself.
fn explain(error: reqwest::Error) -> WebError {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut cause = std::error::Error::source(&error);
    while let Some(c) = cause {
        text = c.to_string();
        cause = c.source();
    }
    failed(text)
}

impl Web {
    pub fn with_provider(provider: Arc<dyn SearchProvider>) -> Web {
        Web {
            client: client(),
            provider,
        }
    }

    pub async fn search(&self, query: &str) -> Result<Vec<Hit>> {
        self.provider.search(query).await
    }

    pub async fn fetch(&self, url: &str) -> Result<Fetched> {
        let url = Url::parse(url).map_err(|e| failed(format!("that is not a web address: {e}")))?;
        if !is_allowed(&url) {
            return Err(failed("only public http and https addresses can be opened"));
        }
        let response = self.client.get(url).send().await.map_err(explain)?;
        let status = response.status();
        if !status.is_success() {
            return Err(failed(format!("the server answered {status}")));
        }
        let url = response.url().to_string();
        let kind = response.headers().get("content-type");
        let kind = kind.and_then(|k| k.to_str().ok()).unwrap_or("text/html");
        let media_type = kind.split(';').next().unwrap_or_default();
        let media_type = media_type.trim().to_ascii_lowercase();
        let mut body = Vec::new();
        let mut pieces = response.bytes_stream();
        while let Some(piece) = pieces.next().await {
            body.extend_from_slice(&piece.map_err(explain)?);
            if body.len() > MAX_BYTES {
                let limit = MAX_BYTES >> 20;
                return Err(failed(format!("it is larger than {limit} MB")));
            }
        }
        Ok(Fetched {
            url,
            media_type,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn this_machine_and_its_network_cannot_be_opened() {
        let web = Web::default();
        for url in [
            "http://127.0.0.1:8420/health",
            "http://localhost:8420/health",
            "http://2130706433/",
            "http://192.168.1.1/",
            "http://[::1]/",
            "http://169.254.169.254/latest/meta-data",
            "file:///etc/passwd",
            "nothing",
        ] {
            assert!(web.fetch(url).await.is_err(), "{url}");
        }
    }

    /// Uses the real internet: `cargo test -p secret-web -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn the_real_web_works() {
        let web = Web::default();
        let hits = web.search("rust programming language").await.unwrap();
        assert!(hits.len() >= 5, "{hits:?}");
        assert!(hits.iter().any(|h| h.url.contains("rust-lang.org")));
        assert!(hits.iter().all(|h| !h.url.contains("duckduckgo.com")));
        let page = web.fetch("http://example.com").await.unwrap();
        assert_eq!(page.media_type, "text/html");
        assert!(String::from_utf8_lossy(&page.body).contains("Example Domain"));
    }
}
