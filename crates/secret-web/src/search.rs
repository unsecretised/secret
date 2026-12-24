//! Web search, behind a trait so that another service can take its place.

use std::pin::Pin;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use scraper::{ElementRef, Html, Selector};
use serde::Deserialize;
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

const CAPTCHA: &str = "DuckDuckGo wants proof of a human visitor, so trying again now will not \
    help. An admin can set web.searxng_url to search with SearXNG instead";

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
            // It answers 202 with a captcha to those it takes for bots.
            if status == StatusCode::ACCEPTED {
                return Err(failed(CAPTCHA));
            }
            if status != StatusCode::OK {
                return Err(failed(format!("DuckDuckGo answered {status}")));
            }
            let page = response.text().await.map_err(explain)?;
            let read = tokio::task::spawn_blocking(move || read_results(&page));
            read.await
                .map_err(|_| failed("the results cannot be read"))?
        })
    }
}

/// A SearXNG server, which asks several search engines.
pub struct SearxNg {
    client: Client,
    /// Without a slash at the end.
    address: String,
}

/// It can send many more, the last of them hardly related.
const MOST_HITS: usize = 15;

impl SearxNg {
    pub fn new(client: Client, address: &str) -> SearxNg {
        SearxNg {
            client,
            address: address.trim_end_matches('/').to_owned(),
        }
    }
}

impl SearchProvider for SearxNg {
    fn search<'a>(&'a self, query: &'a str) -> Answer<'a> {
        Box::pin(async move {
            let address = format!("{}/search", self.address);
            let parameters = [("q", query), ("format", "json")];
            let url = Url::parse_with_params(&address, parameters)
                .map_err(|e| failed(format!("web.searxng_url is not a web address: {e}")))?;
            let response = self.client.get(url).send().await;
            let response = response
                .map_err(|e| failed(format!("SearXNG cannot be reached: {}", explain(e))))?;
            match response.status() {
                StatusCode::OK => {}
                StatusCode::FORBIDDEN => {
                    return Err(failed(
                        "SearXNG refused; its settings.yml must list json under search.formats",
                    ));
                }
                status => return Err(failed(format!("SearXNG answered {status}"))),
            }
            read_json(&response.bytes().await.map_err(explain)?)
        })
    }
}

fn read_json(body: &[u8]) -> Result<Vec<Hit>> {
    #[derive(Deserialize)]
    struct Page {
        results: Vec<Found>,
        /// Names and reasons.
        #[serde(default)]
        unresponsive_engines: Vec<Vec<String>>,
    }
    #[derive(Deserialize)]
    struct Found {
        url: Option<String>,
        title: Option<String>,
        content: Option<String>,
    }
    let page: Page = serde_json::from_slice(body)
        .map_err(|_| failed("SearXNG sent something other than search results"))?;
    // Finding nothing is an answer only if the engines were able to look.
    if page.results.is_empty() && !page.unresponsive_engines.is_empty() {
        let engines = page.unresponsive_engines.iter().map(|e| e.join(": "));
        let engines = engines.collect::<Vec<_>>().join(", ");
        return Err(failed(format!(
            "SearXNG found nothing, and some search engines did not answer it ({engines})"
        )));
    }
    let hits = page.results.into_iter().filter_map(|found| {
        Some(Hit {
            title: found.title.unwrap_or_default(),
            url: found.url.filter(|u| !u.is_empty())?,
            excerpt: found.content.unwrap_or_default(),
        })
    });
    Ok(hits.take(MOST_HITS).collect())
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
        return Err(failed(CAPTCHA));
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searxng_results_are_read() {
        let body = br#"{"query":"x","results":[
            {"url":"https://a.example/","title":"One","content":"Some text.","engine":"e"},
            {"url":"https://b.example/","title":"Two","content":null}
        ],"unresponsive_engines":[["brave","too many requests"]]}"#;
        let hits = read_json(body).unwrap();
        let read: Vec<_> = hits
            .iter()
            .map(|h| (&*h.title, &*h.url, &*h.excerpt))
            .collect();
        assert_eq!(
            read,
            [
                ("One", "https://a.example/", "Some text."),
                ("Two", "https://b.example/", ""),
            ]
        );
        let nothing = br#"{"results":[],"unresponsive_engines":[]}"#;
        assert_eq!(read_json(nothing).unwrap(), []);
        let blocked = br#"{"results":[],"unresponsive_engines":[["brave","CAPTCHA"]]}"#;
        let error = read_json(blocked).unwrap_err().to_string();
        assert!(error.contains("brave: CAPTCHA"), "{error}");
        assert!(read_json(b"<html>").is_err());
    }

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
