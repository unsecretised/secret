//! The files, which may be in use while they are read.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::DATA;

pub struct Files {
    root: PathBuf,
    /// Where backups go, in case that is inside.
    backups: Option<PathBuf>,
    done: HashSet<PathBuf>,
    pub skipped: Vec<String>,
}

/// Half-finished files, and what can be made again.
fn is_left_out(path: &Path) -> bool {
    let parts: Vec<&str> = path.iter().filter_map(|p| p.to_str()).collect();
    match parts.as_slice() {
        [name] => name.starts_with(".database.dump-"),
        ["artifacts", _, name] => name.starts_with("new-"),
        // Python packages, which are installed again when needed.
        ["users", _, name] => ["python", "tangled.new"].contains(name),
        _ => false,
    }
}

/// Gives exactly as many bytes as were promised, even if the file has changed.
struct Exactly<R>(R, u64);

impl<R: Read> Read for Exactly<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let most = buffer
            .len()
            .min(usize::try_from(self.1).unwrap_or(usize::MAX));
        let buffer = &mut buffer[..most];
        let mut count = self.0.read(buffer)?;
        if count == 0 {
            buffer.fill(0);
            count = most;
        }
        self.1 -= count as u64;
        Ok(count)
    }
}

impl Files {
    pub fn new(root: &Path, backups: &Path) -> Files {
        Files {
            root: root.into(),
            backups: backups.canonicalize().ok(),
            done: HashSet::new(),
            skipped: Vec::new(),
        }
    }

    /// Adds what was not there the last time.
    pub fn add_new(&mut self, out: &mut tar::Builder<impl Write>) -> io::Result<()> {
        let mut folders = vec![PathBuf::new()];
        while let Some(folder) = folders.pop() {
            let entries = match fs::read_dir(self.root.join(&folder)) {
                Ok(entries) => entries,
                Err(error) => {
                    self.skip(&folder, &error);
                    continue;
                }
            };
            for entry in entries {
                let path = folder.join(entry?.file_name());
                if is_left_out(&path) {
                    continue;
                }
                let full = self.root.join(&path);
                let meta = match fs::symlink_metadata(&full) {
                    Ok(meta) => meta,
                    Err(error) => {
                        self.skip(&path, &error);
                        continue;
                    }
                };
                if meta.is_dir() {
                    if self.backups.is_none() || full.canonicalize().ok() != self.backups {
                        folders.push(path.clone());
                    } else {
                        continue;
                    }
                }
                if self.done.insert(path.clone()) {
                    self.add(out, &path, &full, &meta)?;
                }
            }
        }
        Ok(())
    }

    fn add(
        &mut self,
        out: &mut tar::Builder<impl Write>,
        path: &Path,
        full: &Path,
        meta: &fs::Metadata,
    ) -> io::Result<()> {
        let name = Path::new(DATA).join(path);
        let mut header = tar::Header::new_gnu();
        header.set_mode(meta.permissions().mode() & 0o777);
        header.set_mtime(meta.mtime().max(0).unsigned_abs());
        header.set_size(0);
        if meta.is_dir() {
            header.set_entry_type(tar::EntryType::Directory);
            out.append_data(&mut header, name, io::empty())
        } else if meta.is_symlink() {
            header.set_entry_type(tar::EntryType::Symlink);
            match fs::read_link(full) {
                Ok(target) => out.append_link(&mut header, name, target),
                Err(error) => {
                    self.skip(path, &error);
                    Ok(())
                }
            }
        } else if meta.is_file() {
            let opened = File::open(full).and_then(|f| Ok((f.metadata()?.len(), f)));
            match opened {
                Ok((size, file)) => {
                    header.set_size(size);
                    out.append_data(&mut header, name, Exactly(file, size))
                }
                Err(error) => {
                    self.skip(path, &error);
                    Ok(())
                }
            }
        } else {
            // Sockets and pipes mean nothing later.
            Ok(())
        }
    }

    fn skip(&mut self, path: &Path, error: &io::Error) {
        // Deleted in the meantime.
        if error.kind() != io::ErrorKind::NotFound {
            self.skipped.push(format!("{}: {error}", path.display()));
        }
    }
}
