//! Zip archives, and the Office documents that are made of them.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::xml::{self, Element};
use super::{Problem, Result, problem};

/// The most that one part may unpack to. A small archive can hold a huge one.
const MAX_PART: u64 = 64 << 20;
/// The most unpacked from one archive in all.
const MAX_TOTAL: u64 = 512 << 20;
const MAX_ENTRIES: usize = 20_000;

pub struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    changed: BTreeMap<String, Option<Vec<u8>>>,
    unpacked: u64,
}

fn unreadable(_: impl std::fmt::Debug) -> Problem {
    problem("the file is damaged, or protected with a password")
}

impl<'a> Package<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Package<'a>> {
        let archive = ZipArchive::new(Cursor::new(bytes)).map_err(unreadable)?;
        if archive.len() > MAX_ENTRIES {
            return Err(problem("the archive has too many files"));
        }
        Ok(Package {
            archive,
            changed: BTreeMap::new(),
            unpacked: 0,
        })
    }

    pub fn names(&self) -> Vec<String> {
        let names = self.archive.file_names().filter_map(|n| n.ok());
        names.map(|n| n.into_owned()).collect()
    }

    pub fn has(&self, name: &str) -> bool {
        self.archive.index_for_name(name).is_some()
    }

    /// Each file's name and claimed size.
    pub fn list(&mut self) -> Result<Vec<(String, u64)>> {
        let mut list = Vec::new();
        for i in 0..self.archive.len() {
            let file = self.archive.by_index_raw(i).map_err(unreadable)?;
            if file.is_file() {
                let name = file.name().map_err(unreadable)?.into_owned();
                list.push((name, file.size()));
            }
        }
        Ok(list)
    }

    pub fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        if let Some(Some(changed)) = self.changed.get(name) {
            return Ok(changed.clone());
        }
        let missing = |_| problem(format!("{name} is not in the file"));
        let file = self.archive.by_name(name).map_err(missing)?;
        let mut bytes = Vec::new();
        // The size it claims to have may be a lie, so count.
        let limit = MAX_PART.min(MAX_TOTAL - self.unpacked);
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(unreadable)?;
        if bytes.len() as u64 > limit {
            return Err(problem(format!("{name} is too large when unpacked")));
        }
        self.unpacked += bytes.len() as u64;
        Ok(bytes)
    }

    pub fn xml(&mut self, name: &str) -> Result<Element> {
        xml::parse(&self.read(name)?)
    }

    pub fn put_xml(&mut self, name: &str, root: &Element) {
        self.changed.insert(name.into(), Some(xml::write(root)));
    }

    pub fn remove(&mut self, name: &str) {
        self.changed.insert(name.into(), None);
    }

    /// The archive with the changes. Everything else is copied as it is.
    pub fn save(mut self) -> Result<Vec<u8>> {
        let mut out = ZipWriter::new(Cursor::new(Vec::new()));
        for i in 0..self.archive.len() {
            let file = self.archive.by_index_raw(i).map_err(unreadable)?;
            let name = file.name().map_err(unreadable)?.into_owned();
            match self.changed.get(&name) {
                None => out.raw_copy_file(file).map_err(unreadable)?,
                Some(None) => {}
                Some(Some(bytes)) => {
                    drop(file);
                    let options = SimpleFileOptions::default();
                    out.start_file(name, options).map_err(unreadable)?;
                    out.write_all(bytes).map_err(unreadable)?;
                }
            }
        }
        Ok(out.finish().map_err(unreadable)?.into_inner())
    }
}
