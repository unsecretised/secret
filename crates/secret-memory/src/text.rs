//! Measuring and cutting text.

/// A rough token count that errs high, since servers count differently:
/// about four letters per token in English, and one or more tokens per
/// character in many other scripts.
pub fn estimate_tokens(text: &str) -> usize {
    let (ascii, other) =
        text.chars().fold(
            (0, 0),
            |(a, o), c| {
                if c.is_ascii() { (a + 1, o) } else { (a, o + 1) }
            },
        );
    ascii / 4 + other + 5
}

/// The size of a searchable piece, in characters. Small enough to be about
/// one thing, and to fit embedding models that read 512 tokens.
const PIECE: usize = 1400;
/// Repeated from the end of the previous piece, so that a sentence cut in
/// two can still be found.
const OVERLAP: usize = 150;

/// Cuts text for searching, at paragraphs, lines, sentences, or words, in
/// that order of preference. Every piece starts with `heading`.
pub fn pieces(heading: &str, text: &str) -> Vec<String> {
    let text = text.trim();
    let mut pieces = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let rest = &text[start..];
        let end = match rest.char_indices().nth(PIECE) {
            None => rest.len(),
            Some((limit, _)) => {
                let window = &rest[..limit];
                // Not too early, or pieces would be tiny.
                let after = |separator: &str| {
                    let at = window.rfind(separator)? + separator.len();
                    (at > limit / 2).then_some(at)
                };
                ["\n\n", "\n", ". ", " "]
                    .into_iter()
                    .find_map(after)
                    .unwrap_or(limit)
            }
        };
        let piece = rest[..end].trim();
        if !piece.is_empty() {
            pieces.push(if heading.is_empty() {
                piece.to_owned()
            } else {
                format!("{heading}\n{piece}")
            });
        }
        if end == rest.len() {
            break;
        }
        let back = rest[..end]
            .char_indices()
            .rev()
            .nth(OVERLAP)
            .map_or(0, |(i, _)| i);
        let overlap = &rest[back..end];
        // Begin at a word. Text without spaces has no overlap to lose.
        let word = overlap.find(char::is_whitespace).map_or(end, |i| back + i);
        start += word.max(1);
    }
    pieces
}

pub fn first_chars(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

/// English words too common to search for. The index keeps every word,
/// because it serves all languages alike.
pub fn is_common(word: &str) -> bool {
    const COMMON: &str = " a about am an and any are as at be been but by can could did do does \
        for from had has have he her him his how i if in into is it its just me my no not of on or our \
        she should so some than that the their them then there these they this to too up us was we \
        were what when where which who why will with would you your tell know please s t ";
    COMMON.contains(&format!(" {word} "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_cut_at_natural_places_without_losing_words() {
        assert_eq!(pieces("", "  short  "), ["short"]);
        assert!(pieces("T", " \n ").is_empty());
        let words: Vec<String> = (0..2000).map(|i| format!("word{i}é")).collect();
        for separator in [" ", ". ", "\n\n"] {
            let cut = pieces("Title", &words.join(separator));
            assert!(cut.len() > 5);
            for piece in &cut {
                assert!(piece.starts_with("Title\n") && piece.chars().count() <= PIECE + 6);
            }
            let all = cut.join(" ");
            let found: std::collections::HashSet<&str> = all.split([' ', '.', '\n']).collect();
            assert!(words.iter().all(|w| found.contains(w.as_str())));
        }
        let solid = "漢".repeat(5000);
        let cut = pieces("", &solid);
        assert_eq!(cut.concat(), solid);
    }
}
