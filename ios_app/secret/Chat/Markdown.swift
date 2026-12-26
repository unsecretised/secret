import SwiftUI

/// The blocks of a Markdown text. Tolerant, because models write it, and stop halfway.
nonisolated enum MarkdownBlock: Hashable {
    case paragraph(String)
    case heading(Int, String)
    case code(language: String, text: String)
    case quote([MarkdownBlock])
    case item(indent: Int, marker: String, text: String)
    case table([[String]])
    case rule

    static func parse(_ source: String) -> [MarkdownBlock] {
        var blocks: [MarkdownBlock] = []
        var paragraph: [String] = []
        let lines = source.replacing("\r\n", with: "\n").components(separatedBy: "\n")
        var i = 0

        func flush() {
            if !paragraph.isEmpty { blocks.append(.paragraph(paragraph.joined(separator: "\n"))) }
            paragraph = []
        }

        while i < lines.count {
            let line = lines[i]
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            i += 1

            if let fence = fence(trimmed) {
                flush()
                let indent = line.prefix(while: \.isWhitespace).count
                var code: [String] = []
                while i < lines.count {
                    let next = lines[i]
                    i += 1
                    let end = next.trimmingCharacters(in: .whitespaces)
                    if end.count >= fence.count, end.allSatisfy({ $0 == fence.first }) { break }
                    code.append(String(next.dropFirst(min(indent, next.prefix(while: \.isWhitespace).count))))
                }
                let language = trimmed.dropFirst(fence.count).trimmingCharacters(in: .whitespaces)
                blocks.append(.code(language: language, text: code.joined(separator: "\n")))
            } else if trimmed.isEmpty {
                flush()
            } else if let level = heading(trimmed) {
                flush()
                blocks.append(.heading(level, trimmed.dropFirst(level).trimmingCharacters(in: CharacterSet(charactersIn: " #"))))
            } else if isRule(trimmed) {
                flush()
                blocks.append(.rule)
            } else if trimmed.hasPrefix(">") {
                flush()
                var quoted = [unquote(trimmed)]
                while i < lines.count, lines[i].trimmingCharacters(in: .whitespaces).hasPrefix(">") {
                    quoted.append(unquote(lines[i].trimmingCharacters(in: .whitespaces)))
                    i += 1
                }
                blocks.append(.quote(parse(quoted.joined(separator: "\n"))))
            } else if trimmed.contains("|"), i < lines.count, isTableRule(lines[i]) {
                flush()
                var rows = [cells(trimmed)]
                i += 1
                while i < lines.count, lines[i].contains("|"), !lines[i].trimmingCharacters(in: .whitespaces).isEmpty {
                    rows.append(cells(lines[i]))
                    i += 1
                }
                blocks.append(.table(rows))
            } else if let (marker, text) = item(trimmed) {
                flush()
                let spaces = line.prefix(while: \.isWhitespace).reduce(0) { $0 + ($1 == "\t" ? 4 : 1) }
                blocks.append(.item(indent: min(spaces / 2, 6), marker: marker, text: text))
            } else if paragraph.isEmpty, line.first?.isWhitespace == true, case .item(let indent, let marker, let text)? = blocks.last {
                // Goes on with the item above.
                blocks[blocks.count - 1] = .item(indent: indent, marker: marker, text: text + "\n" + trimmed)
            } else {
                paragraph.append(trimmed)
            }
        }
        flush()
        return blocks
    }

    private static func fence(_ line: String) -> String? {
        for mark in ["`", "~"] where line.hasPrefix(String(repeating: mark, count: 3)) {
            let fence = String(line.prefix { String($0) == mark })
            // Three backticks on one line can be code inside a sentence.
            return line.dropFirst(fence.count).contains("`") ? nil : fence
        }
        return nil
    }

    private static func heading(_ line: String) -> Int? {
        let level = line.prefix { $0 == "#" }.count
        return (1...6).contains(level) && line.dropFirst(level).first == " " ? level : nil
    }

    private static func isRule(_ line: String) -> Bool {
        let marks = line.filter { $0 != " " }
        return marks.count >= 3 && ["-", "*", "_"].contains { mark in marks.allSatisfy { String($0) == mark } }
    }

    private static func unquote(_ line: String) -> String {
        let rest = line.dropFirst()
        return String(rest.first == " " ? rest.dropFirst() : rest)
    }

    private static func isTableRule(_ line: String) -> Bool {
        line.contains("-") && line.contains("|") && line.allSatisfy { "|-: \t".contains($0) }
    }

    private static func cells(_ line: String) -> [String] {
        var line = line.trimmingCharacters(in: .whitespaces)
        if line.hasPrefix("|") { line.removeFirst() }
        if line.hasSuffix("|"), !line.hasSuffix("\\|") { line.removeLast() }
        return line.replacing("\\|", with: "\u{0}").components(separatedBy: "|")
            .map { $0.replacing("\u{0}", with: "|").trimmingCharacters(in: .whitespaces) }
    }

    private static func item(_ line: String) -> (String, String)? {
        guard let space = line.firstIndex(of: " ") else { return nil }
        let marker = line[..<space]
        var text = line[line.index(after: space)...].trimmingCharacters(in: .whitespaces)
        if ["-", "*", "+"].contains(marker) {
            for (box, sign) in [("[ ] ", "☐"), ("[x] ", "☑"), ("[X] ", "☑")] where text.hasPrefix(box) {
                text.removeFirst(box.count)
                return (sign, text)
            }
            return ("•", text)
        }
        guard let last = marker.last, last == "." || last == ")", marker.count <= 5, marker.dropLast().allSatisfy(\.isNumber), marker.count > 1
        else { return nil }
        return (marker.dropLast() + ".", text)
    }
}

struct MarkdownView: View, Equatable {
    let text: String

    var body: some View { MarkdownBlocks(blocks: MarkdownBlock.parse(text)) }
}

private struct MarkdownBlocks: View {
    let blocks: [MarkdownBlock]
    var isSecondary = false
    @Environment(\.dynamicTypeSize) private var size

    private enum Section {
        case prose([MarkdownBlock])
        case view(MarkdownBlock)
    }

    /// Everything between code and tables is one text, to be selected as one.
    private var sections: [Section] {
        var sections: [Section] = []
        for block in blocks {
            if !Prose.takes(block) {
                sections.append(.view(block))
            } else if case .prose(let above)? = sections.last {
                sections[sections.count - 1] = .prose(above + [block])
            } else {
                sections.append(.prose([block]))
            }
        }
        return sections
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(Array(sections.enumerated()), id: \.offset) { _, section in
                switch section {
                case .prose(let blocks): SelectableText(text: Prose.text(blocks, size: size, isSecondary: isSecondary))
                case .view(let block): view(block)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private func view(_ block: MarkdownBlock) -> some View {
        switch block {
        case .code(let language, let text):
            CodeBlock(language: language, text: text)
        case .quote(let blocks):
            AnyView(MarkdownBlocks(blocks: blocks, isSecondary: true))
                .foregroundStyle(.secondary)
                .padding(.leading, 12)
                .overlay(alignment: .leading) { Capsule().fill(.tint.opacity(0.5)).frame(width: 3) }
        case .table(let rows):
            ScrollView(.horizontal, showsIndicators: false) {
                Grid(alignment: .topLeading, horizontalSpacing: 18, verticalSpacing: 8) {
                    ForEach(Array(rows.enumerated()), id: \.offset) { index, row in
                        GridRow {
                            ForEach(Array(row.enumerated()), id: \.offset) { _, cell in
                                InlineMarkdown(cell).fontWeight(index == 0 ? .semibold : nil).frame(maxWidth: 280, alignment: .leading)
                            }
                        }
                        if index < rows.count - 1 { Divider() }
                    }
                }
                .padding(12)
            }
            .background(.quaternary.opacity(0.4), in: .rect(cornerRadius: 10))
        case .paragraph, .heading, .item, .rule:
            EmptyView()
        }
    }
}

private struct InlineMarkdown: View {
    let text: String
    init(_ text: String) { self.text = text }

    var body: some View {
        Text(styled).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
    }

    private var styled: AttributedString {
        var result = AttributedString(inlineMarkdown: text)
        for run in result.runs where run.inlinePresentationIntent?.contains(.code) == true {
            result[run.range].font = .callout.monospaced()
            result[run.range].backgroundColor = .secondary.opacity(0.15)
        }
        return result
    }
}

extension AttributedString {
    /// Emphasis, code, and links, with the line breaks as they are.
    init(inlineMarkdown text: String) {
        self = (try? AttributedString(
            markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace, failurePolicy: .returnPartiallyParsedIfPossible)))
            ?? AttributedString(text)
    }
}

struct CodeBlock: View {
    let language: String
    let text: String
    @State private var copied = false

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text(language.isEmpty ? "code" : language).font(.caption).foregroundStyle(.secondary)
                Spacer()
                Button(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc") {
                    Clipboard.copy(text)
                    copied = true
                    Task { try? await Task.sleep(for: .seconds(2)); copied = false }
                }
                .font(.caption).buttonStyle(.borderless)
            }
            .padding(.horizontal, 12).padding(.vertical, 7)
            Divider()
            ScrollView(.horizontal, showsIndicators: false) {
                Text(Highlighter.color(text)).font(.callout.monospaced()).textSelection(.enabled).padding(12)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .background(.quaternary.opacity(0.4), in: .rect(cornerRadius: 10))
    }
}

/// Colours that are right for most languages: comments, strings, numbers, and common keywords.
enum Highlighter {
    private static let pattern = try? NSRegularExpression(
        pattern: [
            ##"(?<comment>(?<![:\w])//[^\n]*|/\*[\s\S]*?\*/|(?<![^\s])#(?!\w*["{])[^\n]*)"##,
            ##"(?<string>"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|`[^`\n]*`)"##,
            ##"(?<keyword>\b(?:actor|and|as|async|await|break|case|catch|class|const|continue|def|defer|do|elif|else|enum|except|export|extends|extension|false|finally|fn|for|from|func|function|guard|if|impl|import|in|interface|is|lambda|let|match|mod|mut|nil|None|not|null|or|package|pass|private|protocol|pub|public|raise|return|self|static|struct|switch|this|throw|throws|trait|true|True|False|try|type|use|var|void|where|while|with|yield)\b)"##,
            ##"(?<number>\b\d[\d_.]*(?:x[0-9a-fA-F]+)?\b)"##,
        ].joined(separator: "|"))

    static func color(_ code: String) -> AttributedString {
        var result = AttributedString(code)
        // Long output is rarely read closely, and costs time.
        guard let pattern, code.utf16.count < 20_000 else { return result }
        for match in pattern.matches(in: code, range: NSRange(code.startIndex..., in: code)) {
            for (name, color) in [("comment", Color.secondary), ("string", .green), ("keyword", .blue), ("number", .orange)] {
                let range = match.range(withName: name)
                if range.location != NSNotFound, let range = Range(range, in: code), let target = Range(range, in: result) {
                    result[target].foregroundColor = color
                }
            }
        }
        return result
    }
}
