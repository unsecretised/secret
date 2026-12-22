//! Passkey exchanges in progress. Each has two requests, and what the server
//! must remember in between stays in memory: it lives for minutes, and losing
//! it in a restart only means trying again.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use uuid::Uuid;
use webauthn_rs::prelude::{DiscoverableAuthentication, PasskeyRegistration};

const LIFETIME: Duration = Duration::from_secs(5 * 60);
const CAPACITY: usize = 10_000;

pub enum Ceremony {
    SignUp {
        user_id: Uuid,
        handle: String,
        display_name: String,
        setup_code_hash: Option<Vec<u8>>,
        state: PasskeyRegistration,
        domain: String,
    },
    AddPasskey {
        user_id: Uuid,
        /// Set when the person is getting back in with a recovery code.
        recovery_code_hash: Option<Vec<u8>>,
        state: PasskeyRegistration,
        domain: String,
    },
    SignIn {
        state: DiscoverableAuthentication,
        domain: String,
    },
}

#[derive(Default)]
pub struct Ceremonies(Mutex<HashMap<Uuid, (Instant, Ceremony)>>);

impl Ceremonies {
    /// `None` if too many are in progress.
    pub fn begin(&self, ceremony: Ceremony) -> Option<Uuid> {
        let mut all = self.0.lock().expect("not poisoned");
        if all.len() >= CAPACITY {
            all.retain(|_, (started, _)| started.elapsed() < LIFETIME);
            if all.len() >= CAPACITY {
                return None;
            }
        }
        // Version 4, because whoever knows the ID can finish the ceremony.
        let id = Uuid::new_v4();
        all.insert(id, (Instant::now(), ceremony));
        Some(id)
    }

    /// Removes the ceremony, so a challenge can only be answered once.
    pub fn take(&self, id: Uuid) -> Option<Ceremony> {
        let (started, ceremony) = self.0.lock().expect("not poisoned").remove(&id)?;
        (started.elapsed() < LIFETIME).then_some(ceremony)
    }
}
