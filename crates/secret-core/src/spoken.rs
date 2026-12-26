//! Written text as it is said, and what was heard as it is written.

use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use secret_db::dictionary::Word;

/// Sentences are said together up to about this many bytes.
const PIECE: usize = 400;
/// More than this at once is too much for some speech models.
const LONGEST: usize = 1500;
const FENCE: &str = "```";

/// Splits Markdown into pieces fit to be said while it is still being
/// written. Holds back what is unfinished, and leaves out blocks of code.
#[derive(Default)]
pub struct Sentences {
    buffer: String,
    in_code: bool,
}

impl Sentences {
    /// Adds text. Returns what is complete now.
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.buffer.push_str(text);
        let mut pieces = Vec::new();
        while let Some(at) = self.buffer.find(FENCE) {
            let before: String = self.buffer.drain(..at + FENCE.len()).collect();
            if !self.in_code {
                split(&before[..at], &mut pieces);
            }
            self.in_code = !self.in_code;
        }
        if self.in_code {
            // The end may have begun.
            let ticks = self.buffer.len() - self.buffer.trim_end_matches('`').len();
            self.buffer.drain(..self.buffer.len() - ticks);
        } else if let Some(end) = ends(&self.buffer).last() {
            let ready: String = self.buffer.drain(..end).collect();
            split(&ready, &mut pieces);
        } else if self.buffer.len() > 2 * PIECE
            && let Some(end) = self.buffer.rfind(' ')
        {
            // Do not wait forever for a sentence to end.
            let ready: String = self.buffer.drain(..end).collect();
            split(&ready, &mut pieces);
        }
        pieces
    }

    /// What is left, because nothing will follow.
    pub fn finish(&mut self) -> Vec<String> {
        let mut pieces = Vec::new();
        if !std::mem::take(&mut self.in_code) {
            split(&self.buffer, &mut pieces);
        }
        self.buffer.clear();
        pieces
    }
}

/// Just past the end of each sentence or line that surely ends.
fn ends(text: &str) -> impl DoubleEndedIterator<Item = usize> {
    let mut found = Vec::new();
    let mut before = ' ';
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let next = chars.peek().map(|(_, c)| *c);
        let is_end = match c {
            '\n' | '。' | '！' | '？' => true,
            // Not after a number, as in lists.
            '.' => !before.is_ascii_digit() && next.is_some_and(char::is_whitespace),
            '!' | '?' => next.is_some_and(char::is_whitespace),
            _ => false,
        };
        if is_end {
            found.push(at + c.len_utf8());
        }
        before = c;
    }
    found.into_iter()
}

fn split(text: &str, pieces: &mut Vec<String>) {
    let mut start = 0;
    let mut end = 0;
    let mut add = |part: &str| {
        let mut part = plain(part);
        while part.len() > LONGEST {
            let cut = part.floor_char_boundary(LONGEST);
            let cut = part[..cut].rfind(' ').filter(|c| *c > 0).unwrap_or(cut);
            let rest = part.split_off(cut);
            pieces.push(std::mem::replace(&mut part, rest.trim_start().to_owned()));
        }
        if part.contains(char::is_alphanumeric) {
            pieces.push(part);
        }
    };
    for next in ends(text).chain([text.len()]) {
        if next - start > PIECE && end > start {
            add(&text[start..end]);
            start = end;
        }
        end = next;
    }
    add(&text[start..]);
}

/// Without the marks of Markdown.
fn plain(markdown: &str) -> String {
    static RULES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        let rules = [
            (r"!?\[([^\]]*)\]\([^)]*\)", "$1"),
            (r"https?://[^\s)>]+", "a link"),
            (r"^\s*(?:#{1,6}\s+|>\s?|[-*+]\s+(?:\[[ xX]\]\s+)?)+", ""),
            (r"\*|`|~~", ""),
            (r"[_|]", " "),
        ];
        let rule = |(pattern, with)| (Regex::new(pattern).expect("a valid pattern"), with);
        rules.into_iter().map(rule).collect()
    });
    let mut said = String::new();
    for line in markdown.lines() {
        let mut line = line.to_owned();
        for (pattern, with) in RULES.iter() {
            line = pattern.replace_all(&line, *with).into_owned();
        }
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !line.contains(char::is_alphanumeric) {
            continue;
        }
        if !said.is_empty() {
            // A pause between headings, or items of a list.
            let ends = said.ends_with(|c: char| !c.is_alphanumeric());
            said.push_str(if ends { " " } else { ". " });
        }
        said.push_str(&line);
    }
    said
}

/// Replaces whole words, whatever their capitals. Longer ones win, and what
/// was put in is not looked at again.
fn replace(text: &str, mut pairs: Vec<(&str, &str)>) -> String {
    pairs.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
    let any: Vec<String> = pairs.iter().map(|(from, _)| regex::escape(from)).collect();
    let pattern = RegexBuilder::new(&any.join("|"))
        .case_insensitive(true)
        .build();
    let Ok(pattern) = pattern else {
        return text.to_owned();
    };
    if pairs.is_empty() {
        return text.to_owned();
    }
    // Scripts such as Chinese have no spaces between words.
    let joins = |a: Option<char>, b: Option<char>| {
        let letter = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() && c < '\u{2e80}');
        letter(a) && letter(b)
    };
    let mut result = String::new();
    let mut at = 0;
    while let Some(found) = pattern.find_at(text, at) {
        let hit = found.as_str();
        let inside = joins(text[..found.start()].chars().last(), hit.chars().next())
            || joins(hit.chars().last(), text[found.end()..].chars().next());
        if inside {
            let first = hit.chars().next().map_or(1, char::len_utf8);
            result.push_str(&text[at..found.start() + first]);
            at = found.start() + first;
            continue;
        }
        result.push_str(&text[at..found.start()]);
        let pair = pairs
            .iter()
            .find(|(from, _)| from.to_lowercase() == hit.to_lowercase());
        result.push_str(pair.map_or(hit, |(_, to)| to));
        at = found.end();
    }
    result.push_str(&text[at..]);
    result
}

/// With words respelled as they sound.
pub fn as_said(text: &str, words: &[Word]) -> String {
    let pairs = words
        .iter()
        .filter_map(|w| Some((w.word.as_str(), w.say.as_deref()?)));
    replace(text, pairs.collect())
}

/// With words that were misheard put right.
pub fn as_written(text: &str, words: &[Word]) -> String {
    let pairs = words
        .iter()
        .flat_map(|w| w.heard.iter().map(|h| (h.as_str(), w.word.as_str())));
    replace(text, pairs.collect())
}

/// Tells transcription which words may come up. Models read only the last
/// two hundred or so tokens.
pub fn hint(words: &[Word]) -> String {
    let mut hint = String::new();
    for word in words {
        if hint.len() + word.word.len() > 500 {
            break;
        }
        hint.push_str(if hint.is_empty() { "" } else { ", " });
        hint.push_str(&word.word);
    }
    if !hint.is_empty() {
        hint.push('.');
    }
    hint
}

#[cfg(test)]
mod tests {
    use time::OffsetDateTime;
    use uuid::Uuid;

    use super::*;

    fn word(word: &str, say: Option<&str>, heard: &[&str]) -> Word {
        Word {
            id: Uuid::nil(),
            user_id: Uuid::nil(),
            word: word.into(),
            say: say.map(Into::into),
            heard: heard.iter().map(|h| (*h).into()).collect(),
            author: "user".into(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn sentences_are_said_as_soon_as_they_end() {
        let mut s = Sentences::default();
        assert!(s.push("Hello the").is_empty());
        assert!(s.push("re.").is_empty(), "it may be a number or a name");
        assert_eq!(s.push(" How are"), ["Hello there."]);
        assert_eq!(s.push(" you?\n"), ["How are you?"]);
        assert!(s.push("Bye").is_empty());
        assert_eq!(s.finish(), ["Bye"]);
        assert!(s.finish().is_empty());
    }

    #[test]
    fn code_is_left_out_however_it_arrives() {
        let text = "Run this:\n```sh\nrm -rf. Now\n```\nThen wait.";
        for size in [1, 2, 3, 7, 100] {
            let mut s = Sentences::default();
            let mut all = Vec::new();
            let chars: Vec<char> = text.chars().collect();
            for part in chars.chunks(size) {
                all.extend(s.push(&part.iter().collect::<String>()));
            }
            all.extend(s.finish());
            assert_eq!(all.join(" "), "Run this: Then wait.", "{size}");
        }
        let mut s = Sentences::default();
        s.push("```\nnever closed");
        assert!(s.finish().is_empty());
        assert_eq!(s.push("Next. "), ["Next."]);
    }

    #[test]
    fn markdown_is_not_read_out() {
        let cases = [
            (
                "## A *big* title\n- [x] one\n- two",
                "A big title. one. two",
            ),
            ("See [the docs](https://a.b/c).", "See the docs."),
            ("At https://a.b/c?d=e now", "At a link now"),
            ("| a | b |\n|---|---|\n| 1 | 2 |", "a b. 1 2"),
            ("Use `save_word` in C#", "Use save word in C#"),
        ];
        for (markdown, said) in cases {
            assert_eq!(plain(markdown), said, "{markdown}");
        }
    }

    #[test]
    fn long_texts_are_said_in_parts() {
        let mut s = Sentences::default();
        let many = "This is one sentence. ".repeat(100);
        let pieces = s.push(&many);
        assert!(pieces.len() > 4 && pieces.iter().all(|p| p.len() <= PIECE));
        assert_eq!(pieces.join(" "), many.trim());
        let mut s = Sentences::default();
        let words: Vec<String> = (0..500).flat_map(|_| s.push("word ")).collect();
        assert!(words.len() > 2, "without a full stop, too");
        let endless = "wörter ".repeat(1000);
        let mut s = Sentences::default();
        let mut pieces = s.push(&endless);
        pieces.extend(s.finish());
        assert!(pieces.iter().all(|p| p.len() <= LONGEST));
        assert_eq!(pieces.join(" "), endless.trim());
    }

    #[test]
    fn only_whole_words_are_replaced() {
        let words = [
            word("Nguyen", Some("win"), &["new yen"]),
            word("Nguyen Labs", Some("win labs"), &[]),
            word("win", Some("never"), &[]),
            word("Kubernetes", None, &["coober netties", "C++ netties"]),
            word("東京", Some("toukyou"), &[]),
        ];
        assert_eq!(
            as_said("nguyen's NGUYEN LABS, Nguyens, Kubernetes", &words),
            "win's win labs, Nguyens, Kubernetes"
        );
        assert_eq!(as_said("私は東京に", &words), "私はtoukyouに");
        assert_eq!(
            as_written("Ask New Yen about Coober netties. Renew yen.", &words),
            "Ask Nguyen about Kubernetes. Renew yen."
        );
        assert_eq!(as_said("as it is", &[]), "as it is");
        assert_eq!(hint(&words[..2]), "Nguyen, Nguyen Labs.");
        assert_eq!(hint(&[]), "");
    }
}
