//! Documents that are made to do harm, and changes that must be refused.
//! What good documents look like afterwards is checked with small ones here.

use std::io::{Cursor, Write};

use secret_files::documents::{Edit, Kind, edit, merge_pdfs, read, unpack};
use serde_json::json;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, contents) in files {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(contents).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn word(body: &str) -> Vec<u8> {
    let xml = format!("<w:document xmlns:w=\"w\"><w:body>{body}<w:sectPr/></w:body></w:document>");
    archive(&[
        ("word/document.xml", xml.as_bytes()),
        ("word/other.bin", &[7; 100]),
    ])
}

fn edits(value: serde_json::Value) -> Vec<Edit> {
    serde_json::from_value(value).unwrap()
}

fn workbook() -> Vec<u8> {
    archive(&[
        ("[Content_Types].xml", br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/calcChain.xml" ContentType="x"/></Types>"#),
        ("xl/workbook.xml", br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="One" sheetId="1" r:id="rId1"/></sheets></workbook>"#),
        ("xl/_rels/workbook.xml.rels", br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="c" Target="calcChain.xml"/></Relationships>"#),
        ("xl/calcChain.xml", b"<calcChain/>"),
        ("xl/worksheets/sheet1.xml", br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:B2"/><sheetData><row r="2"><c r="A2" s="3"><v>1</v></c><c r="C2"><f t="shared" ref="C2:C4" si="0">A2*2</f><v>2</v></c></row></sheetData></worksheet>"#),
    ])
}

#[test]
fn text_and_word_files_can_be_changed() {
    let changed = edit(
        b"one two two",
        &edits(json!([{ "type": "replace", "find": "one", "with": "1" }])),
    )
    .unwrap();
    assert_eq!(changed, b"1 two two");
    let twice = edits(json!([{ "type": "replace", "find": "two", "with": "2" }]));
    assert!(
        edit(b"one two two", &twice)
            .unwrap_err()
            .to_string()
            .contains("2 times")
    );

    let file =
        word("<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Hel</w:t></w:r><w:r><w:t>lo</w:t></w:r></w:p>");
    let both = edits(json!([
        { "type": "replace", "find": "Hello", "with": "Bye" },
        { "type": "append", "paragraphs": [{ "text": "End" }] },
    ]));
    let changed = edit(&file, &both).unwrap();
    assert_eq!(read(&changed).unwrap().sections[0].1, "Bye\nEnd\n");
    let parts = unpack(&changed, None).unwrap();
    assert_eq!(
        parts[1],
        ("other.bin".into(), vec![7; 100]),
        "the rest is untouched"
    );
    assert!(String::from_utf8_lossy(&parts[0].1).ends_with("<w:sectPr/></w:body></w:document>"));

    // All or nothing.
    let half = edits(json!([
        { "type": "append", "paragraphs": [{ "text": "End" }] },
        { "type": "set_cells", "cells": { "A1": 1 } },
    ]));
    assert!(
        edit(&file, &half)
            .unwrap_err()
            .to_string()
            .starts_with("change 2")
    );
}

#[test]
fn cells_keep_their_format_and_order() {
    let set = |cells| {
        edit(
            &workbook(),
            &edits(json!([{ "type": "set_cells", "cells": cells }])),
        )
    };
    let changed = set(json!({ "a2": "x", "B2": "=A1+1", "A1": 5, "B10": true })).unwrap();
    let parts = unpack(&changed, None).unwrap();
    let part = |name: &str| {
        let found = parts.iter().find(|(n, _)| n == name);
        found.map(|(_, b)| String::from_utf8(b.clone()).unwrap())
    };
    let sheet = part("sheet1.xml").unwrap();
    assert!(sheet.contains(r#"<row r="1"><c r="A1"><v>5</v></c></row><row r="2"><c s="3" r="A2" t="inlineStr"><is><t>x</t></is></c><c r="B2"><f>A1+1</f></c><c r="C2">"#), "{sheet}");
    assert!(
        part("calcChain.xml").is_none()
            && !part("[Content_Types].xml").unwrap().contains("calcChain")
    );
    assert!(
        part("workbook.xml")
            .unwrap()
            .contains("fullCalcOnLoad=\"1\"")
    );
    assert!(
        set(json!({ "C2": 1 }))
            .unwrap_err()
            .to_string()
            .contains("share")
    );
    for bad in ["A0", "ZZZZ1", "A1:B2", "1"] {
        assert!(set(json!({ bad: 1 })).is_err(), "{bad}");
    }
}

#[test]
fn hostile_files_are_refused() {
    // A few kilobytes that unpack to 80 MB.
    let bomb = archive(&[("word/document.xml", &vec![b' '; 80 << 20])]);
    assert!(bomb.len() < 200_000);
    assert!(read(&bomb).unwrap_err().to_string().contains("too large"));
    let bomb = archive(&[("big", &vec![0; 80 << 20])]);
    assert!(
        unpack(&bomb, None)
            .unwrap_err()
            .to_string()
            .contains("too large")
    );
    let many = vec![0; 60 << 20];
    let names: Vec<String> = (0..10).map(|i| format!("f{i}")).collect();
    let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &many[..])).collect();
    assert!(
        unpack(&archive(&files), None)
            .unwrap_err()
            .to_string()
            .contains("too large")
    );

    let deep = "<w:p>".repeat(100_000) + &"</w:p>".repeat(100_000);
    assert!(
        read(&word(&deep))
            .unwrap_err()
            .to_string()
            .contains("deeply")
    );
    let entities = b"<!DOCTYPE d [<!ENTITY a \"aaaa\"><!ENTITY b \"&a;&a;\">]><d>&b;</d>";
    assert!(read(&archive(&[("word/document.xml", entities)])).is_err());
    assert!(read(b"%PDF-1.7 nonsense").is_err());
    assert_eq!(Kind::of(b"PK\x03\x04 nonsense"), Kind::Other);
    assert!(read(&[0, 1, 2]).is_err());

    // Names lose their folders, so they lead nowhere.
    let sly = archive(&[
        ("../../etc/passwd", b"x"),
        ("/abs", b"y"),
        ("..\\..\\win", b"z"),
        ("__MACOSX/a", b""),
    ]);
    let names: Vec<String> = unpack(&sly, None)
        .unwrap()
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(names, ["passwd", "abs", "win"]);
    assert!(unpack(&sly, Some(&["missing".into()])).is_err());
}

fn pdf(pages: &[&str]) -> Vec<u8> {
    use lopdf::content::{Content, Operation};
    use lopdf::{Document, Object, Stream, dictionary};
    let mut d = Document::with_version("1.5");
    let group = d.new_object_id();
    let font = d.add_object(
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );
    let kids: Vec<Object> = pages
        .iter()
        .map(|text| {
            let operations = vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 12.into()]),
                Operation::new("Td", vec![50.into(), 50.into()]),
                Operation::new("Tj", vec![Object::string_literal(*text)]),
                Operation::new("ET", vec![]),
            ];
            let content = Content { operations }.encode().unwrap();
            let content = d.add_object(Stream::new(dictionary! {}, content));
            d.add_object(dictionary! { "Type" => "Page", "Parent" => group, "Contents" => content })
                .into()
        })
        .collect();
    // Inherited by the pages, which must keep it when they move.
    d.objects.insert(
        group,
        dictionary! {
            "Type" => "Pages", "Count" => pages.len() as i64, "Kids" => kids,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        }
        .into(),
    );
    let catalog = d.add_object(dictionary! { "Type" => "Catalog", "Pages" => group });
    d.trailer.set("Root", catalog);
    let mut out = Vec::new();
    d.save_to(&mut out).unwrap();
    out
}

#[test]
fn pdf_pages_can_be_moved_and_merged() {
    let texts = |bytes: &[u8]| -> Vec<String> {
        let content = read(bytes).unwrap();
        content
            .sections
            .into_iter()
            .map(|(_, t)| t.trim().to_owned())
            .collect()
    };
    let merged = merge_pdfs(&[pdf(&["one", "two"]), pdf(&["three"])]).unwrap();
    assert_eq!(texts(&merged), ["one", "two", "three"]);
    let keep = |pages| {
        edit(
            &merged,
            &edits(json!([{ "type": "keep_pages", "pages": pages }])),
        )
    };
    assert_eq!(texts(&keep(json!([3, 1])).unwrap()), ["three", "one"]);
    for bad in [json!([]), json!([4]), json!([0]), json!([1, 1])] {
        assert!(keep(bad.clone()).is_err(), "{bad}");
    }
    assert!(merge_pdfs(&[pdf(&["one"]), b"text".to_vec()]).is_err());
}
