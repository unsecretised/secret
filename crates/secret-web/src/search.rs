//! Web search, behind a trait so that another service can take its place.

use std::pin::Pin;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use scraper::{ElementRef, Html, Selector};
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::Url;

use crate::{Result, explain, failed};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    /// Some text of the page.
    pub excerpt: String,
}

type Answer<'a> = Pin<Box<dyn Future<Output = Result<Vec<Hit>>> + Send + 'a>>;

pub trait SearchProvider: Send + Sync {
    /// The best hits first.
    fn search<'a>(&'a self, query: &'a str) -> Answer<'a>;
}

/// The page that DuckDuckGo offers for browsers without JavaScript. Its
/// official API has instant answers only, no search results.
pub struct DuckDuckGo {
    client: Client,
    /// When the next search may start.
    next: Mutex<Instant>,
}

/// It stops answering those who ask too fast.
const PAUSE: Duration = Duration::from_millis(1500);

impl DuckDuckGo {
    pub fn new(client: Client) -> DuckDuckGo {
        DuckDuckGo {
            client,
            next: Mutex::new(Instant::now()),
        }
    }
}

impl SearchProvider for DuckDuckGo {
    fn search<'a>(&'a self, query: &'a str) -> Answer<'a> {
        Box::pin(async move {
            {
                let mut next = self.next.lock().await;
                tokio::time::sleep_until(*next).await;
                *next = Instant::now() + PAUSE;
            }
            let url = Url::parse_with_params("https://html.duckduckgo.com/html/", [("q", query)]);
            let request = self.client.get(url.expect("a valid address"));
            let response = request.send().await.map_err(explain)?;
            let status = response.status();
            // It answers 202 instead of 429.
            if status != StatusCode::OK {
                let message = format!("DuckDuckGo refuses to answer for now ({status})");
                return Err(failed(message));
            }
            let page = response.text().await.map_err(explain)?;
            let read = tokio::task::spawn_blocking(move || read_results(&page));
            read.await
                .map_err(|_| failed("the results cannot be read"))?
        })
    }
}

fn select(css: &str) -> Selector {
    Selector::parse(css).expect("a valid selector")
}

fn text(element: ElementRef) -> String {
    let text: String = element.text().collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Results may lead through DuckDuckGo first.
fn target(link: &str) -> Option<String> {
    let base = Url::parse("https://duckduckgo.com/").expect("valid");
    let url = base.join(link).ok()?;
    let is_theirs = url
        .host_str()
        .is_some_and(|h| h.ends_with("duckduckgo.com"));
    if !is_theirs {
        return Some(url.into());
    }
    let (_, target) = url.query_pairs().find(|(name, _)| name == "uddg")?;
    Some(target.into_owned())
}

fn read_results(page: &str) -> Result<Vec<Hit>> {
    let page = Html::parse_document(page);
    let (link, excerpt) = (select("a.result__a"), select(".result__snippet"));
    let mut hits = Vec::new();
    for result in page.select(&select(".result:not(.result--ad)")) {
        let Some(link) = result.select(&link).next() else {
            continue;
        };
        let Some(url) = link.value().attr("href").and_then(target) else {
            continue;
        };
        hits.push(Hit {
            title: text(link),
            url,
            excerpt: result.select(&excerpt).next().map(text).unwrap_or_default(),
        });
    }
    // Finding nothing is an answer, but a page that says neither is not.
    if hits.is_empty() && page.select(&select(".no-results")).next().is_none() {
        return Err(failed(
            "DuckDuckGo did not send results; it may want proof of a human visitor",
        ));
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_read_without_the_ads() {
        let page = r#"<div class="results">
            <div class="result results_links result--ad"><a class="result__a" href="https://duckduckgo.com/y.js?ad=1">Buy</a></div>
            <div class="result results_links"><h2><a rel="nofollow" class="result__a" href="https://a.example/?x=1&amp;y=2">One <b>two</b></a></h2>
              <a class="result__snippet" href="x">Some
                <b>text</b>.</a></div>
            <div class="result"><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fb.example%2Fc&amp;rut=1">Three</a></div>
        </div>"#;
        let hits = read_results(page).unwrap();
        let hit = |title: &str, url: &str, excerpt: &str| Hit {
            title: title.into(),
            url: url.into(),
            excerpt: excerpt.into(),
        };
        assert_eq!(
            hits,
            [
                hit("One two", "https://a.example/?x=1&y=2", "Some text."),
                hit("Three", "https://b.example/c", ""),
            ]
        );
        assert_eq!(
            read_results("<div class='no-results'>No results.</div>").unwrap(),
            []
        );
        assert!(read_results("<div class='anomaly-modal'>Select all ducks</div>").is_err());
    }
}
