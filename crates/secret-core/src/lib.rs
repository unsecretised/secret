//! Chats, and the engine that writes their answers.

mod approvals;
mod automation;
mod cache;
mod chats;
mod context;
mod deliver;
mod emails;
mod engine;
mod execute;
mod export;
mod hearing;
mod hooks;
mod integrations;
mod mcp;
mod notifications;
mod parts;
mod secrets;
mod services;
mod shares;
mod spoken;
mod stream;
mod voice;

pub use approvals::Decision;
pub use chats::{ChatChanges, ChatDetail, Idempotency, NewChat, Say, Started};
pub use emails::MAIL_PATH;
pub use engine::{Engine, QueueItem, QueueStatus};
pub use integrations::{Integration, check_programs};
pub use mcp::RETURN_PATH;
pub use notifications::{PushStatus, push_status, set_push_key};
pub use parts::Part;
pub use secret_tools::Programs;
pub use shares::{Limits as ShareLimits, Visit};
pub use stream::EventStream;
pub use voice::{Heard, Listening, Speech};

use secret_db::DbError;
use secret_memory::MemoryError;
use secret_models::ModelServiceError;
use secret_settings::SettingsError;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("{0}")]
    Invalid(String),
    #[error("there is no such {0}")]
    NotFound(&'static str),
    #[error("this chat is still being answered or waits for you; wait, decide, or stop it first")]
    Busy,
    #[error("this was already decided or answered")]
    Decided,
    #[error("this Idempotency-Key was already used for a different request")]
    KeyReused,
    #[error("these events have been removed; read the chat instead")]
    EventsGone,
    /// Code cannot be run at the moment.
    #[error(transparent)]
    Exec(#[from] secret_exec::ExecError),
    /// Apple would not take a notification.
    #[error("{0}")]
    Push(String),
    #[error("something went wrong inside a tool")]
    Tool,
    #[error(transparent)]
    Models(#[from] ModelServiceError),
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Db(#[from] DbError),
}

pub type Result<T> = std::result::Result<T, CoreError>;
