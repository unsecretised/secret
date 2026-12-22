//! PDF files. Their text can be read but not changed, since it has no
//! paragraphs to change. Pages can be.

use std::collections::BTreeMap;

use lopdf::{Dictionary, Document, Object, ObjectId};

use super::{Problem, Result, problem};

fn unreadable(_: impl std::fmt::Debug) -> Problem {
    problem("the PDF is damaged, or protected with a password")
}

/// The text of each page.
pub fn read(bytes: &[u8]) -> Result<Vec<(String, String)>> {
    let pages = pdf_extract::extract_text_from_mem_by_pages(bytes).map_err(unreadable)?;
    let number = |(i, text): (usize, String)| ((i + 1).to_string(), text);
    Ok(pages.into_iter().enumerate().map(number).collect())
}

fn load(bytes: &[u8]) -> Result<Document> {
    let document = Document::load_mem(bytes).map_err(unreadable)?;
    if document.is_encrypted() {
        return Err(unreadable(()));
    }
    Ok(document)
}

/// What a page may take from the groups it is in.
const INHERITED: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

fn inherited(document: &Document, page: ObjectId, key: &[u8]) -> Option<Object> {
    let mut at = page;
    // A loop is possible in a damaged file.
    for _ in 0..64 {
        let node = document.get_dictionary(at).ok()?;
        if let Ok(value) = node.get(key) {
            return Some(value.clone());
        }
        at = node.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

/// Changes to pages, in this order.
#[derive(Default)]
pub struct Pages<'a> {
    /// Other PDFs whose pages are added at the end.
    pub append: Vec<&'a [u8]>,
    /// The pages to keep, in their new order, counted from 1.
    pub keep: Option<Vec<u32>>,
    /// Quarter turns clockwise, in degrees, by the new page number.
    pub rotate: BTreeMap<u32, i64>,
}

pub fn change(bytes: &[u8], change: &Pages) -> Result<Vec<u8>> {
    let mut document = load(bytes)?;
    let mut pages: Vec<ObjectId> = document.get_pages().into_values().collect();
    flatten(&mut document, &pages)?;
    for other in &change.append {
        let mut other = load(other)?;
        other.renumber_objects_with(document.max_id + 1);
        let added: Vec<ObjectId> = other.get_pages().into_values().collect();
        flatten(&mut other, &added)?;
        document.max_id = other.max_id;
        document.objects.extend(other.objects);
        pages.extend(added);
    }
    if let Some(keep) = &change.keep {
        let mut kept = Vec::new();
        for &number in keep {
            let page = (number as usize).checked_sub(1).and_then(|i| pages.get(i));
            let Some(page) = page else {
                let count = pages.len();
                return Err(problem(format!(
                    "there is no page {number}; there are {count}"
                )));
            };
            if kept.contains(page) {
                return Err(problem(format!("page {number} is listed twice")));
            }
            kept.push(*page);
        }
        if kept.is_empty() {
            return Err(problem("a PDF needs at least one page"));
        }
        pages = kept;
    }
    for (&number, &degrees) in &change.rotate {
        let page = (number as usize).checked_sub(1).and_then(|i| pages.get(i));
        let page = *page.ok_or_else(|| problem(format!("there is no page {number}")))?;
        if degrees % 90 != 0 {
            return Err(problem("pages turn by 90, 180, or 270 degrees"));
        }
        let page = document.get_dictionary_mut(page).map_err(unreadable)?;
        let before = page.get(b"Rotate").and_then(Object::as_i64).unwrap_or(0);
        page.set("Rotate", (before + degrees).rem_euclid(360));
    }

    // One flat group with the pages in order. The old groups are dropped.
    let mut group = Dictionary::new();
    group.set("Type", Object::Name(b"Pages".to_vec()));
    group.set("Count", pages.len() as i64);
    let kids = pages.iter().map(|p| Object::Reference(*p)).collect();
    group.set("Kids", Object::Array(kids));
    let group = document.add_object(group);
    for page in &pages {
        let page = document.get_dictionary_mut(*page).map_err(unreadable)?;
        page.set("Parent", group);
    }
    let catalog = document.catalog_mut().map_err(unreadable)?;
    catalog.set("Pages", group);
    document.prune_objects();
    document.compress();
    let mut out = Vec::new();
    document.save_to(&mut out).map_err(unreadable)?;
    Ok(out)
}

/// Gives each page its own copy of what it inherits.
fn flatten(document: &mut Document, pages: &[ObjectId]) -> Result<()> {
    for &page in pages {
        for key in INHERITED {
            if let Some(value) = inherited(document, page, key) {
                let page = document.get_dictionary_mut(page).map_err(unreadable)?;
                page.set(key, value);
            }
        }
    }
    Ok(())
}
