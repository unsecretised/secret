import SwiftUI

/// A saved text that `/snippets` puts into the message box.
nonisolated struct Snippet: Codable, Identifiable, Hashable, Sendable {
    var id = UUID()
    var name = ""
    var text = ""

    var title: String {
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        return name.isEmpty ? String((text.split(whereSeparator: \.isNewline).first ?? "Untitled").prefix(40)) : name
    }
}

/// Kept on this device, and synced through iCloud to your others.
@Observable final class SnippetStore {
    static let shared = SnippetStore()
    private static let key = "snippets"

    var snippets: [Snippet] { didSet { if !isPulling { save() } } }

    @ObservationIgnored private let cloud = NSUbiquitousKeyValueStore.default
    @ObservationIgnored private var isPulling = false

    private init() {
        let local = Self.decode(UserDefaults.standard.data(forKey: Self.key))
        let remote = Self.decode(cloud.data(forKey: Self.key))
        snippets = remote ?? local ?? []
        if remote == nil, let local, !local.isEmpty { save() }
        NotificationCenter.default.addObserver(
            forName: NSUbiquitousKeyValueStore.didChangeExternallyNotification, object: cloud, queue: .main
        ) { [weak self] _ in MainActor.assumeIsolated { self?.pull() } }
        cloud.synchronize()
    }

    private func pull() {
        guard let data = cloud.data(forKey: Self.key), let remote = Self.decode(data), remote != snippets else { return }
        isPulling = true
        snippets = remote
        isPulling = false
        UserDefaults.standard.set(data, forKey: Self.key)
    }

    private func save() {
        guard let data = try? JSONEncoder().encode(snippets) else { return }
        UserDefaults.standard.set(data, forKey: Self.key)
        cloud.set(data, forKey: Self.key)
    }

    private static func decode(_ data: Data?) -> [Snippet]? { data.flatMap { try? JSONDecoder().decode([Snippet].self, from: $0) } }

    /// Those with a matching name first.
    func matching(_ words: String) -> [Snippet] {
        let words = words.trimmingCharacters(in: .whitespaces)
        guard !words.isEmpty else { return snippets }
        let named = snippets.filter { $0.title.localizedCaseInsensitiveContains(words) }
        return named + snippets.filter { !named.contains($0) && $0.text.localizedCaseInsensitiveContains(words) }
    }
}

struct SnippetsView: View {
    @State private var editing: Snippet?
    private var store: SnippetStore { .shared }

    var body: some View {
        List {
            ForEach(store.snippets) { snippet in
                Button { editing = snippet } label: { Row(snippet.title, snippet.text.oneLine) }
                    .buttonStyle(.plain)
                    .contextMenu {
                        Button("Delete", systemImage: "trash", role: .destructive) { store.snippets.removeAll { $0.id == snippet.id } }
                    }
            }
            .onDelete { store.snippets.remove(atOffsets: $0) }
            .onMove { store.snippets.move(fromOffsets: $0, toOffset: $1) }
        }
        .overlay {
            if store.snippets.isEmpty {
                ContentUnavailableView("No snippets", systemImage: "text.quote", description: Text("Save texts you use often. Type /snippets in a message to insert one."))
            }
        }
        .toolbar { ToolbarItem(placement: .primaryAction) { Button("Add", systemImage: "plus") { editing = Snippet() } } }
        .sheet(item: $editing) { SnippetEditor(snippet: $0) }
    }
}

private struct SnippetEditor: View {
    @State var snippet: Snippet

    var body: some View {
        EditorSheet(title: "Snippet", canSave: !snippet.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty) {
            let store = SnippetStore.shared
            if let index = store.snippets.firstIndex(where: { $0.id == snippet.id }) { store.snippets[index] = snippet } else { store.snippets.append(snippet) }
            return true
        } fields: {
            Section { TextField("Name", text: $snippet.name) }
            Section { TextArea(prompt: "Text", text: $snippet.text, minHeight: 160) }
        }
    }
}

nonisolated extension String {
    var oneLine: String { split(whereSeparator: \.isWhitespace).joined(separator: " ") }
}
