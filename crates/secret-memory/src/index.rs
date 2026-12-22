//! Preparing memory for searching, in the background.

use std::time::Duration;

use secret_db::memories as store;
use secret_db::{DbError, begin, begin_system};
use secret_models::{ModelError, ModelServiceError, Role, Target};
use secret_types::Actor;
use uuid::Uuid;

use crate::Result;
use crate::service::MemoryService;
use crate::text::{first_chars, pieces};

/// Texts sent to the embedding model at once. Small, because a chat may be
/// waiting for its turn.
const BATCH: i64 = 16;
const LIMIT: Duration = Duration::from_secs(120);

/// Pieces that need vectors.
pub struct Batch {
    pub target: Target,
    chunks: Vec<(Uuid, String)>,
}

impl MemoryService {
    /// Makes finished exchanges findable from other chats. Returns whether
    /// there may be more.
    pub async fn index_messages(&self) -> Result<bool> {
        const COUNT: i64 = 100;
        let mut tx = begin_system(&self.pool).await?;
        let found = store::unindexed_messages(&mut tx, COUNT).await?;
        for m in &found {
            let mut cut = Vec::new();
            if m.memory && !m.answer.trim().is_empty() {
                // Every piece starts with the question, which says what an
                // answer is about.
                let question = first_chars(m.question.as_deref().unwrap_or("").trim(), 500);
                cut = pieces(&format!("User: {question}\nAssistant:"), &m.answer);
            } else if m.memory {
                cut = pieces("User:", m.question.as_deref().unwrap_or(""));
            }
            store::index_message(&mut tx, m.message_id, &cut).await?;
        }
        tx.commit().await.map_err(DbError::from)?;
        Ok(found.len() == COUNT as usize)
    }

    pub async fn users_to_index(&self) -> Result<Vec<Uuid>> {
        let mut tx = begin_system(&self.pool).await?;
        Ok(store::users_with_chunks(&mut tx).await?)
    }

    /// The next pieces of this user's memory that need vectors. When a new
    /// embedding model has caught up, searches switch to it here; until then
    /// they use the old one.
    pub async fn next_batch(&self, user_id: Uuid) -> Result<Option<Batch>> {
        let actor = Actor::user(user_id);
        let model_id = match self.models.candidates(&actor, Role::Embeddings, None).await {
            // Only the first: vectors of different models cannot be mixed,
            // so another model is no substitute.
            Ok(ids) => ids[0],
            Err(ModelServiceError::NoModel(_)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut tx = begin(&self.pool, &actor).await?;
        let chunks = store::missing_vectors(&mut tx, user_id, model_id, BATCH).await?;
        if chunks.is_empty() {
            if store::index_model(&mut tx, user_id).await? != Some(model_id) {
                store::switch_index(&mut tx, user_id, model_id).await?;
                tx.commit().await.map_err(DbError::from)?;
            }
            return Ok(None);
        }
        drop(tx);
        let target = self.models.target(&actor, model_id).await?;
        Ok(Some(Batch { target, chunks }))
    }

    pub async fn embed_batch(&self, user_id: Uuid, batch: Batch) -> Result<()> {
        let Batch { target, chunks } = batch;
        let texts: Vec<&str> = chunks.iter().map(|(_, text)| text.as_str()).collect();
        let mut vectors: Vec<Option<Vec<f32>>> = Vec::new();
        match self.models.embed(&target, &texts, LIMIT).await {
            Ok(all) => vectors.extend(all.into_iter().map(Some)),
            // One bad text fails them all, so find it.
            Err(error) if is_refusal(&error) => {
                for text in &texts {
                    vectors.push(match self.models.embed(&target, &[text], LIMIT).await {
                        Ok(mut one) => one.pop(),
                        Err(error) if is_refusal(&error) => None,
                        Err(error) => return Err(error.into()),
                    });
                }
                if vectors.iter().all(Option::is_none) && texts.len() > 1 {
                    // It is the model, not the texts.
                    return Err(error.into());
                }
            }
            Err(error) => return Err(error.into()),
        }
        let mut tx = begin(&self.pool, &Actor::user(user_id)).await?;
        for ((id, _), vector) in chunks.iter().zip(&vectors) {
            store::add_vector(&mut tx, *id, target.model_id, vector.as_deref()).await?;
        }
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// `(pieces, pieces done, model in use, model being prepared)`.
    pub async fn index_status(
        &self,
        actor: &Actor,
    ) -> Result<(i64, i64, Option<Uuid>, Option<Uuid>)> {
        let user_id = crate::service::owner(actor);
        let wanted = match self.models.candidates(actor, Role::Embeddings, None).await {
            Ok(ids) => Some(ids[0]),
            Err(ModelServiceError::NoModel(_)) => None,
            Err(error) => return Err(error.into()),
        };
        let mut tx = begin(&self.pool, actor).await?;
        let active = store::index_model(&mut tx, user_id).await?;
        let (pieces, done) = store::index_progress(&mut tx, user_id, wanted.or(active)).await?;
        Ok((pieces, done, active, wanted.filter(|w| Some(*w) != active)))
    }
}

/// The server understood, and said no to this input.
fn is_refusal(error: &ModelServiceError) -> bool {
    let ModelServiceError::Model(error) = error else {
        return false;
    };
    matches!(
        error,
        ModelError::Status {
            status: 400 | 413 | 422 | 500,
            ..
        } | ModelError::Protocol(_)
    )
}
