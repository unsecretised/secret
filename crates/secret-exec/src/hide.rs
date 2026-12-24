//! Keeps secrets out of saved output.

const INSTEAD: &[u8] = b"[hidden]";

/// Replaces values in output that arrives in pieces, wherever it is cut. It
/// finds only exact copies, so it helps against accidents, not against code
/// that means to reveal a value.
pub(crate) struct Hider {
    /// Longest first, so that one inside another does not leave the rest.
    values: Vec<Vec<u8>>,
    /// The end of what came so far, which may be the start of a value.
    held: Vec<u8>,
}

impl Hider {
    pub fn new(values: &[String]) -> Hider {
        // A line break at the end is often lost when a value is printed.
        let values = values.iter().map(|v| v.trim().as_bytes().to_vec());
        let mut values: Vec<Vec<u8>> = values.filter(|v| !v.is_empty()).collect();
        values.sort_by_key(|v| std::cmp::Reverse(v.len()));
        Hider {
            values,
            held: Vec::new(),
        }
    }

    /// What can be saved now.
    pub fn pass(&mut self, data: Vec<u8>) -> Vec<u8> {
        if self.values.is_empty() {
            return data;
        }
        self.held.extend(data);
        self.take(false)
    }

    /// What is left at the end.
    pub fn finish(&mut self) -> Vec<u8> {
        self.take(true)
    }

    fn take(&mut self, last: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.held.len());
        let mut at = 0;
        while at < self.held.len() {
            let rest = &self.held[at..];
            let begins = |v: &Vec<u8>| v.len() > rest.len() && v.starts_with(rest);
            if !last && self.values.iter().any(begins) {
                break;
            }
            match self.values.iter().find(|v| rest.starts_with(v)) {
                Some(value) => {
                    out.extend(INSTEAD);
                    at += value.len();
                }
                None => {
                    out.push(rest[0]);
                    at += 1;
                }
            }
        }
        self.held.drain(..at);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_hidden_wherever_the_output_is_cut() {
        let values = ["hunter22".into(), "hunter22-long\n".into(), "ababac".into()];
        let text = b"a hunter22 b hunter22-long c abababac hunter2";
        let expected = "a [hidden] b [hidden] c ab[hidden] hunter2";
        for size in 1..=text.len() {
            let mut hider = Hider::new(&values);
            let mut out = Vec::new();
            for piece in text.chunks(size) {
                out.extend(hider.pass(piece.to_vec()));
            }
            out.extend(hider.finish());
            assert_eq!(String::from_utf8(out).unwrap(), expected, "by {size}");
        }
    }

    #[test]
    fn only_a_possible_start_is_held_back() {
        let mut hider = Hider::new(&["hunter22".into()]);
        assert_eq!(hider.pass(b"Name: ".to_vec()), b"Name: ");
        assert_eq!(hider.pass(b"the hunt".to_vec()), b"the ");
        assert_eq!(hider.pass(b" is on".to_vec()), b"hunt is on");
        let mut none = Hider::new(&[]);
        assert_eq!(none.pass(b"hunter22".to_vec()), b"hunter22");
    }
}
