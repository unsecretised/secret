import SwiftUI

// Building blocks that most screens are made of.

/// A button that works in the background, shows that it does, and says if it failed.
struct AsyncButton<Content: View>: View {
    var role: ButtonRole?
    let action: () async throws -> Void
    @ViewBuilder let label: Content

    @State private var isRunning = false
    @State private var error: String?

    init(role: ButtonRole? = nil, action: @escaping () async throws -> Void, @ViewBuilder label: () -> Content) {
        self.role = role
        self.action = action
        self.label = label()
    }

    var body: some View {
        Button(role: role) {
            isRunning = true
            Task {
                do { try await action() } catch { if !error.isCancellation { self.error = error.localizedDescription } }
                isRunning = false
            }
        } label: {
            label.opacity(isRunning ? 0.3 : 1).overlay { if isRunning { ProgressView().controlSize(.small) } }
        }
        .disabled(isRunning)
        .errorAlert($error)
    }
}

extension AsyncButton where Content == Text {
    init(_ title: String, role: ButtonRole? = nil, action: @escaping () async throws -> Void) {
        self.init(role: role, action: action) { Text(title) }
    }
}

extension AsyncButton where Content == Label<Text, Image> {
    init(_ title: String, systemImage: String, role: ButtonRole? = nil, action: @escaping () async throws -> Void) {
        self.init(role: role, action: action) { Label(title, systemImage: systemImage) }
    }
}

extension View {
    func errorAlert(_ message: Binding<String?>) -> some View {
        alert(
            "That didn’t work", isPresented: Binding(get: { message.wrappedValue != nil }, set: { if !$0 { message.wrappedValue = nil } }),
            presenting: message.wrappedValue
        ) { _ in
            Button("OK", role: .cancel) {}
        } message: { Text($0) }
    }

    /// Adds deleting, after asking, by swipe and context menu.
    func deletable(_ app: AppModel, _ title: String, message: String = "This cannot be undone.", button: String = "Delete",
                   path: String, query: Query = [:]) -> some View {
        let ask = { app.confirm(title, message, button: button) { try await app.api.call("DELETE", path, query: query) } }
        return swipeActions(edge: .trailing, allowsFullSwipe: false) {
            Button(button, systemImage: "trash", action: ask).tint(.red)
        }
        .contextMenu { Button(button, systemImage: "trash", role: .destructive, action: ask) }
    }
}

/// Loads one thing and shows it, or why it could not be loaded.
struct Loading<Value: Sendable, Content: View>: View {
    let load: () async throws -> Value
    @ViewBuilder let content: (Value) -> Content

    @Environment(AppModel.self) private var app
    @State private var value: Value?
    @State private var error: String?

    var body: some View {
        Group {
            if let value {
                content(value)
            } else if let error {
                ContentUnavailableView {
                    Label("Couldn’t load", systemImage: "wifi.exclamationmark")
                } description: {
                    Text(error)
                } actions: {
                    Button("Try Again") { Task { await refresh() } }
                }
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task(id: app.revision) { await refresh() }
        .refreshable { await refresh() }
    }

    private func refresh() async {
        do {
            value = try await load()
            error = nil
        } catch {
            if !error.isCancellation { self.error = error.localizedDescription }
        }
    }
}

struct Empty {
    let title: String
    let icon: String
    let text: String
    init(_ title: String, _ icon: String, _ text: String) { (self.title, self.icon, self.text) = (title, icon, text) }
}

/// A list of anything the server returns in pages.
struct ResourceList<Item: Decodable & Identifiable & Sendable, Header: View, Row: View>: View {
    let path: String
    var query: Query = [:]
    let empty: Empty
    @ViewBuilder let header: Header
    @ViewBuilder let row: (Item) -> Row

    @Environment(AppModel.self) private var app
    @State private var items: [Item] = []
    @State private var cursor: String?
    @State private var isLoaded = false
    @State private var error: String?

    private struct Key: Hashable { let path: String; let query: Query; let revision: Int }

    init(_ path: String, query: Query = [:], empty: Empty, @ViewBuilder header: () -> Header,
         @ViewBuilder row: @escaping (Item) -> Row) {
        (self.path, self.query, self.empty, self.header, self.row) = (path, query, empty, header(), row)
    }

    var body: some View {
        List {
            header
            if let error {
                Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.red)
            }
            ForEach(items) { row($0) }
            if let cursor {
                ProgressView().frame(maxWidth: .infinity).task(id: cursor) { await load(after: cursor) }
            }
        }
        .overlay {
            if !isLoaded, error == nil {
                ProgressView()
            } else if isLoaded, items.isEmpty, error == nil {
                ContentUnavailableView(empty.title, systemImage: empty.icon, description: Text(empty.text))
                    .allowsHitTesting(false)
            }
        }
        .refreshable { await load(after: nil) }
        .task(id: Key(path: path, query: query, revision: app.revision)) { await load(after: nil) }
    }

    private func load(after start: String?) async {
        var query = query
        if let start { query["cursor"] = start }
        do {
            let page: Page<Item> = try await app.api.get(path, query)
            items = start == nil ? page.items : items + page.items
            cursor = page.nextCursor
            error = nil
        } catch {
            guard !error.isCancellation else { return }
            self.error = error.localizedDescription
            cursor = nil
        }
        isLoaded = true
    }
}

extension ResourceList where Header == EmptyView {
    init(_ path: String, query: Query = [:], empty: Empty, @ViewBuilder row: @escaping (Item) -> Row) {
        self.init(path, query: query, empty: empty, header: { EmptyView() }, row: row)
    }
}

/// A form in a sheet, with Cancel and Save.
struct EditorSheet<Fields: View>: View {
    let title: String
    var action = "Save"
    var canSave = true
    /// Return false to keep the sheet open, such as to show something only once.
    let save: () async throws -> Bool
    @ViewBuilder let fields: Fields

    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var isSaving = false
    @State private var error: String?

    var body: some View {
        NavigationStack {
            Form {
                if let error {
                    Section { Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.red) }
                }
                fields
            }
            .formStyle(.grouped)
            .disabled(isSaving)
            .navigationTitle(title)
            .inlineTitle()
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    if isSaving { ProgressView().controlSize(.small) } else { Button(action) { run() }.disabled(!canSave) }
                }
            }
        }
        .sheetSize()
        .interactiveDismissDisabled(isSaving)
    }

    private func run() {
        isSaving = true
        Task {
            do {
                let isDone = try await save()
                app.changed()
                if isDone { dismiss() }
            } catch {
                if !error.isCancellation { self.error = error.localizedDescription }
            }
            isSaving = false
        }
    }
}

/// Text that the server shows only once.
struct OneTimeSecret: View {
    let title: String
    let note: String
    let value: String
    @Environment(\.dismiss) private var dismiss
    @State private var copied = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text(value).font(.callout.monospaced()).textSelection(.enabled)
                    Button(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc") {
                        Clipboard.copy(value)
                        copied = true
                    }
                    ShareLink(item: value)
                } footer: { Text(note) }
            }
            .formStyle(.grouped)
            .navigationTitle(title)
            .inlineTitle()
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .sheetSize(width: 460, height: 360)
        .interactiveDismissDisabled()
    }
}

/// A larger field for prose or code.
struct TextArea: View {
    let prompt: String
    @Binding var text: String
    var isCode = false
    var minHeight: CGFloat = 120

    var body: some View {
        TextEditor(text: $text)
            .font(isCode ? .callout.monospaced() : .body)
            .modifier(CodeInput(isOn: isCode))
            .scrollContentBackground(.hidden)
            .frame(minHeight: minHeight)
            .overlay(alignment: .topLeading) {
                if text.isEmpty {
                    Text(prompt).foregroundStyle(.tertiary).padding(.top, 8).padding(.leading, 5).allowsHitTesting(false)
                }
            }
            .accessibilityLabel(prompt)
    }

    private struct CodeInput: ViewModifier {
        let isOn: Bool
        func body(content: Content) -> some View { if isOn { content.verbatimInput() } else { content } }
    }
}

/// A coloured word for a state.
struct StatePill: View {
    let state: String

    private var color: Color {
        switch state {
        case "running", "queued", "started", "sent", "connected": .brand
        case "complete", "ended", "done", "active", "approved": .green
        case "waiting", "pending", "skipped": .orange
        case "failed", "timed_out", "interrupted", "denied", "suspended", "rejected": .red
        default: .secondary
        }
    }

    var body: some View {
        Text(state.replacing("_", with: " ").capitalized)
            .font(.caption.weight(.medium))
            .foregroundStyle(color)
            .padding(.horizontal, 7)
            .padding(.vertical, 2)
            .background(color.opacity(0.14), in: .capsule)
    }
}

/// Title, detail, and an optional icon: the usual list row.
struct Row<Trailing: View>: View {
    let title: String
    var detail: String?
    var icon: String?
    var isDimmed = false
    @ViewBuilder let trailing: Trailing

    init(_ title: String, _ detail: String? = nil, icon: String? = nil, isDimmed: Bool = false, @ViewBuilder trailing: () -> Trailing) {
        (self.title, self.detail, self.icon, self.isDimmed, self.trailing) = (title, detail, icon, isDimmed, trailing())
    }

    var body: some View {
        HStack(spacing: 12) {
            if let icon { Image(systemName: icon).foregroundStyle(.tint).frame(width: 24) }
            VStack(alignment: .leading, spacing: 2) {
                Text(title).lineLimit(2)
                if let detail, !detail.isEmpty {
                    Text(detail).font(.subheadline).foregroundStyle(.secondary).lineLimit(3)
                }
            }
            Spacer(minLength: 8)
            trailing
        }
        .opacity(isDimmed ? 0.55 : 1)
        .contentShape(.rect)
    }
}

extension Row where Trailing == EmptyView {
    init(_ title: String, _ detail: String? = nil, icon: String? = nil, isDimmed: Bool = false) {
        self.init(title, detail, icon: icon, isDimmed: isDimmed) { EmptyView() }
    }
}

struct CodeBox: View {
    let text: String
    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            Text(text).font(.caption.monospaced()).textSelection(.enabled).padding(10)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 8))
    }
}

// MARK: Pickers

struct ProfilePicker: View {
    var title = "Profile"
    var none = "Every profile"
    @Binding var selection: String?
    @Environment(AppModel.self) private var app

    var body: some View {
        Picker(title, selection: $selection) {
            Text(none).tag(String?.none)
            ForEach(app.profiles) { Text($0.name).tag(Optional($0.id)) }
        }
    }
}

struct ModelPicker: View {
    var title = "Model"
    var none = "Default"
    @Binding var selection: String?
    @Environment(AppModel.self) private var app

    var body: some View {
        Picker(title, selection: $selection) {
            Text(none).tag(String?.none)
            if let selection, !app.chatModels.contains(where: { $0.id == selection }) {
                Text(app.modelName(selection) ?? "Unavailable model").tag(Optional(selection))
            }
            ForEach(app.chatModels) { Text($0.name).tag(Optional($0.id)) }
        }
    }
}

struct ChatPicker: View {
    @Binding var selection: String?
    @Environment(AppModel.self) private var app
    @State private var chats: [Chat] = []

    var body: some View {
        Picker("Chat", selection: $selection) {
            Text("A new one each time").tag(String?.none)
            if let selection, !chats.contains(where: { $0.id == selection }) { Text("Current chat").tag(Optional(selection)) }
            ForEach(chats) { Text($0.title).tag(Optional($0.id)) }
        }
        .task { chats = ((try? await app.api.get("/v1/chats", ["limit": "50"])) as Page<Chat>?)?.items ?? [] }
    }
}

/// Names and values that are kept encrypted, such as API keys.
struct SecretsEditor: View {
    struct Entry: Identifiable { let id = UUID(); var name = ""; var value = "" }
    let title: String
    let stored: [String]
    @Binding var entries: [Entry]
    @Binding var replaces: Bool

    static func json(_ entries: [Entry]) -> JSON {
        .object(Dictionary(entries.filter { !$0.name.isEmpty }.map { ($0.name, .string($0.value)) }, uniquingKeysWith: { $1 }))
    }

    var body: some View {
        Section {
            if !stored.isEmpty {
                LabeledContent("Stored", value: stored.joined(separator: ", "))
                Toggle("Replace them", isOn: $replaces)
            }
            if stored.isEmpty || replaces {
                ForEach($entries) { $entry in
                    HStack {
                        TextField("Name", text: $entry.name).verbatimInput()
                        SecureField("Value", text: $entry.value)
                        Button("Remove", systemImage: "minus.circle") { entries.removeAll { $0.id == entry.id } }
                            .labelStyle(.iconOnly).buttonStyle(.borderless).foregroundStyle(.red)
                    }
                    .labelsHidden()
                }
                Button("Add", systemImage: "plus") { entries.append(.init()) }
            }
        } header: { Text(title) } footer: { Text("Kept encrypted. The server never shows the values again.") }
    }
}

extension Date {
    /// "5 min ago", or the date if that was a while ago.
    var relative: String {
        timeIntervalSinceNow > -7 * 86400
            ? formatted(.relative(presentation: .named, unitsStyle: .abbreviated)) : formatted(date: .abbreviated, time: .omitted)
    }
    var full: String { formatted(date: .abbreviated, time: .shortened) }
}

extension Int {
    var bytes: String { formatted(.byteCount(style: .file)) }
}
