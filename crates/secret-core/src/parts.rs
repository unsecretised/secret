//! What an answer is made of, as stored in `messages.parts`.

use secret_models::ToolCall;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        /// As the model wrote it, which may not be valid JSON.
        arguments: String,
    },
    ToolOutput {
        id: String,
        ok: bool,
        text: String,
    },
    /// A file that came with a user's message.
    Attachment {
        id: Uuid,
        /// As it was then.
        version: i32,
        name: String,
        media_type: String,
    },
    /// Something Secret says in the user's place, such as that a background
    /// command has ended. Not the user's words, and may quote untrusted text.
    Notice {
        text: String,
    },
}

impl Part {
    pub fn call(call: &ToolCall) -> Part {
        Part::ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        }
    }
}

/// Unknown parts, from a newer version of Secret, are skipped.
pub fn parse(parts: &Value) -> Vec<Part> {
    let parts = parts.as_array().into_iter().flatten();
    parts.filter_map(|p| Part::deserialize(p).ok()).collect()
}

/// Calls that have no output yet.
pub fn open_calls(parts: &[Part]) -> Vec<ToolCall> {
    let done = |id: &str| {
        let mut outputs = parts.iter();
        outputs.any(|p| matches!(p, Part::ToolOutput { id: of, .. } if of == id))
    };
    let calls = parts.iter().filter_map(|p| match p {
        Part::ToolCall {
            id,
            name,
            arguments,
        } if !done(id) => Some(ToolCall {
            id: id.clone(),
            name: name.clone(),
            arguments: arguments.clone(),
        }),
        _ => None,
    });
    calls.collect()
}

pub fn notices(parts: &[Part]) -> String {
    let texts = parts.iter().filter_map(|p| match p {
        Part::Notice { text } => Some(text.as_str()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("\n\n")
}

/// The text alone, for search and summaries.
pub fn body(parts: &[Part]) -> String {
    let texts = parts.iter().filter_map(|p| match p {
        Part::Text { text } => Some(text.trim()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("\n\n")
}
