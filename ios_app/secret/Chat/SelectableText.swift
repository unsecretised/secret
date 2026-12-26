import SwiftUI

#if os(macOS)
typealias PlatformFont = NSFont
typealias PlatformColor = NSColor
#else
typealias PlatformFont = UIFont
typealias PlatformColor = UIColor
#endif

extension NSAttributedString.Key {
    /// The quotes a text is in, outermost first, each with a number of its own. A bar is drawn beside each.
    nonisolated static let quotes = NSAttributedString.Key("secret.quotes")
    /// An empty line that is drawn as a rule.
    nonisolated static let rule = NSAttributedString.Key("secret.rule")
}

/// Text in one native text view, so that a selection can go across paragraphs. SwiftUI's selection ends with each `Text`.
struct SelectableText {
    let text: NSAttributedString

    private func update(_ view: ProseView) {
        view.prose.barColor = PlatformColor(Color.brand).withAlphaComponent(0.5)
        guard !view.storage.isEqual(to: text) else { return }
        // An answer that is being written only grows, so what is selected in it stays where it is.
        let selection = view.selectedRange
        let keeps = selection.length > 0 && NSMaxRange(selection) <= text.length
            && (view.storage.string as NSString).substring(with: selection) == (text.string as NSString).substring(with: selection)
        view.storage.setAttributedString(text)
        view.selectedRange = keeps ? selection : NSRange(location: 0, length: 0)
    }

    private static func textKit() -> (NSTextStorage, ProseLayoutManager, NSTextContainer) {
        let storage = NSTextStorage()
        let layout = ProseLayoutManager()
        let container = NSTextContainer(size: CGSize(width: 0, height: CGFloat.greatestFiniteMagnitude))
        container.lineFragmentPadding = 0
        storage.addLayoutManager(layout)
        layout.addTextContainer(container)
        return (storage, layout, container)
    }

    private static func width(_ proposal: ProposedViewSize) -> CGFloat? {
        proposal.width.flatMap { $0.isFinite && $0 > 0 ? $0 : nil }
    }
}

#if os(macOS)
extension SelectableText: NSViewRepresentable {
    func makeNSView(context: Context) -> ProseView {
        let (storage, layout, container) = Self.textKit()
        let view = ProseView(storage: storage, prose: layout, container: container)
        view.isEditable = false
        view.isSelectable = true
        view.drawsBackground = false
        view.textContainerInset = .zero
        view.isVerticallyResizable = false
        view.isHorizontallyResizable = false
        container.widthTracksTextView = true
        view.linkTextAttributes = [.foregroundColor: NSColor(Color.brand), .cursor: NSCursor.pointingHand]
        return view
    }

    func updateNSView(_ view: ProseView, context: Context) { update(view) }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView view: ProseView, context: Context) -> CGSize? {
        view.size(width: Self.width(proposal))
    }
}

final class ProseView: NSTextView {
    // The text view does not keep its storage alive.
    let storage: NSTextStorage
    let prose: ProseLayoutManager

    init(storage: NSTextStorage, prose: ProseLayoutManager, container: NSTextContainer) {
        self.storage = storage
        self.prose = prose
        super.init(frame: .zero, textContainer: container)
    }

    required init?(coder: NSCoder) { nil }

    func size(width: CGFloat?) -> CGSize {
        guard let container = textContainer else { return .zero }
        let old = container.size
        container.size = CGSize(width: width ?? 100_000, height: .greatestFiniteMagnitude)
        prose.ensureLayout(for: container)
        let used = prose.usedRect(for: container)
        // SwiftUI may only have been asking. What is on the screen keeps its width.
        if frame.width > 0 { container.size = old }
        return CGSize(width: width ?? ceil(used.width), height: ceil(used.maxY))
    }

    /// As elsewhere on the Mac, only one text shows a selection.
    override func resignFirstResponder() -> Bool {
        let resigns = super.resignFirstResponder()
        if resigns { selectedRange = NSRange(location: 0, length: 0) }
        return resigns
    }
}
#else
extension SelectableText: UIViewRepresentable {
    func makeUIView(context: Context) -> ProseView {
        let (storage, layout, container) = Self.textKit()
        let view = ProseView(storage: storage, prose: layout, container: container)
        view.isEditable = false
        view.isSelectable = true
        view.isScrollEnabled = false
        view.backgroundColor = .clear
        view.textContainerInset = .zero
        view.linkTextAttributes = [.foregroundColor: UIColor(Color.brand)]
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        return view
    }

    func updateUIView(_ view: ProseView, context: Context) { update(view) }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView view: ProseView, context: Context) -> CGSize? {
        let width = Self.width(proposal)
        let size = view.sizeThatFits(CGSize(width: width ?? 100_000, height: .greatestFiniteMagnitude))
        return CGSize(width: width ?? ceil(size.width), height: ceil(size.height))
    }
}

final class ProseView: UITextView {
    let storage: NSTextStorage
    let prose: ProseLayoutManager

    init(storage: NSTextStorage, prose: ProseLayoutManager, container: NSTextContainer) {
        self.storage = storage
        self.prose = prose
        super.init(frame: .zero, textContainer: container)
    }

    required init?(coder: NSCoder) { nil }
}
#endif

/// Draws what text alone cannot show: the bars beside quotes, and rules.
nonisolated final class ProseLayoutManager: NSLayoutManager {
    var barColor = PlatformColor.gray

    override func drawBackground(forGlyphRange glyphs: NSRange, at origin: CGPoint) {
        super.drawBackground(forGlyphRange: glyphs, at: origin)
        guard let textStorage, let container = textContainers.first, let context = Self.context else { return }
        let all = NSRange(location: 0, length: textStorage.length)
        context.saveGState()
        defer { context.restoreGState() }

        var bars: [Int: (level: Int, range: NSRange)] = [:]
        textStorage.enumerateAttribute(.quotes, in: all) { value, range, _ in
            for (level, quote) in (value as? [Int] ?? []).enumerated() {
                bars[quote] = (level, bars[quote].map { NSUnionRange($0.range, range) } ?? range)
            }
        }
        context.setFillColor(barColor.cgColor)
        for bar in bars.values {
            let lines = glyphRange(forCharacterRange: bar.range, actualCharacterRange: nil)
            guard lines.length > 0, NSIntersectionRange(lines, glyphs).length > 0 else { continue }
            let rect = boundingRect(forGlyphRange: lines, in: container)
            let shape = CGRect(x: origin.x + CGFloat(bar.level) * Prose.quoteIndent, y: origin.y + rect.minY, width: 3, height: rect.height)
            context.addPath(CGPath(roundedRect: shape, cornerWidth: 1.5, cornerHeight: min(1.5, shape.height / 2), transform: nil))
            context.fillPath()
        }

        #if os(macOS)
        context.setFillColor(NSColor.separatorColor.cgColor)
        #else
        context.setFillColor(UIColor.separator.cgColor)
        #endif
        textStorage.enumerateAttribute(.rule, in: all) { value, range, _ in
            let line = glyphRange(forCharacterRange: range, actualCharacterRange: nil)
            guard value != nil, line.length > 0, NSIntersectionRange(line, glyphs).length > 0 else { return }
            let used = lineFragmentUsedRect(forGlyphAt: line.location, effectiveRange: nil)
            let style = textStorage.attribute(.paragraphStyle, at: range.location, effectiveRange: nil) as? NSParagraphStyle
            let indent = style?.headIndent ?? 0
            context.fill(CGRect(x: origin.x + indent, y: origin.y + used.maxY - 5, width: container.size.width - indent, height: 1))
        }
    }

    private static var context: CGContext? {
        #if os(macOS)
        NSGraphicsContext.current?.cgContext
        #else
        UIGraphicsGetCurrentContext()
        #endif
    }
}

/// Joins paragraphs, headings, lists, quotes, and rules into one text.
struct Prose {
    nonisolated static let quoteIndent: CGFloat = 15
    private static let spacing: CGFloat = 10

    let size: DynamicTypeSize
    private let result = NSMutableAttributedString()
    private var quotes: [Int] = []
    private var quoteCount = 0

    /// Whether a text can show it. Code and tables scroll sideways, so they are views of their own.
    nonisolated static func takes(_ block: MarkdownBlock) -> Bool {
        switch block {
        case .code, .table: false
        case .quote(let blocks): blocks.allSatisfy(takes)
        default: true
        }
    }

    static func text(_ blocks: [MarkdownBlock], size: DynamicTypeSize, isSecondary: Bool) -> NSAttributedString {
        var prose = Prose(size: size)
        prose.add(blocks, color: isSecondary ? secondary : primary)
        return prose.result
    }

    private init(size: DynamicTypeSize) { self.size = size }

    private mutating func add(_ blocks: [MarkdownBlock], color: PlatformColor) {
        for block in blocks {
            switch block {
            case .paragraph(let text):
                append(inline(text, font: font(.body), color: color))
            case .heading(let level, let text):
                let font = bold(font(level == 1 ? .title2 : level == 2 ? .title3 : .headline))
                let heading = inline(text, font: font, color: color)
                #if os(iOS)
                heading.addAttribute(.accessibilityTextHeadingLevel, value: level, range: NSRange(location: 0, length: heading.length))
                #endif
                append(heading, spacing: Self.spacing + 6)
            case .quote(let blocks):
                quoteCount += 1
                quotes.append(quoteCount)
                add(blocks, color: Self.secondary)
                quotes.removeLast()
            case .item(let indent, let marker, let text):
                let body = font(.body)
                let digits = PlatformFont.monospacedDigitSystemFont(ofSize: body.pointSize, weight: .regular)
                let line = NSMutableAttributedString(string: marker, attributes: [.font: digits, .foregroundColor: Self.secondary])
                let hang = max(14, ceil(line.size().width)) + 8
                line.append(NSAttributedString(string: "\t", attributes: [.font: body]))
                line.append(inline(text, font: body, color: color))
                append(line, indent: CGFloat(indent) * 14, hang: hang)
            case .rule:
                append(NSMutableAttributedString(string: "\u{A0}", attributes: [.font: PlatformFont.systemFont(ofSize: 8), .rule: true]))
            case .code, .table:
                break
            }
        }
    }

    private func append(_ text: NSMutableAttributedString, spacing: CGFloat = Self.spacing, indent: CGFloat = 0, hang: CGFloat = 0) {
        guard text.length > 0 else { return }
        let start = indent + CGFloat(quotes.count) * Self.quoteIndent
        let style = NSMutableParagraphStyle()
        style.firstLineHeadIndent = start + hang
        style.headIndent = start + hang
        let first = NSMutableParagraphStyle()
        first.firstLineHeadIndent = start
        first.headIndent = start + hang
        if hang > 0 { first.tabStops = [NSTextTab(textAlignment: .left, location: start + hang)] }
        if result.length > 0 {
            first.paragraphSpacingBefore = spacing
            // The end of the line above belongs to that line, but a code background or a link would reach to the edge with it.
            var end = result.attributes(at: result.length - 1, effectiveRange: nil)
            for key in [.backgroundColor, .link, .strikethroughStyle] as [NSAttributedString.Key] { end[key] = nil }
            result.append(NSAttributedString(string: "\n", attributes: end))
        }
        let all = NSRange(location: 0, length: text.length)
        text.addAttribute(.paragraphStyle, value: style, range: all)
        text.addAttribute(.paragraphStyle, value: first, range: (text.string as NSString).paragraphRange(for: NSRange(location: 0, length: 0)))
        if !quotes.isEmpty { text.addAttribute(.quotes, value: quotes, range: all) }
        result.append(text)
    }

    private func inline(_ text: String, font: PlatformFont, color: PlatformColor) -> NSMutableAttributedString {
        let result = NSMutableAttributedString()
        let parsed = AttributedString(inlineMarkdown: text)
        for run in parsed.runs {
            let intent = run.inlinePresentationIntent ?? []
            var traits = Self.traits(font)
            if intent.contains(.stronglyEmphasized) { traits.insert(Self.boldTrait) }
            if intent.contains(.emphasized) { traits.insert(Self.italicTrait) }
            var attributes: [NSAttributedString.Key: Any] = [.font: Self.font(font, traits), .foregroundColor: color]
            if intent.contains(.code) {
                let weight: PlatformFont.Weight = traits.contains(Self.boldTrait) ? .semibold : .regular
                attributes[.font] = PlatformFont.monospacedSystemFont(ofSize: font.pointSize - 1, weight: weight)
                attributes[.backgroundColor] = PlatformColor.gray.withAlphaComponent(0.15)
            }
            if intent.contains(.strikethrough) { attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
            if let link = run.link { attributes[.link] = link }
            result.append(NSAttributedString(string: String(parsed[run.range].characters), attributes: attributes))
        }
        return result
    }

    private func bold(_ font: PlatformFont) -> PlatformFont { Self.font(font, Self.traits(font).union(Self.boldTrait)) }

    #if os(macOS)
    private static let primary = NSColor.labelColor
    private static let secondary = NSColor.secondaryLabelColor
    private static let boldTrait = NSFontDescriptor.SymbolicTraits.bold
    private static let italicTrait = NSFontDescriptor.SymbolicTraits.italic

    private func font(_ style: NSFont.TextStyle) -> NSFont { .preferredFont(forTextStyle: style) }
    private static func traits(_ font: NSFont) -> NSFontDescriptor.SymbolicTraits { font.fontDescriptor.symbolicTraits }
    private static func font(_ font: NSFont, _ traits: NSFontDescriptor.SymbolicTraits) -> NSFont {
        traits == self.traits(font) ? font : NSFont(descriptor: font.fontDescriptor.withSymbolicTraits(traits), size: font.pointSize) ?? font
    }
    #else
    private static let primary = UIColor.label
    private static let secondary = UIColor.secondaryLabel
    private static let boldTrait = UIFontDescriptor.SymbolicTraits.traitBold
    private static let italicTrait = UIFontDescriptor.SymbolicTraits.traitItalic

    private func font(_ style: UIFont.TextStyle) -> UIFont {
        .preferredFont(forTextStyle: style, compatibleWith: UITraitCollection(preferredContentSizeCategory: UIContentSizeCategory(size)))
    }
    private static func traits(_ font: UIFont) -> UIFontDescriptor.SymbolicTraits { font.fontDescriptor.symbolicTraits }
    private static func font(_ font: UIFont, _ traits: UIFontDescriptor.SymbolicTraits) -> UIFont {
        guard traits != self.traits(font), let descriptor = font.fontDescriptor.withSymbolicTraits(traits) else { return font }
        return UIFont(descriptor: descriptor, size: font.pointSize)
    }
    #endif
}
