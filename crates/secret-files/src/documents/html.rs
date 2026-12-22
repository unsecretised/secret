//! Turns a web page into text that is short and keeps its links. The parser
//! is very slow for deeply nested pages, so this needs the worker's limit.

use ego_tree::iter::Edge;
use scraper::{ElementRef, Html, Node, Selector};
use url::Url;

/// Never shown, or not part of what the page says.
const SKIPPED: [&str; 11] = [
    "script", "style", "noscript", "template", "svg", "head", "iframe", "nav", "footer", "form",
    "button",
];
const BLOCKS: [&str; 22] = [
    "p",
    "div",
    "section",
    "article",
    "main",
    "header",
    "aside",
    "ul",
    "ol",
    "li",
    "table",
    "tr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "pre",
    "blockquote",
    "br",
    "dd",
];

pub fn to_text(html: &[u8], url: &str) -> String {
    let html = String::from_utf8_lossy(html);
    let page = Html::parse_document(&html);
    let first = |css: &str| {
        let selector = Selector::parse(css).expect("a valid selector");
        page.select(&selector).next()
    };
    let title: String = first("title")
        .map(|t| t.text().collect())
        .unwrap_or_default();
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let root = first("main")
        .or_else(|| first("article"))
        .or_else(|| first("body"))
        .unwrap_or_else(|| page.root_element());
    let mut text = render(root, Url::parse(url).ok().as_ref());
    if text.len() < 200 {
        // The main part may be empty, or marked wrongly.
        let all = first("body").map(|b| render(b, Url::parse(url).ok().as_ref()));
        text = all.filter(|a| a.len() > text.len()).unwrap_or(text);
    }
    if !title.is_empty() && !text.starts_with(&format!("# {title}\n")) {
        text = format!("[{title}]\n{text}");
    }
    text
}

fn render(root: ElementRef, base: Option<&Url>) -> String {
    let mut out = String::new();
    // How deep inside of something skipped, and inside of `pre`.
    let (mut skipping, mut verbatim) = (0, 0);
    let mut links: Vec<Option<(String, usize)>> = Vec::new();
    // Not recursive: pages can be nested deeper than the stack.
    for edge in root.traverse() {
        match edge {
            Edge::Open(node) => match node.value() {
                Node::Element(e) => {
                    let name = e.name();
                    let hidden =
                        e.attr("hidden").is_some() || e.attr("aria-hidden") == Some("true");
                    if skipping > 0 || SKIPPED.contains(&name) || hidden {
                        skipping += 1;
                        continue;
                    }
                    if BLOCKS.contains(&name) {
                        new_line(&mut out);
                    }
                    match name {
                        "h1" => out.push_str("# "),
                        "h2" => out.push_str("## "),
                        "h3" | "h4" | "h5" | "h6" => out.push_str("### "),
                        "li" => out.push_str("- "),
                        "td" | "th" => out.push_str("| "),
                        "pre" => {
                            verbatim += 1;
                            out.push_str("```\n");
                        }
                        "img" => {
                            if let Some(alt) = e.attr("alt").filter(|a| !a.trim().is_empty()) {
                                out.push_str(&format!("[picture: {}] ", alt.trim()));
                            }
                        }
                        "a" => {
                            let target = e.attr("href").and_then(|h| base?.join(h).ok());
                            let target = target.filter(|t| matches!(t.scheme(), "http" | "https"));
                            links.push(target.map(|t| (t.into(), out.len())));
                        }
                        _ => {}
                    }
                }
                Node::Text(t) if skipping == 0 => {
                    if verbatim > 0 {
                        out.push_str(t);
                        continue;
                    }
                    if t.starts_with(char::is_whitespace) {
                        space(&mut out);
                    }
                    let words: Vec<&str> = t.split_whitespace().collect();
                    out.push_str(&words.join(" "));
                    if !words.is_empty() && t.ends_with(char::is_whitespace) {
                        space(&mut out);
                    }
                }
                _ => {}
            },
            Edge::Close(node) => {
                let Node::Element(e) = node.value() else {
                    continue;
                };
                if skipping > 0 {
                    skipping -= 1;
                    continue;
                }
                match e.name() {
                    "a" => {
                        if let Some(Some((target, from))) = links.pop() {
                            let label = out[from..].trim().to_owned();
                            if !label.is_empty() && !label.contains('\n') {
                                let gap = out[from..].starts_with(' ');
                                out.truncate(from);
                                out.push_str(if gap { " " } else { "" });
                                out.push_str(&format!("[{label}]({target})"));
                            }
                        }
                    }
                    "pre" => {
                        verbatim -= 1;
                        new_line(&mut out);
                        out.push_str("```\n");
                    }
                    "td" | "th" => space(&mut out),
                    _ => {}
                }
                if BLOCKS.contains(&e.name()) {
                    new_line(&mut out);
                }
            }
        }
    }
    out.trim().to_owned()
}

fn space(out: &mut String) {
    if !out.is_empty() && !out.ends_with([' ', '\n']) {
        out.push(' ');
    }
}

fn new_line(out: &mut String) {
    let end = out.trim_end_matches(' ').len();
    out.truncate(end);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_become_short_text() {
        let page = "<html><head><title>A  page</title><style>x</style></head><body><nav>Menu</nav>
            <h1>Top</h1><p>Some <b>bold</b> text, <a href='/b?c'>a link</a>.</p><script>evil()</script>
            <ul><li>one</li><li>two</li></ul><pre>a\n  b</pre><table><tr><td>1</td><td>2</td></tr></table>
            <p hidden>secret</p><a href='javascript:x()'>js</a></body></html>";
        assert_eq!(
            to_text(page.as_bytes(), "https://a.example/x/"),
            "[A page]\n# Top\nSome bold text, [a link](https://a.example/b?c).\n- one\n- two\n```\na\n  b\n```\n| 1 | 2\njs"
        );
    }

    #[test]
    fn deep_pages_do_not_overflow_the_stack() {
        let page = "<div>".repeat(5_000) + "deep";
        assert!(to_text(page.as_bytes(), "").contains("deep"));
    }
}
