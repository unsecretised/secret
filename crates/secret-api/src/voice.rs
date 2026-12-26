//! Speaking with the assistant, and the words that speech gets wrong.

use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use secret_core::{CoreError, Heard, Listening, Speech};
use secret_db::dictionary::Word;
use secret_tools::NewWord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::auth::CurrentUser;
use crate::error::{ApiError, ErrorBody};
use crate::extract::{Json, Path, Query};

/// A microphone that sends nothing for so long is gone.
const IDLE: Duration = Duration::from_secs(60);
const MAX_MESSAGE: usize = 1 << 20;

pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_words))
        .routes(routes!(save_word, delete_word))
        .routes(routes!(transcribe))
        .routes(routes!(speak))
        .routes(routes!(speak_run))
}

#[derive(Serialize, ToSchema)]
pub struct WordView {
    word: String,
    /// Read aloud in its place. Null if it is said as it is written.
    say: Option<String>,
    /// Replaced by the word when transcription writes it.
    heard: Vec<String>,
    /// `user` or `agent`.
    author: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

impl From<Word> for WordView {
    fn from(w: Word) -> Self {
        WordView {
            word: w.word,
            say: w.say,
            heard: w.heard,
            author: w.author,
            created_at: w.created_at,
            updated_at: w.updated_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct WordList {
    items: Vec<WordView>,
}

/// Your speech dictionary, last changed first.
#[utoipa::path(get, path = "/v1/dictionary", tag = "voice", responses(
    (status = 200, body = WordList), (status = 401, body = ErrorBody)))]
async fn list_words(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<WordList>, ApiError> {
    let all = state.engine.dictionary(&user.actor).await?;
    Ok(Json(WordList {
        items: all.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WordBody {
    /// How it sounds, respelled in ordinary words or syllables, such as
    /// `koober netties`.
    say: Option<String>,
    /// What transcription writes instead of it, if it does. At most 10.
    #[serde(default)]
    heard: Vec<String>,
}

/// Add a word to the speech dictionary, or replace it. Transcription is told
/// of every word in it, so that it is recognised.
#[utoipa::path(put, path = "/v1/dictionary/{name}", tag = "voice", params(("name" = String, Path, description = "The word, as it is written")), responses(
    (status = 200, body = WordView), (status = 401, body = ErrorBody), (status = 422, body = ErrorBody)))]
async fn save_word(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(word): Path<String>,
    Json(body): Json<WordBody>,
) -> Result<Json<WordView>, ApiError> {
    let new = NewWord {
        word,
        say: body.say,
        heard: body.heard,
        by_agent: false,
    };
    Ok(Json(state.engine.save_word(&user.actor, new).await?.into()))
}

/// Remove a word from the speech dictionary.
#[utoipa::path(delete, path = "/v1/dictionary/{name}", tag = "voice", params(("name" = String, Path)), responses(
    (status = 204), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn delete_word(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(word): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.engine.delete_word(&user.actor, &word).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Write down speech while it is being said, over a WebSocket. Needs a model
/// with the `transcription` role.
///
/// Send binary messages with sound as it is recorded: 16-bit little-endian
/// samples, one channel, 16,000 a second. Send the text message
/// `{"type":"end"}` when there is no more. You get text messages:
/// - `partial`: the `text` being said, so far. Each replaces the last one
/// - `final`: the `text` that was said up to a pause. It will not change, and
///   the next `partial` starts after it
/// - `done`: the whole `text`, after `end`. The connection then closes
/// - `error`: `message`. The connection then closes
///
/// Ignore messages you do not know. It closes after a minute without sound.
#[utoipa::path(get, path = "/v1/voice/transcribe", tag = "voice", responses(
    (status = 101, description = "The connection is a WebSocket now"),
    (status = 400, body = ErrorBody, description = "Not a WebSocket request"),
    (status = 401, body = ErrorBody), (status = 409, body = ErrorBody, description = "No model has this role"),
    (status = 422, body = ErrorBody), (status = 426, body = ErrorBody)))]
async fn transcribe(
    State(state): State<AppState>,
    user: CurrentUser,
    socket: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    let socket = socket
        .map_err(|e| ApiError::new(e.status(), "websocket_required", e.body_text()))?
        .max_message_size(MAX_MESSAGE);
    let listening = state.engine.listen(&user.actor).await?;
    Ok(socket.on_upgrade(move |socket| listen(socket, listening)))
}

async fn send(socket: &mut WebSocket, message: Value) -> bool {
    let sent = socket.send(Message::text(message.to_string())).await;
    sent.is_ok()
}

async fn listen(mut socket: WebSocket, mut listening: Listening) {
    let mut ended = false;
    let error = loop {
        // Either may be cancelled by the other without losing anything.
        let result = tokio::select! {
            heard = listening.next() => match heard {
                Ok(Heard::Partial(text)) => {
                    send(&mut socket, json!({ "type": "partial", "text": text })).await;
                    continue;
                }
                Ok(Heard::Final(text)) => {
                    send(&mut socket, json!({ "type": "final", "text": text })).await;
                    continue;
                }
                Ok(Heard::Done(text)) => {
                    send(&mut socket, json!({ "type": "done", "text": text })).await;
                    break None;
                }
                Err(error) => Err(error),
            },
            message = tokio::time::timeout(IDLE, socket.recv()), if !ended => match message {
                Ok(Some(Ok(Message::Binary(sound)))) => listening.push(&sound),
                Ok(Some(Ok(Message::Text(text)))) => {
                    let message: Value = serde_json::from_str(&text).unwrap_or_default();
                    if message["type"] == "end" {
                        ended = true;
                        listening.end();
                    }
                    Ok(())
                }
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => Ok(()),
                Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) => return,
                Err(_) => Err(CoreError::Invalid("no sound came for a minute".into())),
            },
        };
        if let Err(error) = result {
            break Some(error);
        }
    };
    if let Some(error) = error {
        let message = ApiError::from(error).message().to_owned();
        send(&mut socket, json!({ "type": "error", "message": message })).await;
    }
    let _ = socket.send(Message::Close(None)).await;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SoundFormat {
    /// A WAV file whose length is not known in advance.
    #[default]
    Wav,
    /// Only the samples: 16-bit little-endian, one channel, 24,000 a second.
    Pcm,
}

#[derive(Deserialize, IntoParams)]
pub struct SpeechQuery {
    /// `wav`, or `pcm` for only the samples: 16-bit little-endian, one
    /// channel, 24,000 a second.
    #[serde(default)]
    #[param(inline)]
    format: SoundFormat,
}

fn play(speech: Speech, format: SoundFormat) -> Response {
    let header = (format == SoundFormat::Wav).then(|| Speech::wav_header().to_vec());
    let kind = match format {
        SoundFormat::Wav => "audio/wav".to_owned(),
        SoundFormat::Pcm => format!("audio/pcm;rate={};channels=1", Speech::RATE),
    };
    let sound = futures_util::stream::unfold((speech, header), |(mut speech, header)| async move {
        if let Some(header) = header {
            return Some((Ok(header), (speech, None)));
        }
        // An error cuts the connection, so that it is not taken for the end.
        let sound = speech.next().await?;
        Some((sound, (speech, None)))
    });
    ([(header::CONTENT_TYPE, kind)], Body::from_stream(sound)).into_response()
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SpeakBody {
    /// Markdown. Blocks of code are left out. At most 20,000 characters.
    text: String,
}

/// Read text aloud. The sound is sent as it is made. Needs a model with the
/// `speech` role; `voice.speaker`, `voice.style` and `voice.speed_percent` say
/// how it sounds.
#[utoipa::path(post, path = "/v1/voice/speak", tag = "voice", params(SpeechQuery), responses(
    (status = 200, content_type = "audio/wav", body = Vec<u8>),
    (status = 401, body = ErrorBody), (status = 409, body = ErrorBody, description = "No model has this role"),
    (status = 422, body = ErrorBody)))]
async fn speak(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<SpeechQuery>,
    Json(body): Json<SpeakBody>,
) -> Result<Response, ApiError> {
    let speech = state.engine.speak(&user.actor, &body.text).await?;
    Ok(play(speech, query.format))
}

/// Read an answer aloud from its start, while it is still being written.
/// Thinking and blocks of code are left out. While the assistant works or
/// waits for you, a little silence is sent now and then. Disconnect to stop
/// the speech; the answer goes on.
#[utoipa::path(get, path = "/v1/runs/{id}/speech", tag = "voice", params(("id" = Uuid, Path), SpeechQuery), responses(
    (status = 200, content_type = "audio/wav", body = Vec<u8>),
    (status = 401, body = ErrorBody), (status = 404, body = ErrorBody),
    (status = 409, body = ErrorBody, description = "No model has this role"),
    (status = 410, body = ErrorBody, description = "It ended over an hour ago; read its text aloud instead")))]
async fn speak_run(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<SpeechQuery>,
) -> Result<Response, ApiError> {
    let speech = state.engine.speak_run(&user.actor, id).await?;
    Ok(play(speech, query.format))
}
