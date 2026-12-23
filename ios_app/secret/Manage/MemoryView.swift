import SwiftUI

enum Memories {
    static func icon(_ kind: String) -> String {
        switch kind {
        case "fact": "lightbulb"
        case "document": "doc.text"
        case "chat": "bubble.left"
        case "soul": "heart"
        case "rules": "list.bullet.clipboard"
        default: "brain"
        }
    }
}

/// What the assistant remembers, for everyone or for one profile.
struct MemoryView: View {
    @Environment(AppModel.self) private var app
    @State private var profileID: String?
    private let isFixed: Bool
    @State private var filter = Filter.all
    @State private var search = ""
    @State private var isAdding = false

    private enum Filter: String, CaseIterable { case all = "All", fact = "Facts", document = "Documents", retired = "Retired" }

    init(profileID: String? = nil) {
        _profileID = State(initialValue: profileID)
        isFixed = profileID != nil
    }

    private var words: String { search.trimmingCharacters(in: .whitespaces) }

    var body: some View {
        Group {
            if words.isEmpty {
                ResourceList(
                    "/v1/memories",
                    query: ["profile_id": profileID, "retired": filter == .retired ? "true" : "false",
                            "kind": filter == .fact ? "fact" : filter == .document ? "document" : nil],
                    empty: Empty("", "", "")
                ) {
                    Section {
                        if !isFixed { ProfilePicker(title: "Memory of", none: "Everyone (global)", selection: $profileID) }
                        NavigationLink { CoreMemoryView(kind: "soul", profileID: profileID) } label: { Label("Personality", systemImage: "heart") }
                        NavigationLink { CoreMemoryView(kind: "rules", profileID: profileID) } label: { Label("Rules", systemImage: "list.bullet.clipboard") }
                        IndexRow()
                    }
                    Picker("Show", selection: $filter) { ForEach(Filter.allCases, id: \.self) { Text($0.rawValue) } }
                        .pickerStyle(.segmented).labelsHidden()
                } row: { (memory: Memory) in
                    NavigationLink { MemoryDetail(id: memory.id) } label: {
                        Row(memory.title ?? memory.text, memory.title == nil ? details(memory) : "\(memory.text)\n\(details(memory))",
                            icon: Memories.icon(memory.kind), isDimmed: memory.retiredAt != nil)
                    }
                    .deletable(app, "Delete this memory?", path: "/v1/memories/\(memory.id)")
                }
            } else {
                MemorySearch(words: words, profileID: profileID)
            }
        }
        .searchable(text: $search, prompt: "Search as the assistant does")
        .toolbar { Button("Add", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { MemoryEditor(memory: nil, profileID: profileID) }
    }

    private func details(_ memory: Memory) -> String {
        [memory.author == "agent" ? "By the assistant" : "By you", memory.updatedAt.relative, memory.lastUsedAt.map { "used \($0.relative)" }]
            .compactMap(\.self).joined(separator: " · ")
    }

    private struct IndexRow: View {
        @Environment(AppModel.self) private var app
        @State private var index: MemoryIndex?

        var body: some View {
            LabeledContent("Search index") {
                if let index {
                    Text(index.modelId == nil && index.preparingModelId == nil ? "By words only" : "\(index.indexed.formatted()) of \(index.pieces.formatted())")
                } else { ProgressView().controlSize(.small) }
            }
            .task(id: app.revision) { index = try? await app.api.get("/v1/memories/index") }
        }
    }
}

private struct MemorySearch: View {
    let words: String
    let profileID: String?
    @Environment(AppModel.self) private var app
    @State private var hits: [MemoryHit]?

    var body: some View {
        List(hits ?? [], id: \.self) { hit in
            VStack(alignment: .leading, spacing: 4) {
                Label(hit.title ?? hit.source.capitalized, systemImage: Memories.icon(hit.source)).font(.subheadline.weight(.medium))
                Text(hit.text).lineLimit(6)
                HStack {
                    Text(hit.createdAt.relative).foregroundStyle(.secondary)
                    if let chat = hit.chatId { Button("Open Chat") { app.open(.chat(chat)) }.buttonStyle(.borderless) }
                }
                .font(.caption)
            }
        }
        .overlay {
            if let hits { if hits.isEmpty { ContentUnavailableView.search(text: words) } } else { ProgressView() }
        }
        .task(id: words + (profileID ?? "")) {
            try? await Task.sleep(for: .milliseconds(300))
            guard !Task.isCancelled else { return }
            do {
                hits = (try await app.api.get("/v1/memories/search", ["q": words, "profile_id": profileID, "limit": "30"]) as Page<MemoryHit>).items
            } catch { if !error.isCancellation { hits = []; app.alert = error.localizedDescription } }
        }
    }
}

private struct MemoryDetail: View {
    let id: String
    @Environment(AppModel.self) private var app
    @State private var editing: Memory?

    var body: some View {
        Loading { try await app.api.get("/v1/memories/\(id)") as Memory } content: { memory in
            Form {
                if memory.retiredAt != nil {
                    Section {
                        Label(memory.replacedBy == nil ? "Forgotten. It is no longer recalled." : "Replaced by a newer memory.", systemImage: "archivebox")
                        AsyncButton("Bring Back") {
                            try await app.api.call("POST", "/v1/memories/\(id)/restore")
                            app.changed()
                        }
                    }
                }
                Section { Text(memory.text).textSelection(.enabled) }
                Section {
                    LabeledContent("Saved by", value: memory.author == "agent" ? "The assistant" : "You")
                    LabeledContent("Profile", value: app.profileName(memory.profileId) ?? "Global")
                    LabeledContent("Made", value: memory.createdAt.full)
                    LabeledContent("Changed", value: memory.updatedAt.full)
                    LabeledContent("Last used", value: memory.lastUsedAt?.full ?? "Never")
                    LabeledContent("Length", value: "\(memory.characters.formatted()) characters")
                    if let chat = memory.sourceChatId { Button("Open the Chat It Came From") { app.open(.chat(chat)) } }
                }
            }
            .formStyle(.grouped)
            .navigationTitle(memory.title ?? memory.kind.capitalized)
            .toolbar { Button("Edit") { editing = memory } }
        }
        .sheet(item: $editing) { MemoryEditor(memory: $0, profileID: $0.profileId) }
    }
}

private struct MemoryEditor: View {
    let memory: Memory?
    @Environment(AppModel.self) private var app
    @State private var profileID: String?
    @State private var isDocument: Bool
    @State private var title: String
    @State private var text: String
    @State private var replaces = false

    init(memory: Memory?, profileID: String?) {
        self.memory = memory
        _profileID = State(initialValue: profileID)
        _isDocument = State(initialValue: memory?.kind == "document")
        _title = State(initialValue: memory?.title ?? "")
        _text = State(initialValue: memory?.text ?? "")
    }

    var body: some View {
        EditorSheet(title: memory == nil ? "New Memory" : "Edit Memory", canSave: !text.isEmpty && (!isDocument || !title.isEmpty)) {
            var body: [String: JSON] = ["text": .string(text)]
            if isDocument { body["title"] = .string(title) }
            if let memory, !replaces {
                try await app.api.call("PATCH", "/v1/memories/\(memory.id)", .object(body))
            } else {
                if let memory { body["replaces"] = .string(memory.id) } else { body["profile_id"] = .of(profileID) }
                try await app.api.call("POST", "/v1/memories", .object(body))
            }
            return true
        } fields: {
            Section {
                if memory == nil {
                    Picker("Kind", selection: $isDocument) { Text("Fact").tag(false); Text("Document").tag(true) }
                    ProfilePicker(none: "Global", selection: $profileID)
                }
                if isDocument { TextField("Title", text: $title) }
            }
            Section("Text") { TextArea(prompt: isDocument ? "The document" : "Something to remember", text: $text, minHeight: 180) }
            if memory != nil {
                Section { Toggle("Keep the old text", isOn: $replaces) } footer: { Text("Saves this as a new memory that takes the old one’s place.") }
            }
        }
    }
}

/// The personality or the rules, which are part of every prompt.
private struct CoreMemoryView: View {
    let kind: String
    let profileID: String?
    @Environment(AppModel.self) private var app
    @State private var text = ""
    @State private var saved: CoreMemory?
    @State private var error: String?
    @State private var showsVersions = false

    private var stored: String { (kind == "soul" ? saved?.soul : saved?.rules) ?? "" }

    var body: some View {
        Form {
            if let error { Section { Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.red) } }
            Section {
                TextArea(prompt: kind == "soul" ? "Who the assistant is" : "What it should always do", text: $text, minHeight: 280).disabled(saved == nil)
            } footer: {
                VStack(alignment: .leading, spacing: 6) {
                    Text(kind == "soul"
                        ? "A profile’s personality replaces the global one. Leave it empty to use the one below it, or the built-in one."
                        : "A profile’s rules are added to the global ones.")
                    if let saved { Text("About \(saved.tokens.formatted()) of \(saved.tokenLimit.formatted()) tokens used, together with the \(kind == "soul" ? "rules" : "personality").") }
                }
            }
        }
        .formStyle(.grouped)
        .navigationTitle(kind == "soul" ? "Personality" : "Rules")
        .toolbar {
            ToolbarItem(placement: .automatic) { Button("History", systemImage: "clock.arrow.circlepath") { showsVersions = true } }
            ToolbarItem(placement: .confirmationAction) {
                AsyncButton("Save") {
                    try await app.api.call("PUT", "/v1/core-memory/\(kind)", ["text": .string(text)], query: ["profile_id": profileID])
                    try await load()
                }
                .disabled(saved == nil || text == stored)
            }
        }
        .task {
            do {
                try await load()
                text = stored
            } catch { if !error.isCancellation { self.error = error.localizedDescription } }
        }
        .sheet(isPresented: $showsVersions) {
            SheetPage("History") { Versions(kind: kind, profileID: profileID) { text = $0; showsVersions = false } }
        }
    }

    private func load() async throws { saved = try await app.api.get("/v1/core-memory", ["profile_id": profileID]) }

    private struct Versions: View {
        let kind: String
        let profileID: String?
        let use: (String) -> Void

        var body: some View {
            ResourceList("/v1/core-memory/versions", query: ["profile_id": profileID], empty: Empty("No versions", "clock", "Every change is kept here.")) {
                (version: CoreMemoryVersion) in
                // The server lists both kinds together.
                if version.kind == kind {
                    DisclosureGroup {
                        Text(version.text.isEmpty ? "Empty" : version.text).font(.callout).textSelection(.enabled)
                        Button("Use This Text") { use(version.text) }
                    } label: { Row(version.createdAt.full, version.author == "agent" ? "By the assistant" : "By you") }
                }
            }
        }
    }
}
