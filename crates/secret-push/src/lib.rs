//! Sends notifications through the Apple Push Notification service (APNs).

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;

/// Apple wants a new token every 20 to 60 minutes.
const TOKEN_AGE: Duration = Duration::from_secs(40 * 60);
/// Apple keeps a notification this long for a device that is off.
const KEEP: u64 = 24 * 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub key_id: String,
    pub team_id: String,
    /// The bundle ID of the app.
    pub topic: String,
    /// The contents of the `.p8` file.
    pub key: String,
}

/// Whether the text is a key that can sign.
pub fn is_key(pem: &str) -> bool {
    SigningKey::from_pkcs8_pem(pem.trim()).is_ok()
}

#[derive(Debug, Clone)]
pub struct Push {
    /// The same one again replaces it on the device.
    pub id: Uuid,
    pub title: String,
    pub body: String,
    /// Shown together on the device.
    pub thread: Option<String>,
    pub category: String,
    /// Without a sound, and without lighting up the screen.
    pub quiet: bool,
    /// For the app.
    pub data: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    /// The app was removed, or will never get anything at this token.
    #[error("Apple no longer knows this device ({0})")]
    Gone(String),
    /// The key, its IDs, or the topic are wrong.
    #[error("Apple refused the notification: {0}")]
    Refused(String),
    /// Worth trying again.
    #[error("Apple's server could not take it now: {0}")]
    Later(String),
}

struct Connection {
    config: Config,
    client: reqwest::Client,
    token: String,
    made: Instant,
}

/// Keeps one connection for as long as nothing about it changes.
#[derive(Clone, Default)]
pub struct Apns(Arc<Mutex<Option<Connection>>>, Arc<OnceLock<String>>);

impl Apns {
    /// Sends to a pretend server from now on, instead of Apple's.
    #[cfg(any(test, feature = "test-support"))]
    pub fn pretend(&self, url: &str) {
        let _ = self.1.set(url.to_owned());
    }

    async fn connection(&self, config: &Config) -> Result<(reqwest::Client, String), PushError> {
        let mut slot = self.0.lock().await;
        // A connection belongs to one team and its keys.
        let same = slot.take().filter(|c| c.config == *config);
        let client = match &same {
            Some(c) => c.client.clone(),
            None => reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .http2_keep_alive_interval(Duration::from_secs(300))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| PushError::Later(e.without_url().to_string()))?,
        };
        let (token, made) = match same.filter(|c| c.made.elapsed() < TOKEN_AGE) {
            Some(c) => (c.token, c.made),
            None => (sign(config, SystemTime::now())?, Instant::now()),
        };
        *slot = Some(Connection {
            config: config.clone(),
            client: client.clone(),
            token: token.clone(),
            made,
        });
        Ok((client, token))
    }

    /// `sandbox` is for apps that were installed by Xcode.
    pub async fn send(
        &self,
        config: &Config,
        device: &str,
        sandbox: bool,
        push: &Push,
    ) -> Result<(), PushError> {
        let host = match (self.1.get(), sandbox) {
            (Some(url), _) => url,
            (None, true) => "https://api.sandbox.push.apple.com",
            (None, false) => "https://api.push.apple.com",
        };
        let (client, token) = self.connection(config).await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let until = now.unwrap_or_default().as_secs() + KEEP;
        let request = client
            .post(format!("{host}/3/device/{device}"))
            .header("authorization", format!("bearer {token}"))
            .header("apns-topic", &config.topic)
            .header("apns-push-type", "alert")
            .header("apns-priority", if push.quiet { "5" } else { "10" })
            .header("apns-expiration", until.to_string())
            .header("apns-id", push.id.to_string())
            .header("apns-collapse-id", push.id.to_string())
            .json(&payload(push));
        // The address holds the device's token.
        let later = |e: reqwest::Error| PushError::Later(e.without_url().to_string());
        let answer = request.send().await.map_err(later)?;
        let status = answer.status();
        if status.is_success() {
            return Ok(());
        }
        #[derive(Deserialize)]
        struct Problem {
            reason: String,
        }
        let reason = match answer.json::<Problem>().await {
            Ok(problem) => problem.reason.chars().take(100).collect(),
            Err(_) => format!("status {}", status.as_u16()),
        };
        Err(match (status.as_u16(), reason.as_str()) {
            (410, _) | (_, "BadDeviceToken" | "DeviceTokenNotForTopic") => PushError::Gone(reason),
            (_, "ExpiredProviderToken") => {
                *self.0.lock().await = None;
                PushError::Later(reason)
            }
            (429 | 500.., _) => PushError::Later(reason),
            _ => PushError::Refused(reason),
        })
    }
}

fn payload(push: &Push) -> Value {
    let mut aps = json!({
        "alert": { "title": push.title, "body": push.body },
        "category": push.category,
        "interruption-level": if push.quiet { "passive" } else { "active" },
    });
    if !push.quiet {
        aps["sound"] = json!("default");
    }
    if let Some(thread) = &push.thread {
        aps["thread-id"] = json!(thread);
    }
    json!({ "aps": aps, "secret": push.data })
}

/// A JSON Web Token, signed with ES256.
fn sign(config: &Config, now: SystemTime) -> Result<String, PushError> {
    let key = SigningKey::from_pkcs8_pem(config.key.trim());
    let key = key.map_err(|_| PushError::Refused("the key cannot be read".into()))?;
    let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let part = |v: Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let text = format!(
        "{}.{}",
        part(json!({ "alg": "ES256", "kid": config.key_id })),
        part(json!({ "iss": config.team_id, "iat": now }))
    );
    let signature: Signature = key.sign(text.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(signature.to_bytes());
    Ok(format!("{text}.{signature}"))
}

/// Made for tests, laid out like Apple's, and known to nobody there.
#[cfg(any(test, feature = "test-support"))]
pub const TEST_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGTAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBHkwdwIBAQQgzsa7UK0o/02yiXk3
64/iOCFWwo2N4LcRlw+aa1nujyCgCgYIKoZIzj0DAQehRANCAASjmPIGKuJamKbJ
BvbmuFoEoFqVzIu77iNPb7JxuDueNEzuW5jRtxzjXrT0qj+RQmaKBmR209Fuqvr7
e/+zQeNY
-----END PRIVATE KEY-----
";

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::VerifyingKey;
    use p256::ecdsa::signature::Verifier;

    fn config() -> Config {
        Config {
            key_id: "ABC123DEFG".into(),
            team_id: "DEF123GHIJ".into(),
            topic: "com.example.app".into(),
            key: TEST_KEY.into(),
        }
    }

    fn push(quiet: bool) -> Push {
        Push {
            id: Uuid::from_u128(1),
            title: "\u{1}🎄".repeat(50),
            body: "\u{1}🎄".repeat(150),
            thread: Some("chat".into()),
            category: "waiting".into(),
            quiet,
            data: json!({ "event": "waiting" }),
        }
    }

    #[test]
    fn tokens_are_signed_as_apple_wants_them() {
        let now = UNIX_EPOCH + Duration::from_secs(1_437_179_036);
        let token = sign(&config(), now).unwrap();
        let (text, signature) = token.rsplit_once('.').unwrap();
        let (header, claims) = text.split_once('.').unwrap();
        let read = |part: &str| -> Value {
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
        };
        assert_eq!(read(header), json!({ "alg": "ES256", "kid": "ABC123DEFG" }));
        assert_eq!(
            read(claims),
            json!({ "iss": "DEF123GHIJ", "iat": 1_437_179_036 })
        );
        let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        let signature = Signature::from_slice(&signature).unwrap();
        let key = SigningKey::from_pkcs8_pem(TEST_KEY.trim()).unwrap();
        let key = VerifyingKey::from(&key);
        key.verify(text.as_bytes(), &signature).unwrap();
        assert!(is_key(TEST_KEY) && !is_key("-----BEGIN PRIVATE KEY-----"));
    }

    #[test]
    fn quiet_ones_make_no_sound_and_all_fit() {
        let (loud, quiet) = (payload(&push(false)), payload(&push(true)));
        assert_eq!(loud["aps"]["sound"], "default");
        assert!(quiet["aps"]["sound"].is_null());
        assert_eq!(quiet["aps"]["interruption-level"], "passive");
        assert!(loud.to_string().len() < 4096);
    }

    /// Asks Apple, with a key it does not know. Only shows that the address,
    /// HTTP/2, and the way errors are read are right.
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn apple_answers() {
        let apns = Apns::default();
        for sandbox in [true, false] {
            let sent = apns
                .send(&config(), &"0".repeat(64), sandbox, &push(false))
                .await;
            match sent {
                Err(PushError::Refused(why)) => assert_eq!(why, "InvalidProviderToken"),
                other => panic!("{other:?}"),
            }
        }
    }
}
