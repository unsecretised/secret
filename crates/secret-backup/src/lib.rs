//! Backups: one file with the database, the files, and the master key.
//!
//! The file is an ordinary tar with two parts. `key.age` is a private key,
//! encrypted with the owner's passphrase. `backup.tar.gz.age` is everything
//! else, encrypted for that key. The server only has the public half, so it
//! can make backups by itself but not read any. Both parts can be opened with
//! the `age` program, without Secret.
//!
//! Everything here blocks.

mod files;
mod postgres;

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use age::secrecy::{ExposeSecret, SecretString};
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub use postgres::restore as restore_database;

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("{0}")]
    Refused(String),
    #[error("this is not a backup of Secret, or it is damaged: {0}")]
    Damaged(String),
    #[error("the passphrase is not right")]
    Passphrase,
    #[error("{0}: {1}")]
    File(PathBuf, io::Error),
    #[error("{0}")]
    Io(#[from] io::Error),
}

pub type Result<T> = std::result::Result<T, BackupError>;

/// Version of what is inside.
const FORMAT: u32 = 1;
const KEY: &str = "key.age";
const REST: &str = "backup.tar.gz.age";
/// Before the name of one that is being made.
const PART: &str = ".part-";
const EXTENSION: &str = "secret-backup";
pub const SHORTEST_PASSPHRASE: usize = 12;

/// In the folder a backup is unpacked to.
pub const DATABASE: &str = "database.dump";
pub const DATA: &str = "data";
const MASTER_KEY: &str = "master.key";
const ABOUT: &str = "about.json";

/// What new backups are encrypted with. Of the private half it has only what
/// the passphrase opens.
#[derive(Clone, Serialize, Deserialize)]
pub struct BackupKey {
    public: String,
    private: String,
}

impl BackupKey {
    pub fn new(passphrase: &str) -> Result<BackupKey> {
        if passphrase.chars().count() < SHORTEST_PASSPHRASE {
            let text =
                format!("the passphrase must have at least {SHORTEST_PASSPHRASE} characters");
            return Err(BackupError::Refused(text));
        }
        let key = age::pq::Identity::generate();
        let lock = age::scrypt::Recipient::new(SecretString::from(passphrase.to_owned()));
        let private = age::encrypt(&lock, key.to_string().expose_secret().as_bytes());
        Ok(BackupKey {
            public: key.to_public().to_string(),
            private: BASE64_STANDARD.encode(private.map_err(io::Error::other)?),
        })
    }
}

fn unlock(private: &[u8], passphrase: &str) -> Result<age::pq::Identity> {
    let mut lock = age::scrypt::Identity::new(SecretString::from(passphrase.to_owned()));
    // Backups may come from a faster computer.
    lock.set_max_work_factor(24);
    let text = match age::decrypt(&lock, private) {
        Ok(text) => Zeroizing::new(text),
        Err(age::DecryptError::DecryptionFailed | age::DecryptError::NoMatchingKeys) => {
            return Err(BackupError::Passphrase);
        }
        Err(error) => return Err(BackupError::Damaged(error.to_string())),
    };
    let text = std::str::from_utf8(&text).ok();
    let key = text.and_then(|t| t.parse().ok());
    key.ok_or_else(|| BackupError::Damaged("its key cannot be read".into()))
}

/// What goes into a backup.
pub struct Source<'a> {
    /// As the owner of the tables, who sees every row.
    pub database_url: &'a str,
    pub data: &'a Path,
    pub master_key: Option<Zeroizing<String>>,
    pub version: &'a str,
}

/// What a backup says about itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct About {
    format: u32,
    /// Of Secret.
    pub version: String,
    pub made_at: String,
}

#[derive(Debug)]
pub struct Made {
    pub path: PathBuf,
    pub bytes: u64,
    /// Files that could not be read, and why.
    pub skipped: Vec<String>,
}

/// Makes a folder that only its owner can look into. The folder it is in must
/// be there: otherwise a drive that is not connected would be mistaken for an
/// empty folder on this one.
pub fn make_folder(path: &Path) -> Result<()> {
    let result = fs::DirBuilder::new().mode(0o700).create(path);
    match result {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(e) => Err(BackupError::File(path.into(), e)),
        Ok(()) => Ok(()),
    }
}

/// Deleted when dropped, unless it is no longer there.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn create_private(path: &Path) -> Result<File> {
    let wrong = |e| BackupError::File(path.into(), e);
    let options = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    let file = options.map_err(wrong)?;
    // For `remove_abandoned`, until it is closed.
    file.lock().map_err(wrong)?;
    Ok(file)
}

/// Removes files that a crash left behind. Those in use are locked.
fn remove_abandoned(folder: &Path, start: &str) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(start)
            && let Ok(file) = File::open(entry.path())
            && file.try_lock().is_ok()
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn stamp() -> String {
    jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S").to_string()
}

fn header(size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o600);
    header.set_mtime(jiff::Timestamp::now().as_second().unsigned_abs());
    header.set_size(size);
    header
}

/// Makes a backup in `folder`. Nothing is left there if it fails.
pub fn create(source: &Source, key: &BackupKey, folder: &Path) -> Result<Made> {
    make_folder(folder)?;
    let name = format!("secret-{}.{EXTENSION}", stamp());
    remove_abandoned(folder, PART);
    let part = Temporary(folder.join(format!("{PART}{name}")));
    let mut out = create_private(&part.0)?;

    let private = BASE64_STANDARD
        .decode(&key.private)
        .map_err(io::Error::other)?;
    let public: age::pq::Recipient = key.public.parse().map_err(|_| {
        BackupError::Refused("the backup key cannot be read; run `secret backup setup`".into())
    })?;
    let mut outer = tar::Builder::new(&mut out);
    outer.append_data(&mut header(private.len() as u64), KEY, private.as_slice())?;
    // How long the rest is becomes known at the end, and is then filled in.
    outer.append_data(&mut header(0), REST, io::empty())?;
    outer.get_mut().flush()?;
    drop(outer);
    // Without the two empty blocks that end a tar.
    let start = 512 + (private.len() as u64).next_multiple_of(512) + 512;
    out.set_len(start)?;
    out.seek(SeekFrom::Start(start))?;

    let encryptor = age::Encryptor::with_recipients(std::iter::once(&public as _));
    let encrypted = encryptor
        .map_err(io::Error::other)?
        .wrap_output(io::BufWriter::new(&mut out))?;
    let mut inner = tar::Builder::new(GzEncoder::new(encrypted, Compression::fast()));
    let skipped = fill(source, folder, &mut inner)?;
    inner
        .into_inner()?
        .finish()?
        .finish()?
        .into_inner()
        .map_err(|e| e.into_error())?;

    let size = out.stream_position()? - start;
    let padding = size.next_multiple_of(512) - size;
    out.write_all(&vec![0; padding as usize + 1024])?;
    let mut real = header(size);
    real.set_path(REST)?;
    real.set_cksum();
    out.seek(SeekFrom::Start(start - 512))?;
    out.write_all(real.as_bytes())?;
    out.sync_all()?;
    let bytes = out.metadata()?.len();
    let path = folder.join(name);
    if path.exists() {
        return Err(BackupError::Refused(
            "another backup was made in the same second".into(),
        ));
    }
    fs::rename(&part.0, &path)?;
    File::open(folder)?.sync_all()?;
    Ok(Made {
        path,
        bytes,
        skipped,
    })
}

fn fill(source: &Source, folder: &Path, out: &mut tar::Builder<impl Write>) -> Result<Vec<String>> {
    let about = About {
        format: FORMAT,
        version: source.version.into(),
        made_at: jiff::Timestamp::now().to_string(),
    };
    let mut add = |name: &str, bytes: &[u8]| -> io::Result<()> {
        out.append_data(&mut header(bytes.len() as u64), name, bytes)
    };
    add(
        ABOUT,
        &serde_json::to_vec(&about).map_err(io::Error::other)?,
    )?;
    if let Some(key) = &source.master_key {
        add(MASTER_KEY, key.as_bytes())?;
    }
    // Files first, then the database, then the files that are new. So each
    // file that the database knows of is there, though both are in use.
    let mut files = files::Files::new(source.data, folder);
    files.add_new(out)?;
    remove_abandoned(source.data, &format!(".{DATABASE}-"));
    let dump = Temporary(source.data.join(format!(".{DATABASE}-{}", stamp())));
    let _locked = create_private(&dump.0)?;
    postgres::dump(source.database_url, &dump.0)?;
    let mut file = File::open(&dump.0)?;
    let size = file.metadata()?.len();
    out.append_data(&mut header(size), DATABASE, &mut file)?;
    files.add_new(out)?;
    Ok(files.skipped)
}

/// Backups in a folder, newest first.
pub fn list(folder: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(BackupError::File(folder.into(), e)),
    };
    let mut all = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if made_at(&path).is_some() {
            all.push(path);
        }
    }
    // Their names have the time in them.
    all.sort_unstable_by(|a, b| b.cmp(a));
    Ok(all)
}

/// When a backup was made, from its name. `None` for any other file.
pub fn made_at(path: &Path) -> Option<jiff::Timestamp> {
    let name = path.file_name()?.to_str()?;
    let time = name
        .strip_prefix("secret-")?
        .strip_suffix(EXTENSION)?
        .strip_suffix('.')?;
    let time = jiff::civil::DateTime::strptime("%Y%m%d-%H%M%S", time).ok()?;
    jiff::tz::TimeZone::UTC.to_timestamp(time).ok()
}

/// Deletes all but the newest `keep`.
pub fn delete_old(folder: &Path, keep: usize) -> Result<usize> {
    let all = list(folder)?;
    let old = all.get(keep.max(1)..).unwrap_or_default();
    for path in old {
        fs::remove_file(path).map_err(|e| BackupError::File(path.clone(), e))?;
    }
    Ok(old.len())
}

/// Unpacks a backup into a new folder. Once this returns, all of it has been
/// read and is as it was written. The folder is removed if it fails.
pub fn unpack(backup: &Path, passphrase: &str, into: &Path) -> Result<About> {
    fs::DirBuilder::new()
        .mode(0o700)
        .create(into)
        .map_err(|e| BackupError::File(into.into(), e))?;
    let done = unpack_into(backup, passphrase, into);
    if done.is_err() {
        let _ = fs::remove_dir_all(into);
    }
    done
}

fn unpack_into(backup: &Path, passphrase: &str, into: &Path) -> Result<About> {
    let damaged = |e: io::Error| BackupError::Damaged(e.to_string());
    let file = File::open(backup).map_err(|e| BackupError::File(backup.into(), e))?;
    let mut outer = tar::Archive::new(io::BufReader::new(file));
    let mut parts = outer.entries().map_err(damaged)?;
    let mut next = |name: &str| {
        let part = parts.next().transpose().map_err(damaged)?;
        let part = part.filter(|p| p.path_bytes().as_ref() == name.as_bytes());
        part.ok_or_else(|| BackupError::Damaged(format!("{name} is missing")))
    };
    let mut private = Vec::new();
    next(KEY)?
        .take(1 << 20)
        .read_to_end(&mut private)
        .map_err(damaged)?;
    let key = unlock(&private, passphrase)?;
    let decryptor = age::Decryptor::new_buffered(io::BufReader::new(next(REST)?));
    let decryptor = decryptor.map_err(|e| BackupError::Damaged(e.to_string()))?;
    let plain = decryptor.decrypt(std::iter::once(&key as _));
    let plain = plain.map_err(|e| BackupError::Damaged(e.to_string()))?;
    let mut plain = GzDecoder::new(plain);
    tar::Archive::new(&mut plain)
        .unpack(into)
        .map_err(damaged)?;
    // To the very end, where a cut-off file would show.
    io::copy(&mut plain, &mut io::sink()).map_err(damaged)?;
    io::copy(&mut plain.into_inner(), &mut io::sink()).map_err(damaged)?;

    let about = fs::read(into.join(ABOUT)).map_err(damaged)?;
    let about: About =
        serde_json::from_slice(&about).map_err(|e| BackupError::Damaged(e.to_string()))?;
    if about.format > FORMAT {
        let text = format!(
            "this backup is from a newer Secret, {}; update first",
            about.version
        );
        return Err(BackupError::Refused(text));
    }
    if !into.join(DATABASE).is_file() {
        return Err(BackupError::Damaged("the database is missing".into()));
    }
    // Missing if there were no files.
    make_folder(&into.join(DATA))?;
    Ok(about)
}

/// The master key of an unpacked backup, which is then no longer there.
pub fn take_master_key(folder: &Path) -> Result<Option<Zeroizing<String>>> {
    let path = folder.join(MASTER_KEY);
    match fs::read_to_string(&path) {
        Ok(key) => {
            fs::remove_file(path)?;
            Ok(Some(Zeroizing::new(key)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> BackupKey {
        BackupKey::new("correct horse battery").unwrap()
    }

    #[test]
    fn the_key_needs_its_passphrase() {
        assert!(BackupKey::new("short").is_err());
        let key = key();
        let private = BASE64_STANDARD.decode(&key.private).unwrap();
        let opened = unlock(&private, "correct horse battery").unwrap();
        assert_eq!(opened.to_public().to_string(), key.public);
        assert!(matches!(
            unlock(&private, "wrong horse battery"),
            Err(BackupError::Passphrase)
        ));
        assert!(matches!(
            unlock(b"nonsense", "x"),
            Err(BackupError::Damaged(_))
        ));
    }

    #[test]
    fn a_drive_that_is_not_there_is_not_made_up() {
        let folder = tempfile::tempdir().unwrap();
        assert!(make_folder(&folder.path().join("Drive/Backups")).is_err());
        make_folder(&folder.path().join("Backups")).unwrap();
        make_folder(&folder.path().join("Backups")).unwrap();
    }

    #[test]
    fn only_old_backups_are_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        let day = |d: u32| path(&format!("secret-202612{d:02}-080000.secret-backup"));
        for d in 1..=4 {
            fs::write(day(d), "").unwrap();
        }
        let others = [
            "secret-notes.secret-backup",
            "secret-20261201-080000.txt",
            ".part-secret-20261201-080000.secret-backup",
        ];
        for other in others {
            fs::write(path(other), "").unwrap();
        }
        assert_eq!(delete_old(folder.path(), 2).unwrap(), 2);
        assert_eq!(list(folder.path()).unwrap(), [day(4), day(3)]);
        assert!(others.iter().all(|o| path(o).exists()));
        assert_eq!(
            made_at(&day(3)).unwrap().to_string(),
            "2026-12-03T08:00:00Z"
        );
        assert_eq!(
            delete_old(folder.path(), 0).unwrap(),
            1,
            "never all of them"
        );
    }
}
