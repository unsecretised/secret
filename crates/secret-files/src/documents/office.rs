//! Word, PowerPoint, and Excel files. Edits touch only what they must, so
//! that formatting and unknown features stay as they are.

use serde_json::Value;

use super::package::Package;
use super::xml::{Element, Node};
use super::{Paragraph, Result, problem};

/// The parts of a Word document with text in them.
fn word_parts(package: &Package) -> Vec<String> {
    let is_text = |n: &String| {
        let Some(name) = n.strip_prefix("word/").and_then(|n| n.strip_suffix(".xml")) else {
            return false;
        };
        let kinds = ["header", "footer", "footnotes", "endnotes", "comments"];
        name == "document"
            || kinds.iter().any(|k| {
                let rest = name.strip_prefix(k);
                rest.is_some_and(|r| r.chars().all(|c| c.is_ascii_digit()))
            })
    };
    let mut parts: Vec<String> = package.names().into_iter().filter(is_text).collect();
    // The document itself comes first.
    parts.sort_by_key(|n| (n != "word/document.xml", n.clone()));
    parts
}

/// Targets of a part's relationships by id, as paths in the package.
fn relations(package: &mut Package, folder: &str, part: &str) -> Result<Vec<(String, String)>> {
    let root = package.xml(&format!("{folder}/_rels/{part}.rels"))?;
    let pairs = root.elements().filter_map(|r| {
        let target = r.get("Target")?;
        let path = match target.strip_prefix('/') {
            Some(absolute) => absolute.to_owned(),
            None => format!("{folder}/{target}"),
        };
        Some((r.get("Id")?, path))
    });
    Ok(pairs.collect())
}

/// Slides in the order they are shown.
fn slides(package: &mut Package) -> Result<Vec<String>> {
    let relations = relations(package, "ppt", "presentation.xml")?;
    let presentation = package.xml("ppt/presentation.xml")?;
    let ids = presentation.child("sldIdLst").into_iter();
    let ids = ids.flat_map(|list| list.elements()).filter_map(|slide| {
        let is_relation =
            |(name, _): &&(String, String)| name.contains(':') && name.ends_with(":id");
        let id = &slide.attributes.iter().find(is_relation)?.1;
        Some(relations.iter().find(|(r, _)| r == id)?.1.clone())
    });
    Ok(ids.collect())
}

/// The text of one paragraph. Paragraphs inside it, as in text boxes, follow
/// on their own lines.
fn paragraph_text(p: &Element, out: &mut String) {
    for e in p.elements() {
        match e.local() {
            "t" => out.push_str(&e.text()),
            "tab" => out.push('\t'),
            "br" | "cr" => out.push('\n'),
            // Kept for tracked changes and old versions of the same thing.
            "delText" | "Fallback" | "pPr" | "rPr" => {}
            "p" => {
                out.push('\n');
                paragraph_text(e, out);
            }
            _ => paragraph_text(e, out),
        }
    }
}

fn block_text(e: &Element, out: &mut String) {
    for child in e.elements() {
        match child.local() {
            "p" => {
                let style = child.child("pPr").and_then(|p| p.child("pStyle"));
                let style = style.and_then(|s| s.get("val")).unwrap_or_default();
                if let Some(level) = style.strip_prefix("Heading").and_then(|l| l.parse().ok()) {
                    let level: usize = level;
                    out.push_str(&"#".repeat(level.clamp(1, 6)));
                    out.push(' ');
                }
                paragraph_text(child, out);
                out.push('\n');
            }
            "tr" => {
                let cells = child.elements().filter(|c| c.local() == "tc").map(|c| {
                    let mut text = String::new();
                    block_text(c, &mut text);
                    text.trim().replace('\n', " / ")
                });
                let cells: Vec<String> = cells.collect();
                out.push_str(&format!("| {} |\n", cells.join(" | ")));
            }
            "Fallback" => {}
            _ => block_text(child, out),
        }
    }
}

/// Sections of a document with their titles.
pub fn read_word(package: &mut Package) -> Result<Vec<(String, String)>> {
    let mut sections = Vec::new();
    for part in word_parts(package) {
        let mut text = String::new();
        block_text(&package.xml(&part)?, &mut text);
        let title = part.trim_start_matches("word/").trim_end_matches(".xml");
        if !text.trim().is_empty() || title == "document" {
            sections.push((title.into(), text));
        }
    }
    Ok(sections)
}

pub fn read_slides(package: &mut Package) -> Result<Vec<(String, String)>> {
    let mut sections = Vec::new();
    for (i, part) in slides(package)?.into_iter().enumerate() {
        let mut text = String::new();
        block_text(&package.xml(&part)?, &mut text);
        // The speaker's notes are a part of their own.
        let (folder, name) = part.rsplit_once('/').unwrap_or(("", &part));
        let related = relations(package, folder, name).unwrap_or_default();
        for (_, target) in related {
            if let Some((_, notes)) = target.split_once("notesSlides/") {
                let mut said = String::new();
                block_text(
                    &package.xml(&format!("ppt/notesSlides/{notes}"))?,
                    &mut said,
                );
                text.push_str(&format!("Notes:\n{said}"));
            }
        }
        sections.push(((i + 1).to_string(), text));
    }
    Ok(sections)
}

/// All `t` elements of a paragraph, but not of paragraphs inside it.
fn texts<'a>(e: &'a mut Element, found: &mut Vec<&'a mut Element>) {
    for child in e.elements_mut() {
        match child.local() {
            "t" => found.push(child),
            "p" => {}
            _ => texts(child, found),
        }
    }
}

/// Replaces text in every paragraph, even if it is split into pieces with
/// their own formatting. The new text takes the formatting of the first.
fn replace_in(e: &mut Element, paragraph: &str, find: &str, with: &str, all: bool) -> usize {
    let mut count = 0;
    if e.local() == paragraph {
        let mut pieces = Vec::new();
        texts(e, &mut pieces);
        let whole: String = pieces.iter().map(|p| p.text()).collect();
        let mut matches: Vec<usize> = whole.match_indices(find).map(|(at, _)| at).collect();
        matches.truncate(if all { usize::MAX } else { 1 });
        if !matches.is_empty() {
            let mut from = 0;
            for piece in pieces {
                let text = piece.text();
                let to = from + text.len();
                let mut new = String::new();
                let mut at = from;
                for &m in matches
                    .iter()
                    .filter(|m| **m < to && **m + find.len() > from)
                {
                    new.push_str(&text[at - from..m.max(at) - from]);
                    if m >= from {
                        new.push_str(with);
                    }
                    at = (m + find.len()).min(to);
                }
                new.push_str(&text[at - from..]);
                if new != text {
                    piece.set_text(new);
                }
                from = to;
            }
            count += matches.len();
        }
    }
    for child in e.elements_mut() {
        if count > 0 && !all {
            break;
        }
        count += replace_in(child, paragraph, find, with, all);
    }
    count
}

/// Returns how many were replaced.
fn replace_parts(
    package: &mut Package,
    parts: Vec<String>,
    paragraph: &str,
    find: &str,
    with: &str,
    all: bool,
) -> Result<usize> {
    let mut count = 0;
    for part in parts {
        if count > 0 && !all {
            break;
        }
        let mut root = package.xml(&part)?;
        let here = replace_in(&mut root, paragraph, find, with, all);
        if here > 0 {
            package.put_xml(&part, &root);
        }
        count += here;
    }
    Ok(count)
}

pub fn replace_word(p: &mut Package, find: &str, with: &str, all: bool) -> Result<usize> {
    let parts = word_parts(p);
    replace_parts(p, parts, "p", find, with, all)
}

pub fn replace_slides(p: &mut Package, find: &str, with: &str, all: bool) -> Result<usize> {
    let mut parts = slides(p)?;
    let notes = p.names().into_iter();
    parts.extend(notes.filter(|n| n.starts_with("ppt/notesSlides/") && n.ends_with(".xml")));
    replace_parts(p, parts, "p", find, with, all)
}

/// Adds paragraphs at the end of a Word document.
pub fn append_word(package: &mut Package, new: &[Paragraph]) -> Result<()> {
    const DOCUMENT: &str = "word/document.xml";
    let styles = match package.has("word/styles.xml") {
        true => package.xml("word/styles.xml")?,
        false => Element::default(),
    };
    let known: Vec<String> = styles
        .elements()
        .filter(|s| s.local() == "style" && s.get("type").as_deref() == Some("paragraph"))
        .filter_map(|s| s.get("styleId"))
        .collect();
    let mut root = package.xml(DOCUMENT)?;
    let prefix = match root.name.rsplit_once(':') {
        Some((prefix, _)) => format!("{prefix}:"),
        None => String::new(),
    };
    let body = root
        .child_mut("body")
        .ok_or_else(|| problem("the document has no body"))?;
    let end = body
        .children
        .iter()
        .rposition(|n| matches!(n, Node::Element(e) if e.local() == "sectPr"));
    let end = end.unwrap_or(body.children.len());
    let mut made = Vec::new();
    for paragraph in new {
        let mut p = Element::new(format!("{prefix}p"));
        if let Some(style) = &paragraph.style {
            if !known.contains(style) {
                let known = known.join(", ");
                return Err(problem(format!(
                    "there is no style {style}; there are: {known}"
                )));
            }
            let style =
                Element::new(format!("{prefix}pStyle")).with(&format!("{prefix}val"), style);
            let look = Element::new(format!("{prefix}pPr")).containing(Node::Element(style));
            p.children.push(Node::Element(look));
        }
        let mut run = Element::new(format!("{prefix}r"));
        for (i, line) in paragraph.text.split('\n').enumerate() {
            if i > 0 {
                run.children
                    .push(Node::Element(Element::new(format!("{prefix}br"))));
            }
            let mut t = Element::new(format!("{prefix}t"));
            t.set_text(line.into());
            run.children.push(Node::Element(t));
        }
        p.children.push(Node::Element(run));
        made.push(Node::Element(p));
    }
    body.children.splice(end..end, made);
    package.put_xml(DOCUMENT, &root);
    Ok(())
}

const WORKBOOK: &str = "xl/workbook.xml";

/// Names and paths of a workbook's sheets.
fn sheets(package: &mut Package) -> Result<Vec<(String, String)>> {
    let relations = relations(package, "xl", "workbook.xml")?;
    let workbook = package.xml(WORKBOOK)?;
    let list = workbook.child("sheets").into_iter();
    let sheets = list.flat_map(|l| l.elements()).filter_map(|s| {
        let is_relation = |(name, _): &&(String, String)| name.ends_with(":id");
        let id = &s.attributes.iter().find(is_relation)?.1;
        let path = relations.iter().find(|(r, _)| r == id)?.1.clone();
        Some((s.get("name")?, path))
    });
    Ok(sheets.collect())
}

/// Replaces text in cells. Formulas are left alone.
pub fn replace_cells(p: &mut Package, find: &str, with: &str, all: bool) -> Result<usize> {
    let mut count = 0;
    if p.has("xl/sharedStrings.xml") {
        let parts = vec!["xl/sharedStrings.xml".to_owned()];
        count = replace_parts(p, parts, "si", find, with, all)?;
    }
    if count == 0 || all {
        let parts = sheets(p)?.into_iter().map(|(_, path)| path).collect();
        count += replace_parts(p, parts, "is", find, with, all)?;
    }
    Ok(count)
}

/// Row and column from 1, from a reference such as `B12`.
fn position(cell: &str) -> Option<(u32, u32)> {
    let split = cell.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = cell.split_at(split);
    if letters.is_empty() || letters.len() > 3 || digits.starts_with('0') {
        return None;
    }
    let mut column = 0;
    for c in letters.chars() {
        if !c.is_ascii_uppercase() {
            return None;
        }
        column = column * 26 + (c as u32 - 'A' as u32 + 1);
    }
    let row = digits.parse().ok()?;
    (column <= 16_384 && row <= 1_048_576).then_some((row, column))
}

/// The child with this position, made in the right place if it is missing.
fn place<'a>(
    parent: &'a mut Element,
    name: &str,
    wanted: u32,
    label: &str,
    number: impl Fn(&str) -> Option<u32>,
) -> &'a mut Element {
    // Without a label, an element follows the one before it.
    let mut last = 0;
    let mut at = parent.children.len();
    let mut found = false;
    for (i, node) in parent.children.iter().enumerate() {
        let Node::Element(e) = node else { continue };
        if e.local() != name {
            continue;
        }
        last = e.get("r").and_then(|r| number(&r)).unwrap_or(last + 1);
        if last >= wanted {
            (at, found) = (i, last == wanted);
            break;
        }
    }
    if !found {
        let prefix = parent.name.rsplit_once(':').map(|(p, _)| format!("{p}:"));
        let new = Element::new(format!("{}{name}", prefix.unwrap_or_default()));
        parent.children.insert(at, Node::Element(new));
    }
    let Node::Element(e) = &mut parent.children[at] else {
        unreachable!("an element was found or made there")
    };
    e.set("r", label);
    e
}

/// Sets cells of one sheet. Text that starts with `=` is a formula, and null
/// empties a cell. Formats stay.
pub fn set_cells<'v>(
    package: &mut Package,
    sheet: Option<&str>,
    cells: impl Iterator<Item = (&'v String, &'v Value)>,
) -> Result<()> {
    let all = sheets(package)?;
    let found = match sheet {
        None => all.first(),
        Some(name) => all.iter().find(|(n, _)| n == name),
    };
    let Some((_, path)) = found else {
        let names: Vec<&str> = all.iter().map(|(n, _)| n.as_str()).collect();
        let names = names.join(", ");
        return Err(problem(format!(
            "there is no such sheet; there are: {names}"
        )));
    };
    let mut root = package.xml(path)?;
    let prefix = root.name.rsplit_once(':').map(|(p, _)| format!("{p}:"));
    let prefix = prefix.unwrap_or_default();
    let data = root
        .child_mut("sheetData")
        .ok_or_else(|| problem("that sheet has no cells"))?;
    for (name, value) in cells {
        let name = name.to_uppercase();
        let Some((row, column)) = position(&name) else {
            return Err(problem(format!("{name} is not a cell, such as B12")));
        };
        let row = place(data, "row", row, &row.to_string(), |r| r.parse().ok());
        row.unset("spans"); // Only a hint, and maybe wrong now.
        let cell = place(row, "c", column, &name, |r| Some(position(r)?.1));
        if cell.child("f").is_some_and(|f| f.get("ref").is_some()) {
            return Err(problem(format!(
                "{name} holds a formula that other cells share; use Python with openpyxl for this"
            )));
        }
        cell.unset("t");
        cell.children.clear();
        let child = |local: &str, text: String| {
            let mut e = Element::new(format!("{prefix}{local}"));
            e.set_text(text);
            e
        };
        match value {
            Value::Null => {}
            Value::Bool(b) => {
                let v = child("v", u8::from(*b).to_string());
                cell.set("t", "b");
                cell.children.push(Node::Element(v));
            }
            Value::Number(n) => cell.children.push(Node::Element(child("v", n.to_string()))),
            Value::String(s) if s.starts_with('=') && s.len() > 1 => {
                cell.children.push(Node::Element(child("f", s[1..].into())));
            }
            Value::String(s) => {
                let text = child("t", s.clone());
                let inline = Element::new(format!("{prefix}is")).containing(Node::Element(text));
                cell.set("t", "inlineStr");
                cell.children.push(Node::Element(inline));
            }
            _ => {
                return Err(problem(format!(
                    "{name} must be text, a number, true, false, or null"
                )));
            }
        }
    }
    // Only a hint, and maybe wrong now.
    root.children
        .retain(|n| !matches!(n, Node::Element(e) if e.local() == "dimension"));
    package.put_xml(path, &root);
    recalculate(package)
}

/// Makes spreadsheet programs compute every formula when they open the file.
fn recalculate(package: &mut Package) -> Result<()> {
    let mut workbook = package.xml(WORKBOOK)?;
    if workbook.child("calcPr").is_none() {
        // The schema fixes the order, and this follows any of these.
        let before = [
            "sheets",
            "functionGroups",
            "externalReferences",
            "definedNames",
        ];
        let last = workbook
            .children
            .iter()
            .rposition(|n| matches!(n, Node::Element(e) if before.contains(&e.local())));
        let prefix = workbook.name.rsplit_once(':').map(|(p, _)| format!("{p}:"));
        let new = Element::new(format!("{}calcPr", prefix.unwrap_or_default()));
        let at = last.map_or(workbook.children.len(), |i| i + 1);
        workbook.children.insert(at, Node::Element(new));
    }
    let calc = workbook.child_mut("calcPr").expect("just made");
    calc.set("fullCalcOnLoad", "1");
    package.put_xml(WORKBOOK, &workbook);
    // The order of calculation, which names cells that may have changed. It
    // is rebuilt.
    const CHAIN: &str = "xl/calcChain.xml";
    if package.has(CHAIN) {
        package.remove(CHAIN);
        for (part, attribute) in [
            ("[Content_Types].xml", "PartName"),
            ("xl/_rels/workbook.xml.rels", "Target"),
        ] {
            let mut root = package.xml(part)?;
            root.children.retain(|n| {
                let chain = |e: &Element| {
                    let value = e.get(attribute);
                    value.is_some_and(|v| v.ends_with("calcChain.xml"))
                };
                !matches!(n, Node::Element(e) if chain(e))
            });
            package.put_xml(part, &root);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_have_positions() {
        for (cell, expected) in [
            ("A1", Some((1, 1))),
            ("AA10", Some((10, 27))),
            ("XFD1048576", Some((1_048_576, 16_384))),
            ("XFE1", None),
            ("A0", None),
            ("1", None),
            ("A", None),
            ("a1", None),
            ("A1:B2", None),
        ] {
            assert_eq!(position(cell), expected, "{cell}");
        }
    }

    #[test]
    fn replacing_keeps_the_formatting_of_split_text() {
        let xml = "<d><p><r><b/><t>Dear Mr. Sm</t></r><r><i/><t>ith &amp; </t></r><r><t>co, Smith</t></r></p></d>";
        let show = |find: &str, with: &str, all: bool| {
            let mut root = super::super::xml::parse(xml.as_bytes()).unwrap();
            let count = replace_in(&mut root, "p", find, with, all);
            let text = String::from_utf8(super::super::xml::write(&root)).unwrap();
            (count, text.split_once('\n').unwrap().1.to_owned())
        };
        let (count, text) = show("Smith", "Lee", true);
        assert_eq!(count, 2);
        assert_eq!(
            text,
            "<d><p><r><b/><t>Dear Mr. Lee</t></r><r><i/><t xml:space=\"preserve\"> &amp; </t></r><r><t>co, Lee</t></r></p></d>"
        );
        let (count, text) = show("Smith & co", "x<y", false);
        assert_eq!(count, 1);
        assert_eq!(
            text,
            "<d><p><r><b/><t>Dear Mr. x&lt;y</t></r><r><i/><t></t></r><r><t>, Smith</t></r></p></d>"
        );
        assert_eq!(show("nobody", "x", true).0, 0);
    }
}
