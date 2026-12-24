#if os(macOS)
import SwiftUI

/// The Mac's message box. SwiftUI's text field neither scrolls nor takes Shift-Return there, and its text editor does not scroll with the wheel.
/// It fills the space it is given. Typing anywhere in the window goes to it, unless another text field has the focus.
struct MessageEditor: NSViewRepresentable {
    @Binding var text: String
    let label: String
    /// Takes the focus whenever this changes.
    let focusRequests: Int
    /// Up, down, Tab, and Escape. Returns whether the key was used.
    let move: (KeyEquivalent) -> Bool
    let send: () -> Void
    let attach: ([URL]) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeNSView(context: Context) -> NSScrollView {
        let editor = EditorView(frame: .zero)
        editor.delegate = context.coordinator
        editor.isRichText = false
        editor.importsGraphics = false
        editor.allowsUndo = true
        editor.drawsBackground = false
        editor.font = .preferredFont(forTextStyle: .body)
        editor.textColor = .labelColor
        editor.textContainerInset = .zero
        editor.textContainer?.lineFragmentPadding = 0
        editor.textContainer?.widthTracksTextView = true
        editor.isVerticallyResizable = true
        editor.isHorizontallyResizable = false
        editor.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: .greatestFiniteMagnitude)
        editor.autoresizingMask = .width
        let scroll = EditorScrollView()
        scroll.drawsBackground = false
        scroll.documentView = editor
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let editor = scroll.documentView as? EditorView else { return }
        context.coordinator.parent = self
        editor.attach = attach
        editor.setAccessibilityLabel(label)
        if editor.string != text {
            // Undoing earlier typing makes no sense in a replaced text.
            editor.breakUndoCoalescing()
            if let storage = editor.textStorage { editor.undoManager?.removeAllActions(withTarget: storage) }
            editor.string = text
            editor.moveToEndOfDocument(nil)
        }
        if context.coordinator.focusRequests != focusRequests {
            context.coordinator.focusRequests = focusRequests
            editor.focus()
        }
    }

    static func dismantleNSView(_ scroll: NSScrollView, coordinator: Coordinator) { (scroll.documentView as? EditorView)?.stopListening() }

    final class Coordinator: NSObject, NSTextViewDelegate {
        var parent: MessageEditor
        var focusRequests = 0
        init(_ parent: MessageEditor) { self.parent = parent }

        func textDidChange(_ notification: Notification) {
            if let editor = notification.object as? NSTextView { parent.text = editor.string }
        }

        func textView(_ editor: NSTextView, doCommandBy command: Selector) -> Bool {
            switch command {
            case #selector(NSResponder.insertNewline(_:)):
                // Return sends; with Shift or Option it starts a new line.
                if NSApp.currentEvent?.modifierFlags.isDisjoint(with: [.shift, .option]) == false {
                    editor.insertNewlineIgnoringFieldEditor(nil)
                } else {
                    parent.send()
                }
                return true
            case #selector(NSResponder.moveUp(_:)): return parent.move(.upArrow)
            case #selector(NSResponder.moveDown(_:)): return parent.move(.downArrow)
            case #selector(NSResponder.cancelOperation(_:)): return parent.move(.escape)
            case #selector(NSResponder.insertTab(_:)):
                if !parent.move(.tab) { editor.window?.selectNextKeyView(nil) }
                return true
            case #selector(NSResponder.insertBacktab(_:)):
                editor.window?.selectPreviousKeyView(nil)
                return true
            default: return false
            }
        }
    }
}

private final class EditorScrollView: NSScrollView {
    /// Keeps the cursor in view when the box grows or shrinks.
    override func setFrameSize(_ size: NSSize) {
        let changes = size != frame.size
        super.setFrameSize(size)
        if changes, let editor = documentView as? NSTextView { editor.scrollRangeToVisible(editor.selectedRange()) }
    }
}

private final class EditorView: NSTextView {
    var attach: ([URL]) -> Void = { _ in }
    private var monitor: Any?
    private var wantsFocus = false

    func focus() {
        if let window { window.makeFirstResponder(self) } else { wantsFocus = true }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        stopListening()
        guard window != nil else { return }
        if wantsFocus {
            wantsFocus = false
            focus()
        }
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            // The window then hands the key to the editor, so that dead keys and input methods work too.
            if let self, self.shouldTake(event) {
                self.focus()
                self.moveToEndOfDocument(nil)
            }
            return event
        }
    }

    func stopListening() {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
    }

    private func shouldTake(_ event: NSEvent) -> Bool {
        guard let window, event.window === window, window.attachedSheet == nil, !AppLock.shared.isCovering,
            event.modifierFlags.isDisjoint(with: [.command, .control]), (window.firstResponder as? NSTextView)?.isEditable != true
        else { return false }
        // Space, Return, arrows, and the like keep their meaning for lists, buttons, and scrolling. A dead key has no characters yet.
        guard let first = event.characters?.unicodeScalars.first else { return true }
        return !CharacterSet.whitespacesAndNewlines.union(.controlCharacters).contains(first) && !(0xF700...0xF8FF).contains(first.value)
    }

    // Files are attached. The text view would insert their paths.
    private func files(_ info: NSDraggingInfo) -> [URL] {
        info.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
    }
    override func draggingEntered(_ info: NSDraggingInfo) -> NSDragOperation { files(info).isEmpty ? super.draggingEntered(info) : .copy }
    override func draggingUpdated(_ info: NSDraggingInfo) -> NSDragOperation { files(info).isEmpty ? super.draggingUpdated(info) : .copy }
    override func prepareForDragOperation(_ info: NSDraggingInfo) -> Bool { files(info).isEmpty ? super.prepareForDragOperation(info) : true }
    override func performDragOperation(_ info: NSDraggingInfo) -> Bool {
        let urls = files(info)
        guard !urls.isEmpty else { return super.performDragOperation(info) }
        attach(urls)
        return true
    }
}
#endif
