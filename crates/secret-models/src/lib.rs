//! Talking to model servers that follow the OpenAI API.

mod address;
mod client;
mod service;
#[cfg(feature = "test-support")]
pub mod testing;
mod think;
mod tool_text;

pub use address::{PublicOnly, is_allowed_literal};
pub use client::{
    ChatMessage, ChatStream, Delta, ModelError, SPEECH_RATE, SpeechStream, ToolCall, ToolSpec,
    Usage, Voice,
};
pub use service::{
    CAPABILITIES, EndpointChanges, ModelService, ModelServiceError, NewEndpoint, Role, Target,
    TestReport, open_vault, vault_in_use,
};
