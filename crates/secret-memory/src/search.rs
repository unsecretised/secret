//! Finding what is relevant: by words and by meaning, merged, then reordered
//! by a reranking model if there is one.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use secret_db::begin;
use secret_db::memories::{self as store, Hit, Reach};
use secret_models::{ModelServiceError, Role};
use secret_settings::{Context, keys};
use secret_types::Actor;
use uuid::Uuid;

use crate::service::{MemoryService, Space, owner};
use crate::text::{first_chars, is_common};
use crate::{MemoryError, Result};

/// Taken from each search before merging.
const CANDIDATES: i64 = 30;
/// Someone is waiting, so slow models are given up on.
const LIMIT: Duration = Duration::from_secs(15);

pub struct Search<'a> {
    pub query: &'a str,
    /// Any of `fact`, `document`, and `chat`.
    pub sources: Vec<String>,
    /// Leave out this chat's own messages.
    pub except_chat: Option<Uuid>,
    pub limit: usize,
}

/// Reciprocal rank fusion: being high in either list counts, and being in
/// both counts more. The two kinds of score cannot be compared directly.
fn merge(lists: Vec<Vec<Hit>>) -> Vec<Hit> {
    let mut scores: HashMap<Uuid, (f64, Hit)> = HashMap::new();
    for list in lists {
        for (rank, hit) in list.into_iter().enumerate() {
            let score = 1.0 / (60.0 + rank as f64);
            scores.entry(hit.chunk_id).or_insert((0.0, hit)).0 += score;
        }
    }
    let mut merged: Vec<(f64, Hit)> = scores.into_values().collect();
    merged.sort_by(|(a, x), (b, y)| b.total_cmp(a).then(x.chunk_id.cmp(&y.chunk_id)));
    // A chat that was copied has the same text twice.
    let mut seen = HashSet::new();
    merged.retain(|(_, hit)| seen.insert((hit.source.clone(), hit.body.clone())));
    merged.into_iter().map(|(_, hit)| hit).collect()
}

impl MemoryService {
    /// Best first. If a model is unavailable, does what it can without it.
    pub async fn search(
        &self,
        actor: &Actor,
        space: Space,
        search: Search<'_>,
    ) -> Result<Vec<Hit>> {
        let user_id = owner(actor);
        let query = search.query.replace('\0', "");
        let query = first_chars(query.trim(), 2000);
        if query.is_empty() {
            return Err(MemoryError::Invalid("the search is empty".into()));
        }
        let ctx = Context {
            user: Some(user_id),
            profile: space.profile_id,
            chat: None,
        };
        let min_similarity = self
            .settings
            .get(actor, &ctx, keys::MIN_SIMILARITY)
            .await?
            .value;
        let min_similarity = min_similarity.as_f64().expect("validated as an integer") / 100.0;
        let reach = Reach {
            user_id,
            profile_id: space.profile_id,
            global: space.global,
            sources: search.sources,
            except_chat: search.except_chat,
        };

        let vector = self.query_vector(actor, query).await?;
        let mut tx = begin(&self.pool, actor).await?;
        let mut words = store::words(&mut tx, query).await?;
        words.retain(|w| !is_common(w));
        words.truncate(50);
        let mut lists = Vec::new();
        if !words.is_empty() {
            lists.push(store::keyword_search(&mut tx, &reach, &words, CANDIDATES).await?);
        }
        if let Some((model_id, vector)) = vector {
            let found = store::vector_search(
                &mut tx,
                &reach,
                model_id,
                &vector,
                min_similarity,
                CANDIDATES,
            );
            lists.push(found.await?);
        }
        drop(tx);
        let mut hits = merge(lists);
        hits.truncate(CANDIDATES as usize);
        let mut hits = self.rerank(actor, query, hits).await?;
        hits.truncate(search.limit);
        Ok(hits)
    }

    /// The query as seen by the model whose vectors are in the index.
    async fn query_vector(&self, actor: &Actor, query: &str) -> Result<Option<(Uuid, Vec<f32>)>> {
        let mut tx = begin(&self.pool, actor).await?;
        let model_id = store::index_model(&mut tx, owner(actor)).await?;
        drop(tx);
        let Some(model_id) = model_id else {
            return Ok(None);
        };
        let result = async {
            let target = self.models.target(actor, model_id).await?;
            self.models.embed(&target, &[query], LIMIT).await
        };
        match result.await {
            Ok(mut vectors) => Ok(vectors.pop().map(|v| (model_id, v))),
            Err(ModelServiceError::Db(error)) => Err(error.into()),
            Err(error) => {
                tracing::warn!(%error, "searching memory by words only");
                Ok(None)
            }
        }
    }

    async fn rerank(&self, actor: &Actor, query: &str, hits: Vec<Hit>) -> Result<Vec<Hit>> {
        if hits.len() < 2 {
            return Ok(hits);
        }
        let result = async {
            let ids = self.models.candidates(actor, Role::Reranking, None).await?;
            let target = self.models.target(actor, ids[0]).await?;
            let texts: Vec<&str> = hits.iter().map(|h| h.body.as_str()).collect();
            self.models.rerank(&target, query, &texts, LIMIT).await
        };
        let order = match result.await {
            Ok(order) => order,
            Err(ModelServiceError::NoModel(_)) => return Ok(hits),
            Err(ModelServiceError::Db(error)) => return Err(error.into()),
            Err(error) => {
                tracing::warn!(%error, "memory was not reranked");
                return Ok(hits);
            }
        };
        let mut hits: Vec<Option<Hit>> = hits.into_iter().map(Some).collect();
        let mut ordered: Vec<Hit> = order.into_iter().filter_map(|i| hits[i].take()).collect();
        // Any the model left out keep their order at the end.
        ordered.extend(hits.into_iter().flatten());
        Ok(ordered)
    }
}
