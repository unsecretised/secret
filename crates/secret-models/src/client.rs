//! Requests to a model server, and its streamed answers.

use std::collections::VecDeque;
use std::time::Duration;

use reqwest::multipart::{Form, Part};
use reqwest::{Client, RequestBuilder, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::service::Target;
use crate::think::{Piece, ThinkSplitter};
use crate::tool_text::{self, TagSplitter};

/// Limits memory use if a server misbehaves.
const MAX_LINE: usize = 8 << 20;
const MAX_BODY: usize = 8 << 20;

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("could not reach the model server: {0}")]
    Connect(String),
    #[error("the model server refused the API key")]
    Unauthorized,
    #[error("the model server answered {status}: {message}")]
    Status { status: u16, message: String },
    #[error("the model server stopped responding")]
    Timeout,
    #[error("the model server closed the connection early")]
    Truncated,
    #[error("the model server sent something unexpected: {0}")]
    Protocol(String),
    #[error("the model server reported an error: {0}")]
    Reported(String),
}

fn transport(error: reqwest::Error) -> ModelError {
    if error.is_timeout() {
        return ModelError::Timeout;
    }
    // The innermost cause says what happened; the outer ones say "error
    // sending request".
    let error = error.without_url();
    let mut cause: &dyn std::error::Error = &error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    ModelError::Connect(cause.to_string())
}

/// Something a model may do.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments.
    pub parameters: Value,
}

/// A model's request to use a tool. Nothing about it has been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Meant to be a JSON object.
    pub arguments: String,
}

impl ToolCall {
    fn new(name: String, arguments: String) -> ToolCall {
        // Servers may repeat identifiers or leave them out, and some models
        // insist on exactly nine letters and digits.
        let id = uuid::Uuid::new_v4().simple().to_string()[..9].to_owned();
        ToolCall {
            id,
            name,
            arguments,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    /// `system`, `user`, `assistant`, or `tool`.
    pub role: &'static str,
    pub content: String,
    /// For assistants.
    pub tool_calls: Vec<ToolCall>,
    /// For tools: the call this answers.
    pub tool_call_id: Option<String>,
    /// For users: addresses of images, which may be `data:` URLs.
    pub images: Vec<String>,
}

impl ChatMessage {
    pub fn new(role: &'static str, content: impl Into<String>) -> ChatMessage {
        ChatMessage {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            images: Vec::new(),
        }
    }

    pub fn tool_output(id: &str, content: impl Into<String>) -> ChatMessage {
        ChatMessage {
            tool_call_id: Some(id.to_owned()),
            ..ChatMessage::new("tool", content)
        }
    }

    fn to_json(&self) -> Value {
        let mut json = json!({ "role": self.role, "content": self.content });
        if !self.images.is_empty() {
            let images = self
                .images
                .iter()
                .map(|url| json!({ "type": "image_url", "image_url": { "url": url } }));
            let text = json!({ "type": "text", "text": self.content });
            json["content"] = std::iter::once(text).chain(images).collect();
        }
        if !self.tool_calls.is_empty() {
            let calls = self.tool_calls.iter().map(|c| {
                json!({ "id": c.id, "type": "function",
                        "function": { "name": c.name, "arguments": c.arguments } })
            });
            json["tool_calls"] = calls.collect();
        }
        if let Some(id) = &self.tool_call_id {
            json["tool_call_id"] = json!(id);
        }
        json
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct Usage {
    pub prompt_tokens: Option<i32>,
    pub completion_tokens: Option<i32>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Delta {
    Thinking(String),
    Text(String),
    Usage(Usage),
    /// Complete, and always after all text.
    Call(ToolCall),
}

fn authorize(request: RequestBuilder, target_key: Option<&str>) -> RequestBuilder {
    match target_key {
        Some(key) => request.bearer_auth(key),
        None => request,
    }
}

async fn read_body(mut response: Response) -> Result<Vec<u8>, ModelError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BODY {
            return Err(ModelError::Protocol("the answer is too large".into()));
        }
    }
    Ok(body)
}

/// Finds the message in the error shapes that servers use.
fn error_message(body: &Value) -> Option<String> {
    let error = body.get("error").unwrap_or(body);
    let text = error
        .as_str()
        .or_else(|| error.get("message")?.as_str())
        .or_else(|| error.get("detail")?.as_str())?;
    Some(text.chars().take(500).collect())
}

async fn check_status(response: Response) -> Result<Response, ModelError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status == 401 || status == 403 {
        return Err(ModelError::Unauthorized);
    }
    let body = read_body(response).await.unwrap_or_default();
    let message = serde_json::from_slice(&body)
        .ok()
        .and_then(|v| error_message(&v))
        .unwrap_or_else(|| String::from_utf8_lossy(&body).chars().take(200).collect());
    Err(ModelError::Status {
        status: status.as_u16(),
        message,
    })
}

/// What a server says about one of its models.
pub struct FoundModel {
    pub name: String,
    pub context_length: Option<i32>,
}

pub async fn list_models(
    client: &Client,
    base_url: &str,
    key: Option<&str>,
) -> Result<Vec<FoundModel>, ModelError> {
    let request = client
        .get(format!("{base_url}/models"))
        .timeout(Duration::from_secs(20));
    let response = authorize(request, key).send().await.map_err(transport)?;
    let body = read_body(check_status(response).await?).await?;
    let body: Value =
        serde_json::from_slice(&body).map_err(|e| ModelError::Protocol(e.to_string()))?;
    let list = body["data"]
        .as_array()
        .ok_or_else(|| ModelError::Protocol("no list of models".into()))?;
    // Not part of the OpenAI format, but common under one of these names.
    const CONTEXT: [&str; 5] = [
        "context_length",
        "max_model_len",
        "max_context_length",
        "context_window",
        "max_context_window",
    ];
    Ok(list
        .iter()
        .filter_map(|m| {
            Some(FoundModel {
                name: m["id"].as_str()?.to_owned(),
                context_length: CONTEXT
                    .iter()
                    .find_map(|key| m[key].as_i64())
                    .and_then(|n| i32::try_from(n).ok())
                    .filter(|n| *n > 0),
            })
        })
        .collect())
}

/// An answer as it arrives.
pub struct ChatStream {
    response: Response,
    idle: Duration,
    buffer: Vec<u8>,
    ready: VecDeque<Delta>,
    splitter: Option<ThinkSplitter>,
    /// Finds tool calls written as text. `None` if no tools were offered.
    tags: Option<TagSplitter>,
    /// Native tool calls so far, as (index, name, arguments).
    calls: Vec<(u64, String, String)>,
    /// The server said why the answer ended, so it is complete.
    finished: bool,
    ended: bool,
}

/// Asks for an answer. An error here means nothing has been produced yet.
/// `tools` are offered natively if the model is marked as able to use them,
/// and described in the prompt otherwise or if the server objects.
pub async fn start_chat(
    client: &Client,
    target: &Target,
    messages: &[ChatMessage],
    tools: &[ToolSpec],
    idle: Duration,
) -> Result<ChatStream, ModelError> {
    let native = json!({
        "model": target.model,
        "messages": messages.iter().map(ChatMessage::to_json).collect::<Vec<_>>(),
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    let in_text = || {
        let mut body = native.clone();
        body["messages"] = tool_text::messages(messages, tools);
        // Some models go on to invent the tool's answer.
        body["stop"] = json!([tool_text::OUTPUT_OPEN]);
        body
    };
    let response = if tools.is_empty() && messages.iter().all(|m| m.tool_calls.is_empty()) {
        send_chat(client, target, &native, idle).await?
    } else if target.native_tools {
        let mut body = native.clone();
        if !tools.is_empty() {
            let tools = tools.iter().map(|t| {
                json!({ "type": "function", "function": {
                    "name": t.name, "description": t.description, "parameters": t.parameters
                }})
            });
            body["tools"] = tools.collect();
        }
        match send_chat(client, target, &body, idle).await {
            Err(ModelError::Status {
                status: 400 | 422 | 501,
                ..
            }) => send_chat(client, target, &in_text(), idle).await?,
            other => other?,
        }
    } else {
        send_chat(client, target, &in_text(), idle).await?
    };
    Ok(ChatStream {
        response,
        idle,
        buffer: Vec::new(),
        ready: VecDeque::new(),
        splitter: Some(ThinkSplitter::default()),
        // Also for native tools: servers that do not know a model's own
        // format pass its calls through as text.
        tags: (!tools.is_empty()).then(TagSplitter::default),
        calls: Vec::new(),
        finished: false,
        ended: false,
    })
}

async fn send_chat(
    client: &Client,
    target: &Target,
    body: &Value,
    idle: Duration,
) -> Result<Response, ModelError> {
    let request = client
        .post(format!("{}/chat/completions", target.base_url))
        .json(body);
    let key = target.api_key.as_ref().map(|k| k.as_str());
    let sent = tokio::time::timeout(idle, authorize(request, key).send()).await;
    let response = sent.map_err(|_| ModelError::Timeout)?.map_err(transport)?;
    check_status(response).await
}

/// Posts JSON and reads a JSON answer.
async fn post(
    client: &Client,
    target: &Target,
    path: &str,
    body: &Value,
    limit: Duration,
) -> Result<Value, ModelError> {
    let request = client
        .post(format!("{}{path}", target.base_url))
        .timeout(limit)
        .json(body);
    let key = target.api_key.as_ref().map(|k| k.as_str());
    let response = authorize(request, key).send().await.map_err(transport)?;
    let body = read_body(check_status(response).await?).await?;
    serde_json::from_slice(&body).map_err(|e| ModelError::Protocol(e.to_string()))
}

/// One vector for each text, in the same order.
pub async fn embed(
    client: &Client,
    target: &Target,
    texts: &[&str],
    limit: Duration,
) -> Result<Vec<Vec<f32>>, ModelError> {
    #[derive(Deserialize)]
    struct Item {
        index: usize,
        embedding: Vec<f32>,
    }
    #[derive(Deserialize)]
    struct Reply {
        data: Vec<Item>,
    }
    let body = json!({ "model": target.model, "input": texts, "encoding_format": "float" });
    let reply = post(client, target, "/embeddings", &body, limit).await?;
    let mut reply: Reply =
        serde_json::from_value(reply).map_err(|e| ModelError::Protocol(e.to_string()))?;
    reply.data.sort_by_key(|item| item.index);
    let complete = reply.data.iter().map(|i| i.index).eq(0..texts.len());
    // A vector of zeros has no direction to compare.
    let usable = |v: &Vec<f32>| v.iter().all(|x| x.is_finite()) && v.iter().any(|x| *x != 0.0);
    if !complete || !reply.data.iter().all(|i| usable(&i.embedding)) {
        return Err(ModelError::Protocol("the embeddings are not usable".into()));
    }
    Ok(reply.data.into_iter().map(|i| i.embedding).collect())
}

/// Indexes into `documents`, most relevant first.
pub async fn rerank(
    client: &Client,
    target: &Target,
    query: &str,
    documents: &[&str],
    limit: Duration,
) -> Result<Vec<usize>, ModelError> {
    #[derive(Deserialize)]
    struct Item {
        index: usize,
        relevance_score: f64,
    }
    #[derive(Deserialize)]
    struct Reply {
        results: Vec<Item>,
    }
    let body = json!({
        "model": target.model, "query": query, "documents": documents, "return_documents": false,
    });
    let reply = post(client, target, "/rerank", &body, limit).await?;
    let mut reply: Reply =
        serde_json::from_value(reply).map_err(|e| ModelError::Protocol(e.to_string()))?;
    reply
        .results
        .sort_by(|a, b| b.relevance_score.total_cmp(&a.relevance_score));
    let mut order: Vec<usize> = Vec::new();
    for item in reply.results {
        if item.index < documents.len() && !order.contains(&item.index) {
            order.push(item.index);
        }
    }
    Ok(order)
}

/// What is said in a WAV file.
pub async fn transcribe(
    client: &Client,
    target: &Target,
    wav: Vec<u8>,
    hint: &str,
    limit: Duration,
) -> Result<String, ModelError> {
    let file = Part::bytes(wav).file_name("speech.wav");
    let file = file.mime_str("audio/wav").expect("a valid type");
    let mut form = Form::new()
        .text("model", target.model.clone())
        .text("response_format", "json")
        .part("file", file);
    if !hint.is_empty() {
        form = form.text("prompt", hint.to_owned());
    }
    let request = client
        .post(format!("{}/audio/transcriptions", target.base_url))
        .timeout(limit)
        .multipart(form);
    let key = target.api_key.as_ref().map(|k| k.as_str());
    let response = authorize(request, key).send().await.map_err(transport)?;
    let body = read_body(check_status(response).await?).await?;
    let body: Value =
        serde_json::from_slice(&body).map_err(|e| ModelError::Protocol(e.to_string()))?;
    let text = body["text"].as_str();
    let text = text.ok_or_else(|| ModelError::Protocol("no text".into()))?;
    Ok(text.trim().to_owned())
}

/// Samples in a second of [`SpeechStream`].
pub const SPEECH_RATE: u32 = 24_000;

/// Speech as it is made: 16-bit little-endian samples of one channel.
pub struct SpeechStream {
    response: Response,
    idle: Duration,
    buffer: Vec<u8>,
    started: bool,
    /// Bytes of sound to come, if the server said so.
    left: usize,
    ended: bool,
}

/// How speech should sound.
pub struct Voice {
    /// What the server calls it. Empty leaves it to the server.
    pub name: String,
    /// In words, or empty. Many models ignore it.
    pub style: String,
    /// 1 is the voice's own pace.
    pub speed: f64,
}

/// Asks for text to be read aloud.
pub async fn speak(
    client: &Client,
    target: &Target,
    text: &str,
    voice: &Voice,
    idle: Duration,
) -> Result<SpeechStream, ModelError> {
    // Without a header, so that one piece can follow another.
    let mut body = json!({ "model": target.model, "input": text, "response_format": "pcm" });
    // Not every server knows these.
    if !voice.name.is_empty() {
        body["voice"] = json!(voice.name);
    }
    if !voice.style.is_empty() {
        body["instructions"] = json!(voice.style);
    }
    if voice.speed != 1.0 {
        body["speed"] = json!(voice.speed);
    }
    let request = client
        .post(format!("{}/audio/speech", target.base_url))
        .json(&body);
    let key = target.api_key.as_ref().map(|k| k.as_str());
    let sent = tokio::time::timeout(idle, authorize(request, key).send()).await;
    let response = sent.map_err(|_| ModelError::Timeout)?.map_err(transport)?;
    let response = check_status(response).await?;
    let kind = response.headers().get("content-type");
    let kind = kind.and_then(|v| v.to_str().ok()).unwrap_or("");
    if ["mpeg", "mp3", "ogg", "opus", "aac", "flac", "json", "text/"]
        .iter()
        .any(|k| kind.contains(k))
    {
        let message = format!("it sent {kind}, but pcm was asked for");
        return Err(ModelError::Protocol(message));
    }
    Ok(SpeechStream {
        response,
        idle,
        buffer: Vec::new(),
        started: false,
        left: usize::MAX,
        ended: false,
    })
}

/// Where the sound starts in a WAV file, and how long it is. `None` if more
/// is needed to tell.
fn wav_header(bytes: &[u8]) -> Result<Option<(usize, usize)>, ModelError> {
    let number = |at: usize, len: usize| {
        let bytes = bytes.get(at..at + len)?;
        Some(
            bytes
                .iter()
                .rev()
                .fold(0usize, |n, b| n << 8 | usize::from(*b)),
        )
    };
    let mut at = 12;
    while let Some(size) = number(at + 4, 4) {
        match &bytes[at..at + 4] {
            b"data" => {
                // Unknown while it is still being made.
                let known = size > 0 && size < 0x7fff_0000;
                return Ok(Some((at + 8, if known { size } else { usize::MAX })));
            }
            b"fmt " => {
                let (Some(channels), Some(rate), Some(bits)) =
                    (number(at + 10, 2), number(at + 12, 4), number(at + 22, 2))
                else {
                    return Ok(None);
                };
                if (channels, rate, bits) != (1, SPEECH_RATE as usize, 16) {
                    return Err(ModelError::Protocol(format!(
                        "its speech has {channels} channels of {bits} bits at {rate} Hz, not one of 16 at {SPEECH_RATE}"
                    )));
                }
            }
            _ => {}
        }
        at += 8 + size + size % 2;
        if at > 1 << 16 {
            return Err(ModelError::Protocol("a WAV file without sound".into()));
        }
    }
    Ok(None)
}

impl SpeechStream {
    /// The next whole samples, or `None` at the end.
    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, ModelError> {
        while !self.ended && self.left > 0 {
            let chunk = tokio::time::timeout(self.idle, self.response.chunk()).await;
            match chunk.map_err(|_| ModelError::Timeout)?.map_err(transport)? {
                Some(chunk) => self.buffer.extend_from_slice(&chunk),
                None => self.ended = true,
            }
            if !self.started {
                // Some servers send a WAV file whatever they are asked for.
                if self.buffer.starts_with(b"RIFF") {
                    match wav_header(&self.buffer)? {
                        Some((start, length)) => {
                            self.buffer.drain(..start);
                            self.left = length;
                        }
                        None => continue,
                    }
                } else if self.buffer.len() < 4 && !self.ended {
                    continue;
                }
                self.started = true;
            }
            let whole = self.buffer.len().min(self.left) & !1;
            if whole > 0 {
                let rest = self.buffer.split_off(whole);
                self.left -= whole;
                return Ok(Some(std::mem::replace(&mut self.buffer, rest)));
            }
            if self.left == 1 {
                break;
            }
        }
        Ok(None)
    }
}

impl ChatStream {
    /// The next piece, or `None` once the answer is complete. Safe to cancel.
    pub async fn next(&mut self) -> Result<Option<Delta>, ModelError> {
        loop {
            if let Some(delta) = self.ready.pop_front() {
                return Ok(Some(delta));
            }
            if self.ended {
                return Ok(None);
            }
            let chunk = tokio::time::timeout(self.idle, self.response.chunk()).await;
            match chunk.map_err(|_| ModelError::Timeout)?.map_err(transport)? {
                Some(chunk) => {
                    self.buffer.extend_from_slice(&chunk);
                    self.read_lines()?;
                    if self.buffer.len() > MAX_LINE {
                        return Err(ModelError::Protocol("a line is too long".into()));
                    }
                }
                None if self.finished => self.end(),
                None => return Err(ModelError::Truncated),
            }
        }
    }

    fn read_lines(&mut self) -> Result<(), ModelError> {
        let mut start = 0;
        let buffer = std::mem::take(&mut self.buffer);
        while let Some(length) = buffer[start..].iter().position(|b| *b == b'\n') {
            let line = buffer[start..start + length].trim_ascii();
            start += length + 1;
            // Other lines are comments, event names, and blank separators.
            if let Some(data) = line.strip_prefix(b"data:") {
                self.read_event(data.trim_ascii())?;
            }
        }
        self.buffer = buffer[start..].to_vec();
        Ok(())
    }

    fn read_event(&mut self, data: &[u8]) -> Result<(), ModelError> {
        if self.ended {
            return Ok(());
        }
        if data == b"[DONE]" {
            self.end();
            return Ok(());
        }
        let event: Value =
            serde_json::from_slice(data).map_err(|e| ModelError::Protocol(e.to_string()))?;
        if event.get("error").is_some_and(|e| !e.is_null()) {
            let message = error_message(&event).unwrap_or_else(|| "no details".into());
            return Err(ModelError::Reported(message));
        }
        let choice = &event["choices"][0];
        let delta = &choice["delta"];
        // Two names for the same field, depending on the server.
        let thinking = delta["reasoning_content"]
            .as_str()
            .or_else(|| delta["reasoning"].as_str())
            .filter(|t| !t.is_empty());
        if let Some(thinking) = thinking {
            self.ready.push_back(Delta::Thinking(thinking.to_owned()));
        }
        if let Some(text) = delta["content"].as_str().filter(|t| !t.is_empty())
            && let Some(splitter) = &mut self.splitter
        {
            let pieces = splitter.push(text);
            self.add(pieces);
        }
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            self.read_call(call);
        }
        if choice["finish_reason"].is_string() {
            self.finished = true;
        }
        if event["usage"].is_object()
            && let Ok(usage) = serde_json::from_value(event["usage"].clone())
        {
            self.ready.push_back(Delta::Usage(usage));
        }
        Ok(())
    }

    /// Collects one fragment of a native tool call.
    fn read_call(&mut self, call: &Value) {
        let name = call["function"]["name"].as_str().unwrap_or("");
        // Without an index, a name marks the start of another call.
        let index = call["index"].as_u64().unwrap_or_else(|| {
            let count = self.calls.len() as u64;
            if name.is_empty() {
                count.saturating_sub(1)
            } else {
                count
            }
        });
        let position = self.calls.iter().position(|(i, ..)| *i == index);
        let position = position.unwrap_or_else(|| {
            self.calls.push((index, String::new(), String::new()));
            self.calls.len() - 1
        });
        let (_, full_name, arguments) = &mut self.calls[position];
        // Some servers repeat the name in every fragment.
        if full_name.is_empty() {
            full_name.push_str(name);
        }
        match &call["function"]["arguments"] {
            Value::String(part) => arguments.push_str(part),
            Value::Null => {}
            whole => *arguments = whole.to_string(),
        }
    }

    fn add(&mut self, pieces: impl IntoIterator<Item = Piece>) {
        for piece in pieces {
            match piece {
                Piece::Thinking(t) => self.ready.push_back(Delta::Thinking(t)),
                Piece::Text(t) => match &mut self.tags {
                    Some(tags) => {
                        let text = tags.push(&t);
                        if !text.is_empty() {
                            self.ready.push_back(Delta::Text(text));
                        }
                    }
                    None => self.ready.push_back(Delta::Text(t)),
                },
            }
        }
    }

    fn end(&mut self) {
        self.ended = true;
        let last = self.splitter.take().and_then(ThinkSplitter::finish);
        self.add(last);
        let mut calls = Vec::new();
        if let Some(tags) = self.tags.take() {
            let (text, written) = tags.finish();
            if !text.is_empty() {
                self.ready.push_back(Delta::Text(text));
            }
            calls = written.into_iter().map(ToolCall::from).collect();
        }
        calls.extend(
            self.calls
                .drain(..)
                .map(|(_, name, args)| ToolCall::new(name, args)),
        );
        self.ready.extend(calls.into_iter().map(Delta::Call));
    }
}

impl From<tool_text::Written> for ToolCall {
    fn from(w: tool_text::Written) -> ToolCall {
        ToolCall::new(w.name, w.arguments)
    }
}
