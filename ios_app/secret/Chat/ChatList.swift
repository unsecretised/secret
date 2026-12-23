import AppIntents
import SwiftUI

/// Finds and lists chats. The container decides what list they are part of:
/// the whole screen on iPhone, the sidebar on the Mac.
struct ChatList<Container: View>: View {
    @ViewBuilder let container: (ChatSections) -> Container

    @Environment(AppModel.self) private var app
    @State private var chats: [Chat] = []
    @State private var cursor: String?
    @State private var search = ""
    @State private var hits: [SearchHit]?
    @State private var filter = ChatFilter()
    @State private var isLoaded = false
    @State private var error: String?

    private struct Key: Hashable { let filter: ChatFilter; let revision, chatRevision: Int }

    var body: some View {
        @Bindable var app = app
        container(ChatSections(chats: chats, hits: hits, isFiltered: filter != ChatFilter(), cursor: cursor, more: { await load(after: cursor) }))
            .overlay {
                #if os(iOS)
                if chats.isEmpty, hits == nil {
                    if let error {
                        ContentUnavailableView("Couldn’t load", systemImage: "wifi.exclamationmark", description: Text(error))
                    } else if !isLoaded {
                        ProgressView()
                    } else {
                        ContentUnavailableView(
                            filter.archived ? "No archived chats" : "No chats", systemImage: "bubble.left.and.bubble.right",
                            description: Text("What you talk about with your assistant appears here."))
                            .allowsHitTesting(false)
                    }
                }
                #endif
                if let hits, hits.isEmpty { ContentUnavailableView.search(text: search).allowsHitTesting(false) }
            }
            .searchable(text: $search, isPresented: $app.isSearching, placement: placement, prompt: "Search chats")
            .toolbar {
                ToolbarItem(placement: .automatic) {
                    Menu("Filter", systemImage: filter == ChatFilter() ? "line.3.horizontal.decrease" : "line.3.horizontal.decrease.circle.fill") {
                        Toggle("Archived", systemImage: "archivebox", isOn: $filter.archived)
                        ProfilePicker(none: "All profiles", selection: $filter.profile)
                    }
                }
            }
            .refreshable { await load(after: nil) }
            .task(id: Key(filter: filter, revision: app.revision, chatRevision: app.chatRevision)) { await load(after: nil) }
            .task(id: search) {
                let words = search.trimmingCharacters(in: .whitespaces)
                guard !words.isEmpty else {
                    hits = nil
                    return
                }
                try? await Task.sleep(for: .milliseconds(250))
                guard !Task.isCancelled else { return }
                do {
                    let page: Page<SearchHit> = try await app.api.get("/v1/chats/search", ["q": words, "limit": "50"])
                    hits = page.items
                } catch { if !error.isCancellation { app.alert = error.localizedDescription } }
            }
    }

    private var placement: SearchFieldPlacement {
        #if os(macOS)
        .sidebar
        #else
        .automatic
        #endif
    }

    private func load(after start: String?) async {
        let isDefault = filter == ChatFilter() && start == nil
        if !isLoaded, isDefault, let cached: Page<Chat> = Cache.load("chats") { chats = cached.items }
        do {
            var query: Query = ["archived": filter.archived ? "true" : "false", "profile_id": filter.profile, "cursor": start]
            // Keep as many as were shown, so that a refresh does not shorten the list.
            if start == nil { query["limit"] = String(min(max(chats.count, 50), 200)) }
            let data = try await app.api.data("GET", "/v1/chats", query)
            let page: Page<Chat> = try API.decode(data)
            if isDefault {
                Cache.save(data, "chats")
                SecretShortcuts.updateAppShortcutParameters()
            }
            chats = start == nil ? page.items : chats + page.items
            cursor = page.nextCursor
            error = nil
        } catch {
            guard !error.isCancellation else { return }
            self.error = error.localizedDescription
        }
        isLoaded = true
    }
}

struct ChatFilter: Hashable {
    var archived = false
    var profile: String?
}

struct ChatSections: View {
    let chats: [Chat]
    let hits: [SearchHit]?
    let isFiltered: Bool
    let cursor: String?
    let more: () async -> Void

    var body: some View {
        if let hits {
            Section("Results") {
                ForEach(hits) { hit in
                    ChatLink(id: hit.chatId) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(hit.title).lineLimit(1)
                            hit.excerpt.reduce(Text("")) { text, piece in
                                Text("\(text)\(piece.matched ? Text(piece.text).bold().foregroundStyle(.tint) : Text(piece.text))")
                            }
                            .font(.subheadline).foregroundStyle(.secondary).lineLimit(2)
                        }
                    }
                }
            }
        } else {
            let pinned = chats.filter(\.pinned)
            if !pinned.isEmpty { Section("Pinned") { ForEach(pinned) { ChatRow(chat: $0) } } }
            ForEach(groups, id: \.title) { group in
                Section(group.title) { ForEach(group.chats) { ChatRow(chat: $0) } }
            }
            if let cursor { ProgressView().frame(maxWidth: .infinity).task(id: cursor) { await more() } }
        }
    }

    private var groups: [(title: String, chats: [Chat])] {
        let calendar = Calendar.current
        let today = calendar.startOfDay(for: .now)
        var result: [(title: String, chats: [Chat])] = []
        for chat in chats where !chat.pinned {
            let days = calendar.dateComponents([.day], from: calendar.startOfDay(for: chat.updatedAt), to: today).day ?? 0
            let title =
                switch days {
                case ...0: "Today"
                case 1: "Yesterday"
                case ..<7: "This Week"
                case ..<30: "This Month"
                default: "Earlier"
                }
            if result.last?.title == title { result[result.count - 1].chats.append(chat) } else { result.append((title, [chat])) }
        }
        return result
    }
}

/// Opens a chat: pushes it on iPhone, selects it on the Mac.
private struct ChatLink<Label: View>: View {
    let id: String
    var chat: Chat?
    @ViewBuilder let label: Label
    @Environment(AppModel.self) private var app

    var body: some View {
        #if os(macOS)
        label.tag(Place.chat(id))
        #else
        NavigationLink(value: app.store(for: id, chat: chat)) { label }
        #endif
    }
}

private struct ChatRow: View {
    let chat: Chat
    @Environment(AppModel.self) private var app
    @State private var isRenaming = false
    @State private var name = ""

    private var needsYou: Bool {
        app.needsYou(in: chat.id)
    }

    var body: some View {
        ChatLink(id: chat.id, chat: chat) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(chat.title.isEmpty ? "Untitled" : chat.title).lineLimit(1)
                    #if os(iOS)
                    Text([app.profileName(chat.profileId), chat.updatedAt.relative].compactMap(\.self).joined(separator: " · "))
                        .font(.subheadline).foregroundStyle(.secondary)
                    #endif
                }
                Spacer(minLength: 4)
                if app.store(for: chat.id, chat: chat).isAnswering { ProgressView().controlSize(.mini) }
                if needsYou { Image(systemName: "hand.raised.fill").foregroundStyle(.orange).accessibilityLabel("Waits for you") }
                if !chat.memory { Image(systemName: "eye.slash").foregroundStyle(.secondary).accessibilityLabel("No memory") }
            }
        }
        .swipeActions(edge: .leading) {
            Button(chat.pinned ? "Unpin" : "Pin", systemImage: chat.pinned ? "pin.slash" : "pin") { change(["pinned": .bool(!chat.pinned)]) }
                .tint(.brand)
        }
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            Button("Delete", systemImage: "trash", action: delete).tint(.red)
            Button(chat.archived ? "Unarchive" : "Archive", systemImage: "archivebox") { change(["archived": .bool(!chat.archived)]) }
        }
        .contextMenu {
            Button("Rename", systemImage: "pencil") { name = chat.title; isRenaming = true }
            Button(chat.pinned ? "Unpin" : "Pin", systemImage: chat.pinned ? "pin.slash" : "pin") { change(["pinned": .bool(!chat.pinned)]) }
            Button(chat.archived ? "Unarchive" : "Archive", systemImage: "archivebox") { change(["archived": .bool(!chat.archived)]) }
            Divider()
            Button("Delete", systemImage: "trash", role: .destructive, action: delete)
        }
        .alert("Rename Chat", isPresented: $isRenaming) {
            TextField("Title", text: $name)
            Button("Rename") { change(["title": .string(name)]) }
            Button("Cancel", role: .cancel) {}
        }
    }

    private func change(_ changes: JSON) {
        app.perform { try await app.store(for: chat.id, chat: chat).change(changes) }
    }

    private func delete() {
        app.confirm("Delete “\(chat.title)”?", "The chat is deleted for good.") {
            try await app.api.call("DELETE", "/v1/chats/\(chat.id)")
            app.forget(chat: chat.id)
        }
    }
}
