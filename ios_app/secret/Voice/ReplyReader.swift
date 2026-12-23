import Foundation

/// Splits streamed markdown into sentences fit to be spoken, holding back anything
/// unfinished: a half sentence, or a code block still open.
struct ReplyReader {
    private var buffer: [Character] = []

    /// Adds streamed text; returns the sentences it completed.
    mutating func append(_ text: String) -> [String] {
        buffer.append(contentsOf: text)
        guard let cut = lastBoundary() else { return [] }
        return take(cut)
    }

    /// Everything left, as the step or turn is over. An unclosed code block is dropped.
    mutating func flush() -> [String] {
        let cut = openFence() ?? buffer.count
        let chunks = take(cut)
        buffer = []
        return chunks
    }

    private mutating func take(_ cut: Int) -> [String] {
        let chunk = String(buffer[..<cut])
        buffer.removeFirst(cut)
        return Self.speakable(chunk).map { [$0] } ?? []
    }

    /// Just past the last sentence end outside a code block.
    private func lastBoundary() -> Int? {
        var inFence = false
        var cut: Int?
        var i = 0
        while i < buffer.count {
            if isFence(at: i) {
                inFence.toggle()
                i += 3
                // A closed block is itself a fine place to stop.
                if !inFence { cut = i }
                continue
            }
            if !inFence {
                let c = buffer[i]
                if c == "\n" {
                    cut = i + 1
                } else if ".!?".contains(c), i + 1 < buffer.count, buffer[i + 1].isWhitespace {
                    cut = i + 1
                }
            }
            i += 1
        }
        return cut
    }

    /// Where a code block that hasn't closed yet starts.
    private func openFence() -> Int? {
        var start: Int?
        var i = 0
        while i < buffer.count {
            if isFence(at: i) {
                start = start == nil ? i : nil
                i += 3
            } else {
                i += 1
            }
        }
        return start
    }

    private func isFence(at i: Int) -> Bool {
        i + 2 < buffer.count && buffer[i] == "`" && buffer[i + 1] == "`" && buffer[i + 2] == "`"
    }

    /// Markdown made fit to be read out: no code blocks, link targets or formatting
    /// marks. `nil` if nothing worth saying is left.
    static func speakable(_ markdown: String) -> String? {
        var s = markdown
        let rules: [(String, String)] = [
            ("(?s)```.*?```", " "),
            ("(?s)```.*$", " "),
            ("\\[([^\\]]+)\\]\\([^)]*\\)", "$1"),
            ("https?://\\S+", "a link"),
            ("(?m)^\\s*(#{1,6}|[-*+]|>|\\d+\\.)\\s+", ""),
            ("[*_`~|#>]", ""),
            ("\\s+", " "),
        ]
        for (pattern, template) in rules {
            s = s.replacingOccurrences(of: pattern, with: template, options: .regularExpression)
        }
        s = s.trimmingCharacters(in: .whitespacesAndNewlines)
        return s.contains(where: { $0.isLetter || $0.isNumber }) ? s : nil
    }
}

extension ReplyReader {
    /// A whole answer as Siri should say it.
    static func spoken(_ markdown: String) -> String {
        guard let text = speakable(markdown) else { return "The answer is in Secret." }
        return text.count > 700 ? text.prefix(700) + "… The rest is in Secret." : text
    }
}
