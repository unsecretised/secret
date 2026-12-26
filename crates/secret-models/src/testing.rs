//! A pretend OpenAI-style server. Each model's name says how it behaves.

use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

pub const KEY: &str = "sk-test";

/// - `echo`: thinks in its own field, then repeats the last message.
/// - `tagged`: thinks inside `<think>` tags.
/// - `slow`: sends "tick " every 20 ms until the client leaves.
/// - `gated`: answers "ok" after `release` is called.
/// - `broken`: always answers 500.
/// - `cut`: sends "partial" and drops the connection.
/// - `namer`: answers "A Fine Title".
/// - `small`: like `echo`, with a context length of 3000.
/// - `caller`: for each line `call <tool> <arguments>` in the last message,
///   calls that tool. Given outputs, answers "Done: <outputs>".
/// - `caller-text`: the same, but only knows tool calls as text, and its
///   server refuses native tools.
/// - `text-embed`, `text-embed-2`: vectors by the words in a text, of 64 and
///   32 numbers. "feline" means the same as "cat". Refuses "unembeddable".
/// - `rerank`: prefers documents that contain "TOP".
/// - `whisper`: hears one more word of "please ask coober netties" in every
///   half second, however silent.
/// - `tts`, `tts-wav`: speech whose samples are the characters of the text,
///   without and with a WAV header.
pub const MODELS: [&str; 16] = [
    "echo",
    "tagged",
    "slow",
    "gated",
    "broken",
    "cut",
    "namer",
    "small",
    "caller",
    "caller-text",
    "text-embed",
    "text-embed-2",
    "rerank",
    "whisper",
    "tts",
    "tts-wav",
];

pub struct MockServer {
    /// Ends with `/v1`.
    pub url: String,
    state: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

struct Shared {
    requests: Mutex<Vec<Value>>,
    active: AtomicUsize,
    peak: AtomicUsize,
    gate: tokio::sync::Semaphore,
}

/// Counts a request as active until it is dropped.
struct Active(Arc<Shared>);

impl Active {
    fn new(state: Arc<Shared>) -> Active {
        let now = state.active.fetch_add(1, Ordering::SeqCst) + 1;
        state.peak.fetch_max(now, Ordering::SeqCst);
        Active(state)
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl MockServer {
    pub async fn start() -> MockServer {
        let state = Arc::new(Shared {
            requests: Mutex::default(),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            gate: tokio::sync::Semaphore::new(0),
        });
        let app = Router::new()
            .route("/v1/models", get(models))
            .route("/v1/chat/completions", post(chat))
            .route("/v1/embeddings", post(embeddings))
            .route("/v1/rerank", post(rerank))
            .route("/v1/audio/transcriptions", post(transcribe))
            .route("/v1/audio/speech", post(speak))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        MockServer { url, state, task }
    }

    /// Chat requests received so far.
    pub fn requests(&self) -> Vec<Value> {
        self.state.requests.lock().unwrap().clone()
    }

    /// Answers being generated now.
    pub fn active(&self) -> usize {
        self.state.active.load(Ordering::SeqCst)
    }

    /// The most answers ever generated at once.
    pub fn peak(&self) -> usize {
        self.state.peak.load(Ordering::SeqCst)
    }

    /// Lets this many `gated` answers finish.
    pub fn release(&self, count: usize) {
        self.state.gate.add_permits(count);
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn denied(headers: &HeaderMap) -> Option<Response> {
    let ok = headers
        .get("authorization")
        .is_some_and(|v| v == &format!("Bearer {KEY}"));
    let body = json!({ "error": { "message": "API key required" } });
    (!ok).then(|| (StatusCode::UNAUTHORIZED, Json(body)).into_response())
}

async fn models(headers: HeaderMap) -> Response {
    if let Some(denied) = denied(&headers) {
        return denied;
    }
    let data: Vec<Value> = MODELS
        .iter()
        .map(|name| match *name {
            "small" => json!({ "id": name, "max_model_len": 3000 }),
            _ => json!({ "id": name, "object": "model" }),
        })
        .collect();
    Json(json!({ "object": "list", "data": data })).into_response()
}

fn embed(text: &str, dims: usize) -> Vec<f32> {
    let mut vector = vec![0.0; dims];
    for word in text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
        let word = if word == "feline" { "cat" } else { word };
        // Short words say little about the subject.
        if word.len() > 2 && word != "the" {
            let hash = word
                .bytes()
                .fold(7usize, |h, b| h.wrapping_mul(31) ^ usize::from(b));
            vector[hash % dims] += 1.0;
        }
    }
    vector[0] += 0.01;
    vector
}

async fn embeddings(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Some(denied) = denied(&headers) {
        return denied;
    }
    let dims = if body["model"] == "text-embed" {
        64
    } else {
        32
    };
    let texts: Vec<&str> = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    if texts.iter().any(|t| t.contains("unembeddable")) {
        let body = json!({ "error": { "message": "input is too long" } });
        return (StatusCode::BAD_REQUEST, Json(body)).into_response();
    }
    let data = texts.iter().enumerate().rev();
    let data: Vec<Value> = data
        .map(|(i, t)| json!({ "index": i, "embedding": embed(t, dims) }))
        .collect();
    Json(json!({ "data": data })).into_response()
}

async fn rerank(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if let Some(denied) = denied(&headers) {
        return denied;
    }
    let documents = body["documents"].as_array().unwrap().iter().enumerate();
    let score = |d: &Value| {
        if d.as_str().unwrap().contains("TOP") {
            0.9
        } else {
            0.1
        }
    };
    let results: Vec<Value> = documents
        .map(|(i, d)| json!({ "index": i, "relevance_score": score(d) }))
        .collect();
    Json(json!({ "results": results })).into_response()
}

async fn transcribe(
    State(state): State<Arc<Shared>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(denied) = denied(&headers) {
        return denied;
    }
    let text = String::from_utf8_lossy(&body);
    let prompt = text.split_once("name=\"prompt\"\r\n\r\n").map(|(_, p)| p);
    let prompt = prompt.and_then(|p| p.split("\r\n").next());
    let request = json!({ "model": "whisper", "prompt": prompt });
    state.requests.lock().unwrap().push(request);
    let start = body.windows(4).position(|w| w == b"RIFF").unwrap();
    let size = &body[start + 40..start + 44];
    let size = u32::from_le_bytes(size.try_into().unwrap()) as usize;
    let words = "please ask coober netties".split(' ');
    let heard: Vec<&str> = words.take(size / 16_000).collect();
    Json(json!({ "text": format!(" {}", heard.join(" ")) })).into_response()
}

async fn speak(
    State(state): State<Arc<Shared>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(denied) = denied(&headers) {
        return denied;
    }
    state.requests.lock().unwrap().push(body.clone());
    let text = body["input"].as_str().unwrap();
    let sound: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let sound = if body["model"] == "tts-wav" {
        let mut file = b"RIFF\xff\xff\xff\xffWAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
        file.extend(24_000u32.to_le_bytes());
        file.extend(48_000u32.to_le_bytes());
        file.extend(b"\x02\0\x10\0data");
        file.extend((sound.len() as u32).to_le_bytes());
        file.extend(sound);
        file.extend(b"LIST\x04\0\0\0more");
        file
    } else {
        sound
    };
    // In pieces that end within a sample.
    let pieces: Vec<_> = sound
        .chunks(7)
        .map(|c| Ok::<_, Infallible>(c.to_vec()))
        .collect();
    let body = axum::body::Body::from_stream(futures_util::stream::iter(pieces));
    ([("content-type", "audio/pcm")], body).into_response()
}

/// `(tool, arguments)` for each line that asks for a call.
fn calls(text: &str) -> Vec<(String, String)> {
    let lines = text.lines().filter_map(|l| l.strip_prefix("call "));
    lines
        .filter_map(|l| l.split_once(' '))
        .map(|(n, a)| (n.into(), a.into()))
        .collect()
}

async fn chat(
    State(state): State<Arc<Shared>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(denied) = denied(&headers) {
        return denied;
    }
    state.requests.lock().unwrap().push(body.clone());
    let model = body["model"].as_str().unwrap_or("").to_owned();
    let last = body["messages"].as_array().and_then(|m| m.last());
    let last = last
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_owned();
    // What Secret adds from memory comes first.
    let last = last
        .rsplit_once("</memory>\n\n")
        .map_or(last.clone(), |(_, said)| said.to_owned());
    if model == "caller-text" && body.get("tools").is_some() {
        let body = json!({ "error": { "message": "tools are not supported" } });
        return (StatusCode::BAD_REQUEST, Json(body)).into_response();
    }
    if model == "broken" {
        let body = json!({ "error": { "message": "out of memory" } });
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response();
    }
    let active = Active::new(state.clone());
    let delta = |delta: Value| json!({ "choices": [{ "index": 0, "delta": delta }] });
    let text = |text: &str| delta(json!({ "content": text }));
    let mut events: Vec<Value> = match model.as_str() {
        "echo" | "small" => vec![
            delta(json!({ "role": "assistant", "content": "" })),
            delta(json!({ "reasoning_content": "Let me " })),
            delta(json!({ "reasoning_content": "think." })),
            text("You said: "),
            text(&last),
        ],
        "tagged" => ["<thi", "nk>hm", "m</think>", "\n\nHello"]
            .map(text)
            .to_vec(),
        "caller" => {
            let messages = body["messages"].as_array().unwrap().iter().rev();
            let outputs: Vec<&str> = messages
                .take_while(|m| m["role"] == "tool")
                .map(|m| m["content"].as_str().unwrap())
                .collect();
            if outputs.is_empty() {
                let mut events = vec![text("Using tools.")];
                for (i, (name, arguments)) in calls(&last).into_iter().enumerate() {
                    let part = |function: Value| {
                        delta(
                            json!({ "tool_calls": [{ "index": i, "id": "same", "function": function }] }),
                        )
                    };
                    let (a, b) = arguments.split_at(arguments.len() / 2);
                    events.push(part(json!({ "name": name, "arguments": a })));
                    events.push(part(json!({ "arguments": b })));
                }
                events
            } else {
                vec![
                    text("Done: "),
                    text(&outputs.into_iter().rev().collect::<Vec<_>>().join(" & ")),
                ]
            }
        }
        "caller-text" if last.starts_with("<tool_response>") => vec![text("Done: "), text(&last)],
        "caller-text" => {
            let calls = calls(&last).into_iter();
            calls
                .flat_map(|(n, a)| {
                    [
                        text("<tool_"),
                        text(&format!(
                            "call>{{\"name\":\"{n}\",\"arguments\":{a}}}</tool_call>"
                        )),
                    ]
                })
                .collect()
        }
        "gated" => vec![text("ok")],
        "cut" => vec![text("partial")],
        "namer" => vec![text("\"A Fine Title\"\n")],
        "slow" => vec![text("tick "); 3000],
        _ => {
            let body = json!({ "error": "no such model" });
            return (StatusCode::NOT_FOUND, Json(body)).into_response();
        }
    };
    let cut = model == "cut";
    if !cut {
        events.push(json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] }));
        events.push(
            json!({ "choices": [], "usage": { "prompt_tokens": 7, "completion_tokens": 5 } }),
        );
    }
    let wait = if model == "slow" { 20 } else { 0 };
    let gated = model == "gated";
    let first = (events.into_iter(), active, false);
    let stream =
        futures_util::stream::unfold(first, move |(mut events, active, done)| async move {
            if done {
                return None;
            }
            if gated && events.len() == 3 {
                active.0.gate.acquire().await.unwrap().forget();
            }
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let event = match events.next() {
                Some(event) => {
                    return Some((
                        Ok::<_, Infallible>(Event::default().data(event.to_string())),
                        (events, active, false),
                    ));
                }
                None if cut => return None,
                None => Event::default().data("[DONE]"),
            };
            Some((Ok(event), (events, active, true)))
        });
    Sse::new(stream).into_response()
}
