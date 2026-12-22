//! Reading and changing documents. Everything here takes and returns bytes,
//! and treats what it is given as hostile.

mod html;
mod office;
mod package;
mod pdf;
pub mod worker;
mod xml;

use std::collections::BTreeMap;
use std::io::Cursor;

use calamine::{Data, Reader};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use package::Package;

/// What is wrong with a document or a change, for the one who asked.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Problem(String);

type Result<T> = std::result::Result<T, Problem>;

fn problem(text: impl Into<String>) -> Problem {
    Problem(text.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Text,
    Word,
    Slides,
    Sheets,
    Pdf,
    Zip,
    /// Pictures, sound, and everything else without text.
    Other,
}

impl Kind {
    /// From the contents, since a name can say anything.
    pub fn of(bytes: &[u8]) -> Kind {
        if bytes.starts_with(b"%PDF-") {
            return Kind::Pdf;
        }
        if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
            let Ok(package) = Package::open(bytes) else {
                return Kind::Other;
            };
            return match () {
                _ if package.has("word/document.xml") => Kind::Word,
                _ if package.has("ppt/presentation.xml") => Kind::Slides,
                _ if package.has("xl/workbook.xml") => Kind::Sheets,
                _ => Kind::Zip,
            };
        }
        match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => Kind::Text,
            _ => Kind::Other,
        }
    }
}

/// A document's text in sections: pages, slides, sheets, or just one.
#[derive(Debug, Serialize, Deserialize)]
pub struct Content {
    pub kind: Kind,
    /// Titles and texts. The title of a page or slide is its number.
    pub sections: Vec<(String, String)>,
}

pub fn read(bytes: &[u8]) -> Result<Content> {
    let kind = Kind::of(bytes);
    let sections = match kind {
        Kind::Text => {
            let text = String::from_utf8_lossy(bytes).into_owned();
            vec![(String::new(), text)]
        }
        Kind::Word => office::read_word(&mut Package::open(bytes)?)?,
        Kind::Slides => office::read_slides(&mut Package::open(bytes)?)?,
        Kind::Sheets => read_sheets(bytes)?,
        Kind::Pdf => pdf::read(bytes)?,
        Kind::Zip => {
            let list = Package::open(bytes)?.list()?;
            let lines = list
                .iter()
                .map(|(name, size)| format!("{name} ({size} bytes)\n"));
            vec![(String::new(), lines.collect())]
        }
        Kind::Other => {
            let message = "this kind of file has no text that can be read here";
            return Err(problem(message));
        }
    };
    Ok(Content { kind, sections })
}

fn read_sheets(bytes: &[u8]) -> Result<Vec<(String, String)>> {
    // Refuses parts that unpack to too much, which the reader would not.
    let mut package = Package::open(bytes)?;
    for name in package.names() {
        if name.ends_with(".xml") {
            package.read(&name)?;
        }
    }
    let damaged = |_| problem("the workbook is damaged, or protected with a password");
    let mut book = calamine::Xlsx::new(Cursor::new(bytes)).map_err(damaged)?;
    let mut sections = Vec::new();
    for name in book.sheet_names() {
        let mut text = String::new();
        // Charts are listed as sheets too, but have no cells.
        if let Ok(cells) = book.worksheet_range(&name) {
            let formulas = book.worksheet_formula(&name).unwrap_or_default();
            let (top, left) = cells.start().unwrap_or_default();
            for (r, row) in cells.rows().enumerate() {
                let row = row.iter().enumerate().filter_map(|(c, value)| {
                    let at = (top + r as u32, left + c as u32);
                    let formula = formulas.get_value(at).filter(|f| !f.is_empty());
                    let value = match value {
                        Data::Empty if formula.is_none() => return None,
                        Data::DateTime(d) if d.is_datetime() => {
                            let (year, month, day, hour, minute, second, _) = d.to_ymd_hms_milli();
                            format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
                        }
                        value => value.to_string().replace('\n', "\\n"),
                    };
                    let formula = formula.map(|f| format!(" [={f}]")).unwrap_or_default();
                    Some(format!("{}={value}{formula}", cell_name(at)))
                });
                let row: Vec<String> = row.collect();
                if !row.is_empty() {
                    text.push_str(&row.join(" | "));
                    text.push('\n');
                }
            }
        }
        sections.push((name, text));
    }
    Ok(sections)
}

/// `B12`, from a row and column that count from 0.
fn cell_name((row, column): (u32, u32)) -> String {
    let mut letters = Vec::new();
    let mut n = column + 1;
    while n > 0 {
        letters.push(b'A' + ((n - 1) % 26) as u8);
        n = (n - 1) / 26;
    }
    letters.reverse();
    format!("{}{}", String::from_utf8_lossy(&letters), row + 1)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Paragraph {
    pub text: String,
    /// The id of one of the document's styles, such as `Heading1`.
    pub style: Option<String>,
}

/// One change to a document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Edit {
    /// In text, Word, PowerPoint, and Excel files.
    Replace {
        find: String,
        with: String,
        /// Every occurrence. Otherwise there must be exactly one.
        #[serde(default)]
        all: bool,
    },
    /// At the end of a text or Word file.
    Append { paragraphs: Vec<Paragraph> },
    /// In an Excel file.
    SetCells {
        sheet: Option<String>,
        cells: BTreeMap<String, Value>,
    },
    /// The pages of a PDF to keep, in their new order.
    KeepPages { pages: Vec<u32> },
    /// In a PDF.
    RotatePages { pages: Vec<u32>, degrees: i64 },
}

/// Makes all changes, or none if one of them is not possible.
pub fn edit(bytes: &[u8], edits: &[Edit]) -> Result<Vec<u8>> {
    let kind = Kind::of(bytes);
    let mut now = bytes.to_vec();
    for (i, edit) in edits.iter().enumerate() {
        now = edit_once(kind, &now, edit).map_err(|e| match edits.len() {
            1 => e,
            _ => problem(format!("change {}: {e}", i + 1)),
        })?;
    }
    Ok(now)
}

fn edit_once(kind: Kind, bytes: &[u8], edit: &Edit) -> Result<Vec<u8>> {
    match (kind, edit) {
        (_, Edit::Replace { find, .. }) if find.is_empty() => {
            Err(problem("the text to find is empty"))
        }
        (Kind::Text, Edit::Replace { find, with, all }) => {
            let text = String::from_utf8_lossy(bytes);
            check_count(text.matches(find.as_str()).count(), *all)?;
            Ok(text.replace(find.as_str(), with).into_bytes())
        }
        (Kind::Text, Edit::Append { paragraphs }) => {
            let mut text = String::from_utf8_lossy(bytes).into_owned();
            for p in paragraphs {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&p.text);
                text.push('\n');
            }
            Ok(text.into_bytes())
        }
        (Kind::Word | Kind::Slides | Kind::Sheets, Edit::Replace { find, with, all }) => {
            let replace = match kind {
                Kind::Word => office::replace_word,
                Kind::Slides => office::replace_slides,
                _ => office::replace_cells,
            };
            let mut package = Package::open(bytes)?;
            check_count(replace(&mut package, find, with, true)?, *all)?;
            package.save()
        }
        (Kind::Word, Edit::Append { paragraphs }) => {
            let mut package = Package::open(bytes)?;
            office::append_word(&mut package, paragraphs)?;
            package.save()
        }
        (Kind::Sheets, Edit::SetCells { sheet, cells }) => {
            let mut package = Package::open(bytes)?;
            office::set_cells(&mut package, sheet.as_deref(), cells.iter())?;
            package.save()
        }
        (Kind::Pdf, Edit::KeepPages { pages }) => {
            let keep = Some(pages.clone());
            let change = pdf::Pages {
                keep,
                ..Default::default()
            };
            pdf::change(bytes, &change)
        }
        (Kind::Pdf, Edit::RotatePages { pages, degrees }) => {
            let rotate = pages.iter().map(|p| (*p, *degrees)).collect();
            let change = pdf::Pages {
                rotate,
                ..Default::default()
            };
            pdf::change(bytes, &change)
        }
        (Kind::Pdf, Edit::Replace { .. }) => Err(problem(
            "text in a PDF cannot be replaced; make a new file instead",
        )),
        _ => Err(problem("this change does not work for this kind of file")),
    }
}

fn check_count(count: usize, all: bool) -> Result<()> {
    match count {
        0 => Err(problem(
            "the text to find is not in the file; it must match exactly and be within one paragraph",
        )),
        1 => Ok(()),
        _ if all => Ok(()),
        _ => Err(problem(format!(
            "the text to find is there {count} times; include more of what is around it, or replace all"
        ))),
    }
}

/// One PDF with the pages of all.
pub fn merge_pdfs(files: &[Vec<u8>]) -> Result<Vec<u8>> {
    let Some((first, rest)) = files.split_first() else {
        return Err(problem("there is nothing to merge"));
    };
    if files.iter().any(|f| Kind::of(f) != Kind::Pdf) {
        return Err(problem("only PDF files can be merged"));
    }
    let append = rest.iter().map(Vec::as_slice).collect();
    pdf::change(
        first,
        &pdf::Pages {
            append,
            ..Default::default()
        },
    )
}

/// Files from a zip archive. Names are without folders, so they cannot lead
/// anywhere, and sizes are counted while unpacking.
pub fn unpack(bytes: &[u8], wanted: Option<&[String]>) -> Result<Vec<(String, Vec<u8>)>> {
    if !matches!(
        Kind::of(bytes),
        Kind::Zip | Kind::Word | Kind::Slides | Kind::Sheets
    ) {
        return Err(problem("that is not a zip archive"));
    }
    let mut package = Package::open(bytes)?;
    let all: Vec<String> = package.list()?.into_iter().map(|(name, _)| name).collect();
    let names = match wanted {
        None => all,
        Some(wanted) => {
            if let Some(missing) = wanted.iter().find(|w| !all.contains(w)) {
                return Err(problem(format!("{missing} is not in the archive")));
            }
            wanted.to_vec()
        }
    };
    let mut files = Vec::new();
    for name in names {
        let short = name.rsplit(['/', '\\']).next().unwrap_or_default();
        // What macOS adds to archives.
        if wanted.is_none() && (name.starts_with("__MACOSX/") || short == ".DS_Store") {
            continue;
        }
        let short = crate::check_name(short.trim_start_matches('.'))
            .map_err(|_| problem(format!("{name:?} has a name that cannot be used")))?;
        files.push((short, package.read(&name)?));
    }
    Ok(files)
}
