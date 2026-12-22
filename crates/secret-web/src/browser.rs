//! A Chromium browser, spoken with over a pipe in the Chrome DevTools
//! Protocol. Where the browser runs and what it can reach is up to whoever
//! starts it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep, timeout};
use url::Url;

use crate::{Result, WebError, failed};

/// For sh, with the folder for the profile in `$SECRET_BROWSER`. File 3 is what
/// the browser hears, and 4 what it says. A lock left by a crash would keep
/// it from starting.
pub const COMMAND: &str = "mkdir -p \"$SECRET_BROWSER\" && rm -f \"$SECRET_BROWSER\"/Singleton* && \
    exec chromium --headless=new --remote-debugging-pipe --user-data-dir=\"$SECRET_BROWSER\" \
    --proxy-server=\"$https_proxy\" --force-webrtc-ip-handling-policy=disable_non_proxied_udp \
    --no-first-run --no-default-browser-check --disable-dev-shm-usage --disable-gpu \
    --disable-background-networking --disable-component-update --disable-sync --password-store=basic \
    --window-size=1280,1000 --log-level=3 about:blank 3<&0 4>&1 >/dev/null </dev/null";

const PAGE: &str = include_str!("page.js");
const CALL_LIMIT: Duration = Duration::from_secs(45);
/// How long a page may take before it is shown as it is.
const LOAD_LIMIT: Duration = Duration::from_secs(20);
const MAX_MESSAGE: usize = 64 << 20;

type Waiting = HashMap<u64, oneshot::Sender<std::result::Result<Value, String>>>;

/// Cheap to clone.
#[derive(Clone)]
pub struct Browser(Arc<Inner>);

struct Inner {
    tell: mpsc::Sender<Vec<u8>>,
    /// `None` once the browser has ended.
    waiting: Mutex<Option<Waiting>>,
    next: AtomicU64,
    /// Tabs that pages have opened: by which, and the new one.
    opened: Mutex<Vec<(String, String)>>,
}

#[derive(Debug, Clone)]
pub struct Tab {
    id: String,
    session: String,
    /// Where the page's description lives, until the page changes.
    world: Option<i64>,
}

/// A page as text, with numbered elements.
#[derive(Debug, Clone, Deserialize)]
pub struct View {
    pub title: String,
    pub url: String,
    pub text: String,
    /// What each is, and what it says. The first has number 1.
    pub elements: Vec<(String, String)>,
}

/// Elements are given by number and by what they said, so that nothing else
/// is used if the page has changed.
#[derive(Debug)]
pub enum Action<'a> {
    Click(usize, &'a str),
    /// Replaces what is there.
    Type(usize, &'a str, &'a str),
    Choose(usize, &'a str, &'a str),
    Press(&'a str),
    Scroll,
    Back,
}

/// Names of keys with their codes, and what they type.
pub const KEYS: [(&str, i64, &str); 9] = [
    ("Enter", 13, "\r"),
    ("Tab", 9, ""),
    ("Escape", 27, ""),
    ("Backspace", 8, ""),
    ("ArrowUp", 38, ""),
    ("ArrowDown", 40, ""),
    ("ArrowLeft", 37, ""),
    ("ArrowRight", 39, ""),
    ("Space", 32, " "),
];

fn ended() -> WebError {
    failed("the browser has ended")
}

impl Inner {
    fn heard(self: &Arc<Self>, message: &[u8]) {
        let Ok(mut message) = serde_json::from_slice::<Value>(message) else {
            return;
        };
        if let Some(id) = message["id"].as_u64() {
            let mut waiting = self.waiting.lock().expect("no panics while held");
            if let Some(answer) = waiting.as_mut().and_then(|w| w.remove(&id)) {
                let result = match message["error"]["message"].as_str() {
                    Some(error) => Err(error.to_owned()),
                    None => Ok(message["result"].take()),
                };
                let _ = answer.send(result);
            }
            return;
        }
        let about = &message["params"];
        match message["method"].as_str() {
            // Would stop the page until someone answers.
            Some("Page.javascriptDialogOpening") => {
                let accept = matches!(about["type"].as_str(), Some("alert" | "beforeunload"));
                let id = self.next.fetch_add(1, Ordering::Relaxed);
                let answer = json!({
                    "id": id, "sessionId": message["sessionId"],
                    "method": "Page.handleJavaScriptDialog", "params": { "accept": accept },
                });
                let this = self.clone();
                tokio::spawn(async move { this.tell.send(line(&answer)).await });
            }
            Some("Target.targetCreated") => {
                let new = &about["targetInfo"];
                if let (Some("page"), Some(by), Some(id)) = (
                    new["type"].as_str(),
                    new["openerId"].as_str(),
                    new["targetId"].as_str(),
                ) {
                    let mut opened = self.opened.lock().expect("no panics while held");
                    opened.push((by.into(), id.into()));
                }
            }
            _ => {}
        }
    }
}

fn line(message: &Value) -> Vec<u8> {
    let mut line = message.to_string().into_bytes();
    line.push(0);
    line
}

impl Browser {
    /// Takes over what a browser started with [`COMMAND`] hears and says.
    pub async fn connect(
        tell: mpsc::Sender<Vec<u8>>,
        mut hear: mpsc::Receiver<Vec<u8>>,
    ) -> Result<Browser> {
        let browser = Browser(Arc::new(Inner {
            tell,
            waiting: Mutex::new(Some(HashMap::new())),
            next: AtomicU64::new(1),
            opened: Mutex::default(),
        }));
        let inner = browser.0.clone();
        tokio::spawn(async move {
            let mut buffer: Vec<u8> = Vec::new();
            while let Some(piece) = hear.recv().await {
                let mut from = buffer.len();
                buffer.extend_from_slice(&piece);
                while let Some(end) = buffer[from..].iter().position(|b| *b == 0) {
                    let rest = buffer.split_off(from + end + 1);
                    buffer.pop();
                    inner.heard(&buffer);
                    buffer = rest;
                    from = 0;
                }
                if buffer.len() > MAX_MESSAGE {
                    break;
                }
            }
            // Everyone who waits is told by this.
            *inner.waiting.lock().expect("no panics while held") = None;
        });
        let discover = json!({ "discover": true });
        browser
            .call(None, "Target.setDiscoverTargets", discover)
            .await?;
        let deny = json!({ "behavior": "deny" });
        browser
            .call(None, "Browser.setDownloadBehavior", deny)
            .await?;
        Ok(browser)
    }

    pub fn is_closed(&self) -> bool {
        let waiting = self.0.waiting.lock().expect("no panics while held");
        waiting.is_none()
    }

    /// Lets it save its profile first.
    pub async fn close(&self) {
        let _ = self.call(None, "Browser.close", json!({})).await;
        let gone = async {
            while !self.is_closed() {
                sleep(Duration::from_millis(50)).await;
            }
        };
        let _ = timeout(Duration::from_secs(5), gone).await;
    }

    async fn call(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        let (tell, answer) = oneshot::channel();
        {
            let mut waiting = self.0.waiting.lock().expect("no panics while held");
            waiting.as_mut().ok_or_else(ended)?.insert(id, tell);
        }
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let exchange = async {
            self.0.tell.send(line(&message)).await.ok()?;
            answer.await.ok()
        };
        match timeout(CALL_LIMIT, exchange).await {
            Ok(Some(answer)) => answer.map_err(failed),
            Ok(None) => Err(ended()),
            Err(_) => {
                let mut waiting = self.0.waiting.lock().expect("no panics while held");
                waiting.as_mut().and_then(|w| w.remove(&id));
                Err(failed("the page did not respond in time"))
            }
        }
    }

    async fn attach(&self, id: String) -> Result<Tab> {
        let params = json!({ "targetId": id, "flatten": true });
        let answer = self.call(None, "Target.attachToTarget", params).await?;
        let session = answer["sessionId"].as_str().unwrap_or_default().to_owned();
        self.call(Some(&session), "Page.enable", json!({})).await?;
        Ok(Tab {
            id,
            session,
            world: None,
        })
    }

    pub async fn new_tab(&self) -> Result<Tab> {
        let params = json!({ "url": "about:blank" });
        let answer = self.call(None, "Target.createTarget", params).await?;
        let id = answer["targetId"].as_str().unwrap_or_default();
        self.attach(id.to_owned()).await
    }

    pub async fn close_tab(&self, tab: &Tab) {
        let params = json!({ "targetId": tab.id });
        let _ = self.call(None, "Target.closeTarget", params).await;
    }

    /// The newest tab that this one's page has opened. Others are closed.
    pub async fn opened_by(&self, tab: &Tab) -> Option<Tab> {
        let mut ids = Vec::new();
        {
            let mut opened = self.0.opened.lock().expect("no panics while held");
            opened.retain(|(by, id)| {
                let ours = *by == tab.id;
                if ours {
                    ids.push(id.clone());
                }
                !ours
            });
        }
        let newest = ids.pop();
        for id in ids {
            let params = json!({ "targetId": id });
            let _ = self.call(None, "Target.closeTarget", params).await;
        }
        self.attach(newest?).await.ok()
    }

    pub async fn go(&self, tab: &mut Tab, url: &str) -> Result<()> {
        let url = Url::parse(url).map_err(|e| failed(format!("that is not a web address: {e}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(failed("only http and https addresses can be opened"));
        }
        let params = json!({ "url": url.as_str() });
        tab.world = None;
        let answer = self.call(Some(&tab.session), "Page.navigate", params).await;
        match answer?["errorText"].as_str() {
            None | Some("") => Ok(()),
            Some("net::ERR_TUNNEL_CONNECTION_FAILED") => {
                Err(failed("it cannot be reached, or its address is not public"))
            }
            Some("net::ERR_ABORTED") => Err(failed("it is a download, not a page")),
            Some(why) => Err(failed(why)),
        }
    }

    async fn evaluate(&self, tab: &Tab, world: Option<i64>, code: &str) -> Result<Value> {
        let mut params = json!({ "expression": code, "returnByValue": true });
        if let Some(world) = world {
            params["contextId"] = json!(world);
        }
        let mut answer = self
            .call(Some(&tab.session), "Runtime.evaluate", params)
            .await?;
        let error = &answer["exceptionDetails"]["exception"]["description"];
        if let Some(error) = error.as_str() {
            let first = error.lines().next().unwrap_or_default();
            return Err(failed(first.trim_start_matches("Error: ")));
        }
        Ok(answer["result"]["value"].take())
    }

    /// Waits until the page has loaded and stopped changing much, but not
    /// for long.
    pub async fn settle(&self, tab: &Tab) {
        const STATE: &str = "[document.readyState, document.body?.innerText.length ?? 0]";
        let started = Instant::now();
        let mut before = Value::Null;
        let mut calm = 0;
        while started.elapsed() < LOAD_LIMIT && calm < 2 {
            sleep(Duration::from_millis(250)).await;
            // Fails while the page is being replaced.
            let now = self.evaluate(tab, None, STATE).await.unwrap_or_default();
            calm = match now[0] == "complete" && now == before {
                true => calm + 1,
                false => 0,
            };
            before = now;
            if self.is_closed() {
                return;
            }
        }
    }

    pub async fn view(&self, tab: &mut Tab) -> Result<View> {
        let params = json!({ "frameId": tab.id, "worldName": "secret" });
        let answer = self
            .call(Some(&tab.session), "Page.createIsolatedWorld", params)
            .await?;
        tab.world = answer["executionContextId"].as_i64();
        let view = self.evaluate(tab, tab.world, PAGE).await?;
        serde_json::from_value(view).map_err(|_| failed("the page could not be read"))
    }

    pub async fn act(&self, tab: &mut Tab, action: Action<'_>) -> Result<()> {
        let session = Some(tab.session.clone());
        let session = session.as_deref();
        let on_page = async |code: String| match tab.world {
            None => Err(failed("look at the page first")),
            Some(world) => match self.evaluate(tab, Some(world), &code).await {
                Err(e) if e.0.contains("context") => Err(failed("the page has changed")),
                other => other,
            },
        };
        match action {
            Action::Click(number, name) => {
                let at = on_page(format!("secret.point({number}, {})", json!(name))).await?;
                let (Some(x), Some(y)) = (at[0].as_f64(), at[1].as_f64()) else {
                    return Ok(());
                };
                for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
                    let button = if kind == "mouseMoved" { "none" } else { "left" };
                    let params =
                        json!({ "type": kind, "x": x, "y": y, "button": button, "clickCount": 1 });
                    self.call(session, "Input.dispatchMouseEvent", params)
                        .await?;
                }
            }
            Action::Type(number, name, text) => {
                let name = json!(name);
                let direct = on_page(format!("secret.focus({number}, {name})")).await?;
                if direct == json!(true) {
                    let code = format!("secret.set({number}, {name}, {})", json!(text));
                    on_page(code).await?;
                } else if text.is_empty() {
                    self.press(session, KEYS[3]).await?;
                } else {
                    let params = json!({ "text": text });
                    self.call(session, "Input.insertText", params).await?;
                }
            }
            Action::Choose(number, name, choice) => {
                let (name, choice) = (json!(name), json!(choice));
                on_page(format!("secret.choose({number}, {name}, {choice})")).await?;
            }
            Action::Press(key) => {
                let key = KEYS.into_iter().find(|(name, ..)| *name == key);
                let key = key.ok_or_else(|| failed("there is no such key"))?;
                self.press(session, key).await?;
            }
            Action::Scroll => {
                let code = "scrollBy({ top: innerHeight * 0.9, behavior: 'instant' })";
                self.evaluate(tab, None, code).await?;
            }
            Action::Back => {
                let history = self
                    .call(session, "Page.getNavigationHistory", json!({}))
                    .await?;
                let at = history["currentIndex"].as_u64().unwrap_or(0) as usize;
                let before = at.checked_sub(1).map(|i| &history["entries"][i]);
                let before = before.filter(|e| e["url"] != "about:blank");
                let before = before.ok_or_else(|| failed("there is no page before this one"))?;
                let params = json!({ "entryId": before["id"] });
                self.call(session, "Page.navigateToHistoryEntry", params)
                    .await?;
                tab.world = None;
            }
        }
        Ok(())
    }

    async fn press(&self, session: Option<&str>, key: (&str, i64, &str)) -> Result<()> {
        let (name, code, text) = key;
        let key = if name == "Space" { " " } else { name };
        for kind in ["keyDown", "keyUp"] {
            let mut params =
                json!({ "type": kind, "key": key, "code": name, "windowsVirtualKeyCode": code });
            if kind == "keyDown" && !text.is_empty() {
                params["text"] = json!(text);
            }
            self.call(session, "Input.dispatchKeyEvent", params).await?;
        }
        Ok(())
    }

    /// What can be seen of the page now, as a JPEG.
    pub async fn picture(&self, tab: &Tab) -> Result<Vec<u8>> {
        let params = json!({ "format": "jpeg", "quality": 80 });
        let session = Some(tab.session.as_str());
        let answer = self.call(session, "Page.captureScreenshot", params).await?;
        let data = answer["data"].as_str().unwrap_or_default();
        BASE64_STANDARD
            .decode(data)
            .map_err(|_| failed("there is no picture"))
    }
}
