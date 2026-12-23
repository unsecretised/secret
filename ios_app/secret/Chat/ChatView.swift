import SwiftUI

struct ChatView: View {
    @Bindable var store: ChatStore
    @Environment(AppModel.self) private var app
    @State private var position = ScrollPosition(edge: .bottom)
    @State private var isAtBottom = true
    @State private var sheet: ChatSheet?
    @State private var isRenaming = false
    @State private var name = ""

    /// What this chat waits for. When it changes, the answer may go on.
    private var waiting: Set<String> {
        Set(app.approvals.filter { $0.chatId == store.id }.map(\.id) + app.questions.filter { $0.chatId == store.id }.map(\.id))
    }

    var body: some View {
        Group {
            if store.id == nil, !store.isSending {
                NewChatOptions(store: store)
            } else if !store.isLoaded {
                if let error = store.error {
                    ContentUnavailableView {
                        Label("Couldn’t load", systemImage: "wifi.exclamationmark")
                    } description: { Text(error) } actions: { Button("Try Again") { Task { await store.load() } } }
                } else {
                    ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            } else {
                transcript
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            Composer(store: store)
                .frame(maxWidth: 800)
                .padding(.horizontal, 12)
                .padding(.bottom, 8)
        }
        .backdrop()
        .navigationTitle(store.title)
        .inlineTitle()
        .toolbar { if store.id != nil { ToolbarItem(placement: .primaryAction) { menu } } }
        .task { await store.load() }
        .onAppear { store.viewers += 1 }
        .onDisappear {
            store.viewers -= 1
            // A new chat is shown by another view once it has its first message. Speaking goes on.
            Task {
                try? await Task.sleep(for: .milliseconds(500))
                if store.viewers == 0 { Voice.shared.leave(store) }
            }
        }
        .onChange(of: waiting) { old, new in if new.count < old.count { Task { await store.resume() } } }
        .errorAlert(store.isLoaded ? $store.error : .constant(nil))
        .sheet(item: $sheet) { $0.content(store) }
        .alert("Rename Chat", isPresented: $isRenaming) {
            TextField("Title", text: $name)
            Button("Rename") { app.perform { try await store.change(["title": .string(name)]) } }
            Button("Cancel", role: .cancel) {}
        }
    }

    private var transcript: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 22) {
                if store.isStale {
                    Label("Saved copy. Your server can’t be reached.", systemImage: "wifi.slash")
                        .font(.footnote).foregroundStyle(.secondary).frame(maxWidth: .infinity)
                }
                let last = store.messages.last { !$0.isUser }?.id
                ForEach(store.messages) { message in
                    MessageView(message: message, live: message.id == last ? store.live : nil, store: store, sheet: $sheet)
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            .frame(maxWidth: 800)
            .frame(maxWidth: .infinity)
        }
        .defaultScrollAnchor(.bottom, for: .initialOffset)
        .defaultScrollAnchor(isAtBottom ? .bottom : nil, for: .sizeChanges)
        .scrollPosition($position)
        .scrollDismissesKeyboard(.interactively)
        .onScrollGeometryChange(for: Bool.self) { geometry in
            geometry.visibleRect.maxY >= geometry.contentSize.height - 60
        } action: { _, atBottom in
            isAtBottom = atBottom
        }
        .onChange(of: store.messages.count) { old, new in
            if new > old, old > 0 { withAnimation { position.scrollTo(edge: .bottom) } }
        }
        .overlay(alignment: .bottom) {
            if !isAtBottom {
                Button("Scroll to the end", systemImage: "arrow.down") { withAnimation { position.scrollTo(edge: .bottom) } }
                    .labelStyle(.iconOnly).buttonStyle(.glass).buttonBorderShape(.circle).padding(.bottom, 10)
            }
        }
    }

    private var menu: some View {
        Menu("Chat", systemImage: "ellipsis") {
            if let chat = store.chat, let id = store.id {
                Picker("Model", systemImage: "cpu", selection: Binding(
                    get: { chat.modelId }, set: { model in app.perform { try await store.change(["model_id": .of(model)]) } })
                ) {
                    Text("Default").tag(String?.none)
                    ForEach(app.chatModels) { Text($0.name).tag(Optional($0.id)) }
                }
                .pickerStyle(.menu)
                if let profile = app.profileName(chat.profileId) { Text("Profile: \(profile)") }
                Divider()
                Button("Rename", systemImage: "pencil") { name = chat.title; isRenaming = true }
                Button(chat.pinned ? "Unpin" : "Pin", systemImage: chat.pinned ? "pin.slash" : "pin") {
                    app.perform { try await store.change(["pinned": .bool(!chat.pinned)]) }
                }
                Button(chat.archived ? "Unarchive" : "Archive", systemImage: "archivebox") {
                    app.perform { try await store.change(["archived": .bool(!chat.archived)]) }
                }
                Divider()
                Button("Share a Link…", systemImage: "link") { sheet = .share }
                Menu("Export", systemImage: "square.and.arrow.down") {
                    Button("Markdown") { sheet = .export("markdown") }
                    Button("JSON") { sheet = .export("json") }
                }
                Divider()
                Button("Tool Permissions", systemImage: "hand.raised") { sheet = .permissions }
                Button("Chat Settings", systemImage: "gearshape") { sheet = .settings }
                Button("Commands", systemImage: "terminal") { sheet = .commands }
                Divider()
                Button("Delete", systemImage: "trash", role: .destructive) {
                    app.confirm("Delete “\(chat.title)”?", "The chat is deleted for good.") {
                        try await app.api.call("DELETE", "/v1/chats/\(id)")
                        app.forget(chat: id)
                        app.chatRevision += 1
                    }
                }
            }
        }
    }
}

enum ChatSheet: Identifiable {
    case share, permissions, settings, commands
    case export(String)
    case memories(Message)
    case edit(Message)

    var id: String {
        switch self {
        case .share: "share"
        case .permissions: "permissions"
        case .settings: "settings"
        case .commands: "commands"
        case .export(let format): "export-\(format)"
        case .memories(let message): "memories-\(message.id)"
        case .edit(let message): "edit-\(message.id)"
        }
    }

    @ViewBuilder func content(_ store: ChatStore) -> some View {
        let id = store.id ?? ""
        switch self {
        case .share: ShareEditor(chatID: id, name: store.title)
        case .permissions: SheetPage("Tool Permissions") { ToolPermissionsView(chatID: id) }
        case .settings: SheetPage("Chat Settings") { SettingsView(chatID: id) }
        case .commands: SheetPage("Commands") { CommandsView(chatID: id) }
        case .export(let format): ExportView(store: store, format: format)
        case .memories(let message): SheetPage("Used Memories") { UsedMemoriesView(messageID: message.id) }
        case .edit(let message): EditMessageView(store: store, message: message)
        }
    }
}

/// A screen that can also be shown in a sheet.
struct SheetPage<Content: View>: View {
    let title: String
    let content: Content
    @Environment(\.dismiss) private var dismiss

    init(_ title: String, @ViewBuilder content: () -> Content) {
        self.title = title
        self.content = content()
    }

    var body: some View {
        NavigationStack {
            content
                .navigationTitle(title)
                .inlineTitle()
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
        }
        .sheetSize()
    }
}

private struct NewChatOptions: View {
    @Bindable var store: ChatStore
    @Environment(AppModel.self) private var app

    var body: some View {
        ScrollView {
            VStack(spacing: 22) {
                Image(systemName: "sparkles").font(.system(size: 42)).foregroundStyle(.tint).padding(.top, 60)
                Text("What can I do for you?").font(.title2.bold())
                VStack(spacing: 0) {
                    row("Profile", "person.crop.rectangle.stack") { ProfilePicker(none: "None", selection: $store.profileID) }
                    Divider().padding(.leading, 44)
                    row("Model", "cpu") { ModelPicker(selection: $store.nextModel) }
                    Divider().padding(.leading, 44)
                    row("No memory", "eye.slash") { Toggle("No memory", isOn: $store.noMemory) }
                }
                .background(.quaternary.opacity(0.4), in: .rect(cornerRadius: 16))
                .frame(maxWidth: 420)
                if store.noMemory {
                    Text("This chat neither reads nor writes memory, not even your rules.")
                        .font(.footnote).foregroundStyle(.secondary).multilineTextAlignment(.center)
                }
            }
            .padding(.horizontal, 24)
            .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
    }

    private func row<Control: View>(_ title: String, _ icon: String, @ViewBuilder control: () -> Control) -> some View {
        HStack {
            Image(systemName: icon).foregroundStyle(.tint).frame(width: 24)
            Text(title)
            Spacer()
            control().labelsHidden()
        }
        .padding(.horizontal, 12)
        .frame(minHeight: 46)
    }
}

private struct EditMessageView: View {
    let store: ChatStore
    let message: Message
    @State private var text: String

    init(store: ChatStore, message: Message) {
        self.store = store
        self.message = message
        _text = State(initialValue: message.text)
    }

    var body: some View {
        EditorSheet(title: "Edit Message", action: "Send", canSave: !text.isEmpty || !message.attachments.isEmpty) {
            Task { await store.edit(message, text: text) }
            return true
        } fields: {
            Section { TextArea(prompt: "Message", text: $text, minHeight: 160) } footer: {
                Text("The old message and what followed it stay available as another version.")
            }
        }
    }
}

private struct UsedMemoriesView: View {
    let messageID: String

    var body: some View {
        ResourceList(
            "/v1/messages/\(messageID)/memories",
            empty: Empty("Nothing used", "brain", "The assistant was given nothing from memory for this answer.")
        ) { (memory: UsedMemory) in
            VStack(alignment: .leading, spacing: 4) {
                Label(memory.title ?? memory.kind.capitalized, systemImage: Memories.icon(memory.kind)).font(.headline)
                Text(memory.text).font(.callout).foregroundStyle(.secondary).textSelection(.enabled)
            }
        }
    }
}

private struct ExportView: View {
    let store: ChatStore
    let format: String
    @Environment(AppModel.self) private var app

    var body: some View {
        SheetPage("Export") {
            Loading {
                try await app.api.download(
                    "/v1/chats/\(store.id ?? "")/export", ["format": format], name: "\(store.title).\(format == "json" ? "json" : "md")")
            } content: { file in
                VStack(spacing: 20) {
                    Image(systemName: "doc.text").font(.system(size: 48)).foregroundStyle(.tint)
                    Text(file.lastPathComponent).font(.headline).multilineTextAlignment(.center)
                    ShareLink(item: file) { Label("Save or Share", systemImage: "square.and.arrow.up") }.buttonStyle(.borderedProminent)
                }
                .padding()
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }
}
