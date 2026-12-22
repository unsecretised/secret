//! Encrypts stored credentials. The master key stays outside the database.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error(
        "the master key is missing, but stored credentials need it. Restore it, or remove those credentials"
    )]
    Missing,
    #[error("the master key is not valid")]
    BadKey,
    #[error("a stored credential could not be decrypted; enter it again")]
    Decrypt,
    #[error("could not use the Keychain: {0}")]
    Keychain(String),
    #[error("could not use the master key file: {0}")]
    File(#[from] std::io::Error),
    #[error("{0} can be read by other users; run chmod 600 on it")]
    Exposed(PathBuf),
}

type Key = Zeroizing<[u8; 32]>;

/// Where the master key is kept.
#[derive(Debug, Clone)]
pub enum KeySource {
    /// The login Keychain, through Apple's `security` tool. An item made that
    /// way stays readable when Secret is rebuilt; one made by an unsigned
    /// program would prompt after every build.
    Keychain { service: String },
    /// A file only its owner can read, for tests and other systems.
    File(PathBuf),
}

const ACCOUNT: &str = "master-key";

impl KeySource {
    /// Whether there is a usable key.
    pub fn exists(&self) -> Result<bool, VaultError> {
        Ok(self.load()?.is_some())
    }

    /// The key as text, for backups.
    pub fn export(&self) -> Result<Option<Zeroizing<String>>, VaultError> {
        Ok(self.load()?.map(|key| to_hex(&key)))
    }

    /// Uses a key from a backup. If there is another one, it is kept under
    /// another name with `stamp` in it, which is returned.
    pub fn import(&self, text: &str, stamp: &str) -> Result<Option<String>, VaultError> {
        let key = parse_hex(text.as_bytes()).ok_or(VaultError::BadKey)?;
        let old = match self.load()? {
            Some(old) if *old == *key => return Ok(None),
            Some(old) => old,
            None => return self.store(&key).map(|()| None),
        };
        let (aside, name) = self.aside(stamp);
        aside.store(&old)?;
        self.remove()?;
        if let Err(error) = self.store(&key) {
            self.store(&old)?;
            return Err(error);
        }
        Ok(Some(name))
    }

    /// Where an old key is kept, and what to call that.
    fn aside(&self, stamp: &str) -> (KeySource, String) {
        match self {
            KeySource::Keychain { service } => {
                let service = format!("{service}.old-{stamp}");
                (
                    KeySource::Keychain {
                        service: service.clone(),
                    },
                    service,
                )
            }
            KeySource::File(path) => {
                let path = path.with_extension(format!("old-{stamp}"));
                (KeySource::File(path.clone()), path.display().to_string())
            }
        }
    }

    /// Takes back what [`import`](Self::import) did, however far it got.
    pub fn undo_import(&self, stamp: &str) -> Result<(), VaultError> {
        let (aside, _) = self.aside(stamp);
        if let Some(old) = aside.load()? {
            if self.load()?.is_some() {
                self.remove()?;
            }
            self.store(&old)?;
            aside.remove()?;
        }
        Ok(())
    }

    fn remove(&self) -> Result<(), VaultError> {
        match self {
            KeySource::Keychain { service } => {
                let output = Command::new("/usr/bin/security")
                    .args(["delete-generic-password", "-a", ACCOUNT, "-s", service])
                    .output()?;
                match output.status.success() {
                    true => Ok(()),
                    false => Err(keychain_error(&output.stderr)),
                }
            }
            KeySource::File(path) => Ok(fs::remove_file(path)?),
        }
    }

    fn load(&self) -> Result<Option<Key>, VaultError> {
        let hex = match self {
            KeySource::Keychain { service } => {
                let output = Command::new("/usr/bin/security")
                    .args(["find-generic-password", "-a", ACCOUNT, "-s", service, "-w"])
                    .output()?;
                match output.status.code() {
                    Some(0) => Zeroizing::new(output.stdout),
                    Some(44) => return Ok(None), // No such item.
                    _ => return Err(keychain_error(&output.stderr)),
                }
            }
            KeySource::File(path) => match fs::metadata(path) {
                Ok(meta) if meta.permissions().mode() & 0o077 != 0 => {
                    return Err(VaultError::Exposed(path.clone()));
                }
                Ok(_) => Zeroizing::new(fs::read(path)?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.into()),
            },
        };
        parse_hex(&hex).map(Some).ok_or(VaultError::BadKey)
    }

    fn store(&self, key: &Key) -> Result<(), VaultError> {
        let hex = to_hex(key);
        match self {
            KeySource::Keychain { service } => {
                // Through standard input, because arguments are visible to
                // every program on the machine.
                let mut child = Command::new("/usr/bin/security")
                    .arg("-i")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()?;
                let command = Zeroizing::new(format!(
                    "add-generic-password -a {ACCOUNT} -s \"{service}\" -w {}\n",
                    *hex
                ));
                let mut input = child.stdin.take().expect("piped");
                input.write_all(command.as_bytes())?;
                drop(input);
                let output = child.wait_with_output()?;
                // `security -i` succeeds even if a command inside it failed.
                match self.load()? {
                    Some(saved) if *saved == **key => Ok(()),
                    _ => Err(keychain_error(&output.stderr)),
                }
            }
            KeySource::File(path) => {
                if let Some(folder) = path.parent() {
                    fs::create_dir_all(folder)?;
                }
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)?
                    .write_all(hex.as_bytes())?;
                Ok(())
            }
        }
    }
}

fn keychain_error(stderr: &[u8]) -> VaultError {
    VaultError::Keychain(String::from_utf8_lossy(stderr).trim().to_owned())
}

fn to_hex(key: &Key) -> Zeroizing<String> {
    Zeroizing::new(key.iter().map(|b| format!("{b:02x}")).collect())
}

fn parse_hex(text: &[u8]) -> Option<Key> {
    let text = std::str::from_utf8(text).ok()?.trim();
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut key = Zeroizing::new([0; 32]);
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(key)
}

#[derive(Clone)]
pub struct Vault(Arc<XChaCha20Poly1305>);

impl Vault {
    /// Loads the master key. Creates one only if `may_create`, which must be
    /// false when something is already encrypted: a new key could not open it.
    pub fn open(source: &KeySource, may_create: bool) -> Result<Vault, VaultError> {
        let key = match source.load()? {
            Some(key) => key,
            None if may_create => {
                let mut key = Zeroizing::new([0; 32]);
                getrandom::fill(&mut *key).expect("the operating system provides randomness");
                source.store(&key)?;
                key
            }
            None => return Err(VaultError::Missing),
        };
        Ok(Vault::from_key(&key))
    }

    /// With a key that [`KeySource::export`] gave.
    pub fn from_text(text: &str) -> Result<Vault, VaultError> {
        let key = parse_hex(text.as_bytes()).ok_or(VaultError::BadKey)?;
        Ok(Vault::from_key(&key))
    }

    pub fn from_key(key: &[u8; 32]) -> Vault {
        Vault(Arc::new(XChaCha20Poly1305::new(key.into())))
    }

    /// Encrypts `text`. It can only be opened with the same `owner`, so a
    /// ciphertext copied to another row is useless.
    pub fn seal(&self, owner: &str, text: &str) -> Vec<u8> {
        let mut nonce = [0; 24];
        getrandom::fill(&mut nonce).expect("the operating system provides randomness");
        let payload = Payload {
            msg: text.as_bytes(),
            aad: owner.as_bytes(),
        };
        let sealed = self
            .0
            .encrypt(&XNonce::from(nonce), payload)
            .expect("the text is far below the size limit");
        [&nonce[..], &sealed].concat()
    }

    pub fn unseal(&self, owner: &str, sealed: &[u8]) -> Result<Zeroizing<String>, VaultError> {
        let (nonce, msg) = sealed
            .split_first_chunk::<24>()
            .ok_or(VaultError::Decrypt)?;
        let payload = Payload {
            msg,
            aad: owner.as_bytes(),
        };
        let text = self
            .0
            .decrypt(&XNonce::from(*nonce), payload)
            .map_err(|_| VaultError::Decrypt)?;
        String::from_utf8(text)
            .map(Zeroizing::new)
            .map_err(|_| VaultError::Decrypt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_text_opens_only_with_the_same_key_and_owner() {
        let vault = Vault::from_key(&[1; 32]);
        let sealed = vault.seal("a", "sk-123");
        assert_eq!(*vault.unseal("a", &sealed).unwrap(), "sk-123");
        assert_ne!(sealed, vault.seal("a", "sk-123"));
        assert!(vault.unseal("b", &sealed).is_err());
        assert!(Vault::from_key(&[2; 32]).unseal("a", &sealed).is_err());
        let mut changed = sealed.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(vault.unseal("a", &changed).is_err());
        assert!(vault.unseal("a", &sealed[..10]).is_err());
    }

    #[test]
    fn a_key_file_is_private_and_never_silently_replaced() {
        let folder = std::env::temp_dir().join(format!("secret-vault-{}", uuid::Uuid::new_v4()));
        let path = folder.join("key");
        let source = KeySource::File(path.clone());
        assert!(matches!(
            Vault::open(&source, false),
            Err(VaultError::Missing)
        ));
        let sealed = Vault::open(&source, true).unwrap().seal("a", "x");
        let again = Vault::open(&source, true).unwrap();
        assert_eq!(*again.unseal("a", &sealed).unwrap(), "x");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            Vault::open(&source, true),
            Err(VaultError::Exposed(_))
        ));
        fs::remove_dir_all(folder).unwrap();
    }

    /// Uses the real login Keychain, so it only runs when asked for:
    /// `cargo test -p secret-vault -- --ignored`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "touches the login Keychain"]
    fn the_keychain_keeps_the_key() {
        let service = format!("secret-harness.test-{}", uuid::Uuid::new_v4());
        let source = KeySource::Keychain {
            service: service.clone(),
        };
        let result = std::panic::catch_unwind(|| {
            assert!(!source.exists().unwrap());
            let sealed = Vault::open(&source, true).unwrap().seal("a", "x");
            let again = Vault::open(&source, false).unwrap();
            assert_eq!(*again.unseal("a", &sealed).unwrap(), "x");
        });
        let _ = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", &service])
            .output();
        assert!(!source.exists().unwrap(), "cleaned up");
        result.unwrap();
    }
}
