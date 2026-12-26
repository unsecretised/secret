import Foundation

/// A word that speech gets wrong. Yours are the same on all your devices.
nonisolated struct SpeechWord: Decodable, Identifiable, Hashable, Sendable {
    let word: String
    /// Read aloud in its place.
    let say: String?
    /// Replaced by the word when it is written down.
    let heard: [String]
    let author: String
    var id: String { word }
}

/// The server does the same for its own voice and ears; this is for the ones on this device.
nonisolated extension [SpeechWord] {
    /// With words respelled as they sound.
    func asSaid(_ text: String) -> String {
        Self.replace(text, compactMap { word in word.say.map { (word.word, $0) } })
    }

    /// With words that were misheard put right.
    func asWritten(_ text: String) -> String {
        Self.replace(text, flatMap { word in word.heard.map { ($0, word.word) } })
    }

    /// Replaces whole words, whatever their capitals. Longer ones win, and what was put in
    /// is not looked at again.
    private static func replace(_ text: String, _ pairs: [(from: String, to: String)]) -> String {
        guard !pairs.isEmpty, !text.isEmpty else { return text }
        // Scripts such as Chinese have no spaces between words.
        let letter = #"[[\p{L}\p{N}]&&[\u0000-\u2e7f]]"#
        func isLetter(_ c: Character?) -> Bool {
            guard let c, let scalar = c.unicodeScalars.first else { return false }
            return (c.isLetter || c.isNumber) && scalar.value < 0x2e80
        }
        let any = pairs.sorted { $0.from.count > $1.from.count }.map { pair in
            (isLetter(pair.from.first) ? "(?<!\(letter))" : "") + NSRegularExpression.escapedPattern(for: pair.from)
                + (isLetter(pair.from.last) ? "(?!\(letter))" : "")
        }
        guard let pattern = try? NSRegularExpression(pattern: any.joined(separator: "|"), options: .caseInsensitive) else { return text }
        let targets = Dictionary(pairs.map { ($0.from.lowercased(), $0.to) }, uniquingKeysWith: { first, _ in first })
        let source = text as NSString
        var result = ""
        var at = 0
        for match in pattern.matches(in: text, range: NSRange(location: 0, length: source.length)) {
            let hit = source.substring(with: match.range)
            result += source.substring(with: NSRange(location: at, length: match.range.location - at))
            result += targets[hit.lowercased()] ?? hit
            at = match.range.upperBound
        }
        return result + source.substring(from: at)
    }
}
