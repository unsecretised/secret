//! A passkey device in software. It makes real signatures.

use url::Url;
use webauthn_authenticator_rs::AuthenticatorBackend;
use webauthn_authenticator_rs::softpasskey::SoftPasskey;

use crate::{
    CreationChallengeResponse, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse,
};

pub struct Device {
    inner: SoftPasskey,
    origin: Url,
    user_handle: Vec<u8>,
}

impl Device {
    pub fn new(origin: &str) -> Self {
        Device {
            inner: SoftPasskey::new(true),
            origin: origin.parse().unwrap(),
            user_handle: Vec::new(),
        }
    }

    pub fn register(
        &mut self,
        mut challenge: CreationChallengeResponse,
    ) -> RegisterPublicKeyCredential {
        let selection = challenge
            .public_key
            .authenticator_selection
            .as_mut()
            .unwrap();
        assert!(selection.require_resident_key);
        // The software device cannot store the account itself, so `Device` does.
        selection.require_resident_key = false;
        self.user_handle = challenge.public_key.user.id.to_vec();
        self.inner
            .perform_register(self.origin.clone(), challenge.public_key, 60_000)
            .unwrap()
    }

    pub fn sign_in(
        &mut self,
        mut challenge: RequestChallengeResponse,
        credential_id: &[u8],
    ) -> PublicKeyCredential {
        // A real device finds the credential itself.
        challenge.public_key.allow_credentials = vec![
            serde_json::from_value(serde_json::json!({
                "type": "public-key",
                "id": base64_url(credential_id),
            }))
            .unwrap(),
        ];
        let mut answer = self
            .inner
            .perform_auth(self.origin.clone(), challenge.public_key, 60_000)
            .unwrap();
        answer.response.user_handle = Some(self.user_handle.clone());
        answer
    }
}

fn base64_url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}
