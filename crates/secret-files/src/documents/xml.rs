//! A small tree of an XML part, which writes back whatever it does not know.

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use super::{Problem, Result, problem};

/// Deeper nesting than any program writes. Walking the tree uses the stack.
const MAX_DEPTH: usize = 256;

#[derive(Debug, Clone)]
pub enum Node {
    Element(Element),
    /// Unescaped.
    Text(String),
    /// Comments and processing instructions, as they were.
    Raw(String),
}

#[derive(Debug, Clone, Default)]
pub struct Element {
    /// With its prefix.
    pub name: String,
    /// Values are kept escaped.
    pub attributes: Vec<(String, String)>,
    pub children: Vec<Node>,
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            // Not allowed in XML at all.
            c if c.is_control() && c != '\n' && c != '\t' => {}
            '\u{fffe}' | '\u{ffff}' => {}
            c => out.push(c),
        }
    }
    out
}

impl Element {
    pub fn new(name: impl Into<String>) -> Element {
        Element {
            name: name.into(),
            ..Element::default()
        }
    }

    pub fn with(mut self, attribute: &str, value: &str) -> Element {
        self.set(attribute, value);
        self
    }

    pub fn containing(mut self, child: Node) -> Element {
        self.children.push(child);
        self
    }

    /// The name without its prefix.
    pub fn local(&self) -> &str {
        self.name.rsplit(':').next().unwrap_or_default()
    }

    /// An attribute's value, by its name without a prefix.
    pub fn get(&self, attribute: &str) -> Option<String> {
        let found = self
            .attributes
            .iter()
            .find(|(name, _)| name.rsplit(':').next() == Some(attribute));
        let value = quick_xml::escape::unescape(&found?.1).ok()?;
        Some(value.into_owned())
    }

    pub fn set(&mut self, attribute: &str, value: &str) {
        self.unset(attribute);
        self.attributes.push((attribute.into(), escape(value)));
    }

    pub fn unset(&mut self, attribute: &str) {
        self.attributes.retain(|(name, _)| name != attribute);
    }

    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            _ => None,
        })
    }

    pub fn elements_mut(&mut self) -> impl Iterator<Item = &mut Element> {
        self.children.iter_mut().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            _ => None,
        })
    }

    pub fn child(&self, local: &str) -> Option<&Element> {
        self.elements().find(|e| e.local() == local)
    }

    pub fn child_mut(&mut self, local: &str) -> Option<&mut Element> {
        self.elements_mut().find(|e| e.local() == local)
    }

    /// The text directly inside.
    pub fn text(&self) -> String {
        let texts = self.children.iter().filter_map(|n| match n {
            Node::Text(t) => Some(t.as_str()),
            _ => None,
        });
        texts.collect()
    }

    pub fn set_text(&mut self, text: String) {
        // Otherwise spaces at the ends are lost.
        if text.trim() != text {
            self.set("xml:space", "preserve");
        }
        self.children = vec![Node::Text(text)];
    }

    fn write(&self, out: &mut String) {
        out.push('<');
        out.push_str(&self.name);
        for (name, value) in &self.attributes {
            out.push_str(&format!(" {name}=\"{}\"", value.replace('"', "&quot;")));
        }
        if self.children.is_empty() {
            out.push_str("/>");
            return;
        }
        out.push('>');
        for child in &self.children {
            match child {
                Node::Element(e) => e.write(out),
                Node::Text(t) => out.push_str(&escape(t)),
                Node::Raw(raw) => out.push_str(raw),
            }
        }
        out.push_str(&format!("</{}>", self.name));
    }
}

fn damaged(_: impl std::fmt::Debug) -> Problem {
    problem("part of the document is not valid XML")
}

fn start(tag: &BytesStart) -> Result<Element> {
    let mut element = Element::new(tag.name().into_inner());
    for attribute in tag.attributes() {
        let attribute = attribute.map_err(damaged)?;
        let name = attribute.key.into_inner().to_owned();
        let value = attribute.value.replace('<', "&lt;");
        element.attributes.push((name, value));
    }
    Ok(element)
}

/// Reads the one element that an XML part consists of.
pub fn parse(bytes: &[u8]) -> Result<Element> {
    let text = std::str::from_utf8(bytes).map_err(damaged)?;
    let mut reader = Reader::from_str(text.trim_start_matches('\u{feff}'));
    let mut open: Vec<Element> = vec![Element::default()];
    loop {
        let top = open.last_mut().expect("never empty");
        match reader.read_event().map_err(damaged)? {
            Event::Start(tag) => {
                if open.len() > MAX_DEPTH {
                    return Err(problem("the document is nested too deeply"));
                }
                open.push(start(&tag)?);
            }
            Event::Empty(tag) => top.children.push(Node::Element(start(&tag)?)),
            Event::End(_) => {
                let done = open.pop().expect("the reader checks that tags match");
                let parent = open.last_mut().ok_or_else(|| damaged(()))?;
                parent.children.push(Node::Element(done));
            }
            Event::Text(t) => push_text(top, &t.xml_content(XmlVersion::Implicit1_0)),
            Event::CData(t) => push_text(top, &t.xml_content(XmlVersion::Implicit1_0)),
            Event::GeneralRef(name) => {
                let text = quick_xml::escape::unescape(&format!("&{};", &*name))
                    .map_err(damaged)?
                    .into_owned();
                push_text(top, &text);
            }
            Event::Comment(c) => {
                let raw = format!("<!--{}-->", &*c);
                top.children.push(Node::Raw(raw));
            }
            Event::PI(p) => {
                let raw = format!("<?{}?>", &*p);
                top.children.push(Node::Raw(raw));
            }
            // Office documents have none, and they can define entities.
            Event::DocType(_) => return Err(damaged(())),
            Event::Decl(_) => {}
            Event::Eof => break,
        }
    }
    let [root] = <[Element; 1]>::try_from(open).map_err(|_| damaged(()))?;
    let mut elements = root.children.into_iter().filter_map(|n| match n {
        Node::Element(e) => Some(e),
        _ => None,
    });
    elements.next().ok_or_else(|| damaged(()))
}

fn push_text(to: &mut Element, text: &str) {
    match to.children.last_mut() {
        Some(Node::Text(before)) => before.push_str(text),
        _ => to.children.push(Node::Text(text.into())),
    }
}

pub fn write(root: &Element) -> Vec<u8> {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n");
    root.write(&mut out);
    out.into_bytes()
}
