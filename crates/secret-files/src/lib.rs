//! Files that users and the assistant make, called artifacts. Contents are
//! on disk, one file for each version, and everything else is in Postgres.

pub mod documents;

use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::{Stream, StreamExt};
use secret_db::artifacts::{self as store, Artifact, NewVersion, Version};
use secret_db::{DbError, PgPool, begin, lock};
use secret_settings::{SettingsError, SettingsService, keys};
use secret_types::Actor;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("there is no such {0}")]
    NotFound(&'static str),
    #[error("{0}")]
    Invalid(String),
    #[error("the file is larger than {0} MB")]
    TooLarge(u64),
    #[error("this would exceed your storage limit of {0} MB; delete something first")]
    Full(u64),
    #[error("the upload was interrupted")]
    Interrupted,
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("could not use the file storage: {0}")]
    Io(#[from] io::Error),
}

pub type Result<T> = std::result::Result<T, FileError>;

/// Which artifacts a chat can see.
#[derive(Debug, Clone, Copy)]
pub struct View {
    pub profile_id: Option<Uuid>,
    /// Also those of no profile.
    pub global: bool,
}

/// What a new version belongs to.
pub enum Target {
    New {
        name: String,
        profile_id: Option<Uuid>,
        chat_id: Option<Uuid>,
    },
    Existing(Uuid),
}

/// Who made a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Author {
    User,
    Assistant,
}

impl Author {
    fn as_str(self) -> &'static str {
        match self {
            Author::User => "user",
            Author::Assistant => "assistant",
        }
    }
}

/// Contents that belong to nothing yet. Deleted when dropped.
pub struct Received {
    path: PathBuf,
    size: u64,
    sha256: String,
}

impl Drop for Received {
    fn drop(&mut self) {
        // Already moved away if it was saved.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Cheap to clone.
#[derive(Clone)]
pub struct Files(Arc<Inner>);

struct Inner {
    pool: PgPool,
    settings: SettingsService,
    folder: PathBuf,
}

fn owner(actor: &Actor) -> Uuid {
    actor.user_id.expect("artifacts belong to users")
}

fn make_folder(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// A name that is safe as the last part of a path on any system.
pub fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    let bad = |c: char| c.is_control() || "/\\:*?\"<>|".contains(c) || is_direction(c);
    if name.is_empty() || name.len() > 200 || name.starts_with('.') || name.contains(bad) {
        let message = "a file name has 1 to 200 bytes, does not start with a dot, and has none of / \\ : * ? \" < > |";
        return Err(FileError::Invalid(message.into()));
    }
    Ok(name.into())
}

/// Characters that can make `exe.txt` look like `txt.exe`.
fn is_direction(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub fn media_type(name: &str) -> String {
    let guess = mime_guess::from_path(name).first_or_octet_stream();
    guess.essence_str().to_owned()
}

/// The usual ending of files of a type.
pub fn extension(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" => "jpg", // Otherwise the first in the alphabet.
        "text/plain" => "txt",
        other => mime_guess::get_mime_extensions_str(other)
            .and_then(|all| all.first().copied())
            .unwrap_or("bin"),
    }
}

impl Files {
    /// `data` is the folder for everything outside the database.
    pub fn new(pool: PgPool, settings: SettingsService, data: &Path) -> Files {
        Files(Arc::new(Inner {
            pool,
            settings,
            folder: data.join("artifacts"),
        }))
    }

    fn user_folder(&self, user_id: Uuid) -> PathBuf {
        self.0.folder.join(user_id.to_string())
    }

    fn folder_of(&self, a: &Artifact) -> PathBuf {
        self.user_folder(a.user_id).join(a.id.to_string())
    }

    async fn megabytes(&self, key: &str) -> Result<u64> {
        let value = self.0.settings.system(key).await?;
        Ok(value.as_u64().expect("validated as an integer"))
    }

    pub async fn max_bytes(&self) -> Result<u64> {
        Ok(self.megabytes(keys::MAX_FILE).await? << 20)
    }

    /// Takes in the contents of a file, up to the size limit.
    pub async fn receive<B: AsRef<[u8]>, E>(
        &self,
        actor: &Actor,
        contents: impl Stream<Item = std::result::Result<B, E>>,
    ) -> Result<Received> {
        let limit = self.max_bytes().await?;
        let folder = self.user_folder(owner(actor));
        make_folder(&folder)?;
        let mut received = Received {
            path: folder.join(format!("new-{}", Uuid::now_v7())),
            size: 0,
            sha256: String::new(),
        };
        let mut file = tokio::fs::File::create_new(&received.path).await?;
        let mut hash = Sha256::new();
        let mut contents = std::pin::pin!(contents);
        while let Some(piece) = contents.next().await {
            let piece = piece.map_err(|_| FileError::Interrupted)?;
            let piece = piece.as_ref();
            received.size += piece.len() as u64;
            if received.size > limit {
                return Err(FileError::TooLarge(limit >> 20));
            }
            hash.update(piece);
            file.write_all(piece).await?;
        }
        file.sync_all().await?;
        received.sha256 = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Ok(received)
    }

    pub async fn receive_bytes(&self, actor: &Actor, contents: &[u8]) -> Result<Received> {
        let once = futures_util::stream::iter([Ok::<_, ()>(contents)]);
        self.receive(actor, once).await
    }

    /// Copies a file from elsewhere on this machine.
    pub async fn receive_file(&self, actor: &Actor, path: &Path) -> Result<Received> {
        let file = tokio::fs::File::open(path).await?;
        // A device or a pipe might never end.
        if !file.metadata().await?.is_file() {
            return Err(FileError::Invalid("that is not a file".into()));
        }
        let pieces = futures_util::stream::unfold(file, |mut file| async {
            let mut piece = vec![0; 65536];
            match file.read(&mut piece).await {
                Ok(0) => None,
                Ok(count) => {
                    piece.truncate(count);
                    Some((Ok(piece), file))
                }
                Err(error) => Some((Err(error), file)),
            }
        });
        self.receive(actor, pieces).await
    }

    /// Saves contents as a new artifact, or as a new version of one.
    pub async fn save(
        &self,
        actor: &Actor,
        target: Target,
        contents: Received,
        author: Author,
    ) -> Result<Artifact> {
        let user_id = owner(actor);
        let limit = self.megabytes(keys::STORAGE_LIMIT).await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        // One at a time for each user, or two could pass the limit together.
        lock(&mut tx, &format!("artifacts {user_id}")).await?;
        let used = store::bytes_used(&mut tx, user_id).await? as u64;
        if used + contents.size > limit << 20 {
            return Err(FileError::Full(limit));
        }
        let new = NewVersion {
            size_bytes: contents.size as i64,
            sha256: contents.sha256.clone(),
            author: author.as_str().into(),
        };
        let artifact = match target {
            Target::New {
                name,
                profile_id,
                chat_id,
            } => {
                let name = check_name(&name)?;
                let media = media_type(&name);
                let id = Uuid::now_v7();
                store::insert(&mut tx, id, user_id, profile_id, chat_id, &name, &media).await?;
                store::add_version(&mut tx, user_id, id, &new).await?
            }
            Target::Existing(id) => store::add_version(&mut tx, user_id, id, &new).await?,
        };
        let artifact = artifact.ok_or(FileError::NotFound("artifact"))?;
        let folder = self.folder_of(&artifact);
        make_folder(&folder)?;
        // Before the commit, so that every version in the database exists. If
        // the commit fails, the next version with this number replaces it.
        tokio::fs::rename(&contents.path, folder.join(artifact.version.to_string())).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok(artifact)
    }

    /// Newest first.
    pub async fn list(
        &self,
        actor: &Actor,
        view: Option<View>,
        search: Option<&str>,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<Artifact>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let view = view.map(|v| (v.profile_id, v.global));
        Ok(store::list(&mut tx, owner(actor), view, search, before, limit).await?)
    }

    pub async fn get(&self, actor: &Actor, view: Option<View>, id: Uuid) -> Result<Artifact> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let found = store::get(&mut tx, owner(actor), id).await?;
        let visible = |a: &Artifact| {
            view.is_none_or(|v| {
                a.profile_id == v.profile_id || (v.global && a.profile_id.is_none())
            })
        };
        found.filter(visible).ok_or(FileError::NotFound("artifact"))
    }

    /// Newest first.
    pub async fn versions(&self, actor: &Actor, id: Uuid) -> Result<Vec<Version>> {
        self.get(actor, None, id).await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::versions(&mut tx, owner(actor), id).await?)
    }

    /// Where the contents of a version are. They never change.
    pub async fn path(
        &self,
        actor: &Actor,
        artifact: &Artifact,
        version: Option<i32>,
    ) -> Result<PathBuf> {
        let version = version.unwrap_or(artifact.version);
        let mut tx = begin(&self.0.pool, actor).await?;
        let versions = store::versions(&mut tx, owner(actor), artifact.id).await?;
        if !versions.iter().any(|v| v.version == version) {
            return Err(FileError::NotFound("version"));
        }
        Ok(self.folder_of(artifact).join(version.to_string()))
    }

    /// Makes an old version the current one, as a new version.
    pub async fn restore(
        &self,
        actor: &Actor,
        id: Uuid,
        version: i32,
        author: Author,
    ) -> Result<Artifact> {
        let artifact = self.get(actor, None, id).await?;
        let path = self.path(actor, &artifact, Some(version)).await?;
        let contents = self.receive_file(actor, &path).await?;
        self.save(actor, Target::Existing(id), contents, author)
            .await
    }

    pub async fn rename(&self, actor: &Actor, id: Uuid, name: &str) -> Result<Artifact> {
        let name = check_name(name)?;
        let mut tx = begin(&self.0.pool, actor).await?;
        let renamed = store::rename(&mut tx, owner(actor), id, &name, &media_type(&name)).await?;
        tx.commit().await.map_err(DbError::from)?;
        renamed.ok_or(FileError::NotFound("artifact"))
    }

    /// Deletes an artifact with all its versions.
    pub async fn delete(&self, actor: &Actor, id: Uuid) -> Result<()> {
        let artifact = self.get(actor, None, id).await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        // A version being saved right now would otherwise leave its file.
        lock(&mut tx, &format!("artifacts {}", artifact.user_id)).await?;
        store::delete(&mut tx, owner(actor), id).await?;
        tx.commit().await.map_err(DbError::from)?;
        if let Err(error) = tokio::fs::remove_dir_all(self.folder_of(&artifact)).await {
            tracing_failure(&error);
        }
        Ok(())
    }

    /// Bytes used, and the most a user may use.
    pub async fn usage(&self, actor: &Actor) -> Result<(u64, u64)> {
        let limit = self.megabytes(keys::STORAGE_LIMIT).await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        let used = store::bytes_used(&mut tx, owner(actor)).await?;
        Ok((used as u64, limit << 20))
    }

    /// Removes the files of a user who was deleted.
    pub async fn forget_user(&self, user_id: Uuid) {
        let _ = tokio::fs::remove_dir_all(self.user_folder(user_id)).await;
    }
}

fn tracing_failure(error: &io::Error) {
    if error.kind() != io::ErrorKind::NotFound {
        tracing::warn!(%error, "could not remove a deleted artifact's files");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_be_paths_or_misleading() {
        for good in ["report.docx", " a b.txt ", "Résumé (2).pdf"] {
            assert_eq!(check_name(good).unwrap(), good.trim());
        }
        let long = "x".repeat(201);
        for bad in [
            "",
            " ",
            ".",
            "..",
            ".ssh",
            "a/b",
            "a\\b",
            "a\nb",
            "a\0",
            "\u{202e}txt.exe",
            &long,
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(media_type("a.html"), "text/html");
        assert_eq!(media_type("a"), "application/octet-stream");
    }
}
