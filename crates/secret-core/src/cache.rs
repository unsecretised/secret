//! Keeps recently used chats in memory.

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use lru::LruCache;
use secret_db::chats::{Chat, Message};
use uuid::Uuid;

/// A chat with its whole message tree.
#[derive(Debug)]
pub struct Loaded {
    pub chat: Chat,
    pub messages: Vec<Message>,
}

impl Loaded {
    pub fn is_unfinished(&self) -> bool {
        self.messages.iter().any(Message::is_unfinished)
    }
}

struct Inner {
    chats: LruCache<Uuid, Arc<Loaded>>,
    /// Counts invalidations, so that a chat read before a change is not
    /// stored after it.
    epoch: u64,
}

pub struct ChatCache(Mutex<Inner>);

impl Default for ChatCache {
    fn default() -> Self {
        ChatCache(Mutex::new(Inner {
            chats: LruCache::unbounded(),
            epoch: 0,
        }))
    }
}

impl ChatCache {
    /// The chat if it is cached and belongs to `user_id`, and the epoch to
    /// pass to [`ChatCache::put`] otherwise.
    pub fn get(&self, user_id: Uuid, id: Uuid) -> Result<Arc<Loaded>, u64> {
        let mut inner = self.0.lock().expect("no panics while held");
        match inner.chats.get(&id) {
            Some(loaded) if loaded.chat.user_id == user_id => Ok(loaded.clone()),
            _ => Err(inner.epoch),
        }
    }

    pub fn put(&self, epoch: u64, limit: usize, loaded: Arc<Loaded>) {
        let mut inner = self.0.lock().expect("no panics while held");
        if inner.epoch == epoch {
            inner.chats.put(loaded.chat.id, loaded);
        }
        match NonZeroUsize::new(limit) {
            Some(limit) => {
                while inner.chats.len() > limit.get() {
                    inner.chats.pop_lru();
                }
            }
            None => inner.chats.clear(),
        }
    }

    /// Call after committing any change to a chat.
    pub fn invalidate(&self, id: Uuid) {
        let mut inner = self.0.lock().expect("no panics while held");
        inner.epoch += 1;
        inner.chats.pop(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::OffsetDateTime;

    fn loaded(user_id: Uuid) -> Arc<Loaded> {
        let now = OffsetDateTime::now_utc();
        Arc::new(Loaded {
            chat: Chat {
                id: Uuid::now_v7(),
                user_id,
                title: String::new(),
                title_is_custom: false,
                model_id: None,
                head_message_id: None,
                branched_from: None,
                pinned: false,
                archived: false,
                profile_id: None,
                memory: true,
                created_at: now,
                updated_at: now,
            },
            messages: Vec::new(),
        })
    }

    #[test]
    fn chats_are_private_bounded_and_never_stale() {
        let cache = ChatCache::default();
        let (ann, bob) = (Uuid::now_v7(), Uuid::now_v7());
        let chats = [loaded(ann), loaded(ann), loaded(ann)];
        for chat in &chats {
            cache.put(0, 2, chat.clone());
        }
        assert!(cache.get(ann, chats[0].chat.id).is_err(), "pushed out");
        assert!(cache.get(ann, chats[2].chat.id).is_ok());
        assert!(cache.get(bob, chats[2].chat.id).is_err());

        let epoch = cache.get(ann, chats[0].chat.id).unwrap_err();
        cache.invalidate(chats[0].chat.id);
        cache.put(epoch, 2, chats[0].clone());
        assert!(
            cache.get(ann, chats[0].chat.id).is_err(),
            "read before the change"
        );
        cache.put(epoch + 1, 0, chats[0].clone());
        assert!(cache.get(ann, chats[0].chat.id).is_err(), "turned off");
    }
}
