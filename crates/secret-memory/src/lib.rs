//! What the assistant remembers: core memory, which is always in the prompt,
//! and facts, documents, and past chats, which are looked up when needed.

mod index;
mod profiles;
mod search;
mod service;
mod text;

pub use index::Batch;
pub use profiles::{Imported, NewProfile, ProfileChanges};
pub use search::Search;
pub use service::{Author, CoreKind, MemoryService, NewMemory, PromptCore, Space};
pub use text::estimate_tokens;

use secret_db::DbError;
use secret_models::ModelServiceError;
use secret_settings::SettingsError;

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("{0}")]
    Invalid(String),
    #[error("there is no such {0}")]
    NotFound(&'static str),
    #[error("you already have a profile with that name")]
    NameTaken,
    #[error("this profile has chats; delete them too, or keep the profile")]
    HasChats,
    #[error(
        "core memory would take about {used} tokens, over the limit of {limit}; shorten it, or save details as memories instead"
    )]
    CoreTooLong { used: usize, limit: usize },
    #[error(transparent)]
    Models(#[from] ModelServiceError),
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Db(#[from] DbError),
}

pub type Result<T> = std::result::Result<T, MemoryError>;
