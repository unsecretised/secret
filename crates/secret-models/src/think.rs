//! Separates `<think>…</think>` at the start of an answer from the answer.
//! Some servers send thinking in its own field; others leave it in the text.

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

#[derive(Default)]
pub struct ThinkSplitter {
    state: State,
    /// Text that might be part of a tag still arriving.
    held: String,
}

#[derive(Default, PartialEq)]
enum State {
    #[default]
    Start,
    Thinking,
    /// Skipping blank lines between the thinking and the answer.
    Gap,
    Text,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Piece {
    Thinking(String),
    Text(String),
}

impl ThinkSplitter {
    pub fn push(&mut self, text: &str) -> Vec<Piece> {
        self.held.push_str(text);
        let mut out = Vec::new();
        loop {
            match self.state {
                State::Start => {
                    let trimmed = self.held.trim_start();
                    if let Some(rest) = trimmed.strip_prefix(OPEN) {
                        self.held = rest.to_owned();
                        self.state = State::Thinking;
                    } else if OPEN.starts_with(trimmed) {
                        return out; // Empty so far, or could still become the tag.
                    } else {
                        self.state = State::Text;
                    }
                }
                State::Thinking => {
                    if let Some(end) = self.held.find(CLOSE) {
                        let rest = self.held.split_off(end + CLOSE.len());
                        self.held.truncate(end);
                        let thought = std::mem::replace(&mut self.held, rest);
                        if !thought.is_empty() {
                            out.push(Piece::Thinking(thought));
                        }
                        self.state = State::Gap;
                    } else {
                        let keep = partial_suffix(&self.held);
                        let rest = self.held.split_off(self.held.len() - keep);
                        let thought = std::mem::replace(&mut self.held, rest);
                        if !thought.is_empty() {
                            out.push(Piece::Thinking(thought));
                        }
                        return out;
                    }
                }
                State::Gap => {
                    self.held = self.held.trim_start().to_owned();
                    if self.held.is_empty() {
                        return out;
                    }
                    self.state = State::Text;
                }
                State::Text => {
                    if !self.held.is_empty() {
                        out.push(Piece::Text(std::mem::take(&mut self.held)));
                    }
                    return out;
                }
            }
        }
    }

    /// Whatever was held back when the answer ends.
    pub fn finish(self) -> Option<Piece> {
        match self.state {
            _ if self.held.is_empty() => None,
            State::Thinking => Some(Piece::Thinking(self.held)),
            _ => Some(Piece::Text(self.held)),
        }
    }
}

/// Length of the longest end of `text` that is a beginning of `CLOSE`.
fn partial_suffix(text: &str) -> usize {
    (1..CLOSE.len())
        .rev()
        .find(|n| text.ends_with(&CLOSE[..*n]))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&str]) -> (String, String) {
        let mut splitter = ThinkSplitter::default();
        let mut pieces: Vec<Piece> = chunks.iter().flat_map(|c| splitter.push(c)).collect();
        pieces.extend(splitter.finish());
        let (mut thinking, mut text) = (String::new(), String::new());
        for piece in pieces {
            match piece {
                Piece::Thinking(t) => thinking += &t,
                Piece::Text(t) => text += &t,
            }
        }
        (thinking, text)
    }

    #[test]
    fn tags_are_found_wherever_the_text_is_split() {
        let cases = [
            (
                "\n<think>a < b </thin> é</think>\n\nHi <think>",
                "a < b </thin> é",
                "Hi <think>",
            ),
            ("Hello <think>x</think>", "", "Hello <think>x</think>"),
            ("<think>never closed</th", "never closed</th", ""),
            ("<thin", "", "<thin"),
            ("<think></think>Hi", "", "Hi"),
            ("", "", ""),
        ];
        for (input, thinking, text) in cases {
            let expected = (thinking.to_owned(), text.to_owned());
            for (at, _) in input.char_indices() {
                assert_eq!(
                    run(&[&input[..at], &input[at..]]),
                    expected,
                    "{input:?} split at {at}"
                );
            }
            let letters: Vec<String> = input.chars().map(String::from).collect();
            let letters: Vec<&str> = letters.iter().map(String::as_str).collect();
            assert_eq!(run(&letters), expected);
        }
    }
}
