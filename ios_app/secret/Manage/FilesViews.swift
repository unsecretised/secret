import QuickLook
import SwiftUI
import UniformTypeIdentifiers

enum Files {
    static func icon(_ type: String) -> String {
        switch type {
        case let t where t.hasPrefix("image/"): "photo"
        case let t where t.hasPrefix("audio/"): "waveform"
        case let t where t.hasPrefix("video/"): "film"
        case let t where t.hasPrefix("text/html"): "globe"
        case let t where t.hasPrefix("text/"): "doc.text"
        case let t where t.contains("pdf"): "doc.richtext"
        case let t where t.contains("zip") || t.contains("tar"): "doc.zipper"
        case let t where t.contains("json") || t.contains("script"): "curlybraces"
        default: "doc"
        }
    }

    static func read(_ url: URL) throws -> Data {
        let isScoped = url.startAccessingSecurityScopedResource()
        defer { if isScoped { url.stopAccessingSecurityScopedResource() } }
        return try Data(contentsOf: url)
    }
}

struct FilesView: View {
    @Environment(AppModel.self) private var app
    @State private var search = ""
    @State private var query = ""
    @State private var isImporting = false
    @State private var isUploading = false

    var body: some View {
        ResourceList("/v1/artifacts", query: ["search": query.isEmpty ? nil : query], empty: Empty("No files", "folder", "What you upload and what the assistant makes appears here.")) {
            StorageRow()
        } row: { (file: Artifact) in
            NavigationLink { FileView(id: file.id).navigationTitle(file.name) } label: {
                Row(file.name, "\(file.sizeBytes.bytes) · \(file.updatedAt.relative)", icon: Files.icon(file.mediaType)) {
                    if file.version > 1 { Text("v\(file.version)").font(.caption).foregroundStyle(.secondary) }
                }
            }
            .deletable(app, "Delete “\(file.name)”?", message: "All its versions are deleted.", path: "/v1/artifacts/\(file.id)")
        }
        .searchable(text: $search, prompt: "Search files")
        .task(id: search) {
            try? await Task.sleep(for: .milliseconds(300))
            if !Task.isCancelled { query = search.trimmingCharacters(in: .whitespaces) }
        }
        .toolbar { if isUploading { ProgressView().controlSize(.small) } else { Button("Upload", systemImage: "plus") { isImporting = true } } }
        .fileImporter(isPresented: $isImporting, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            app.perform {
                isUploading = true
                defer { isUploading = false }
                for url in try result.get() { _ = try await app.api.upload(try Files.read(url), query: ["name": url.lastPathComponent]) }
            }
        }
    }

    private struct StorageRow: View {
        @Environment(AppModel.self) private var app
        @State private var storage: Storage?

        var body: some View {
            Group {
                if let storage {
                    ProgressView(value: min(Double(storage.usedBytes), Double(storage.limitBytes)), total: max(Double(storage.limitBytes), 1)) {
                        Text("\(storage.usedBytes.bytes) of \(storage.limitBytes.bytes) used").font(.subheadline)
                    }
                }
            }
            .task(id: app.revision) { storage = try? await app.api.get("/v1/storage") }
        }
    }
}

private struct FileView: View {
    let id: String
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var preview: URL?
    @State private var isImporting = false
    @State private var isRenaming = false
    @State private var name = ""
    @State private var sharing: Artifact?

    private var path: String { "/v1/artifacts/\(id)" }

    var body: some View {
        Loading {
            async let file: Artifact = app.api.get(path)
            async let versions: Page<ArtifactVersion> = app.api.get(path + "/versions")
            return try await (file, versions.items)
        } content: { file, versions in
            Form {
                Section {
                    AsyncButton("Open", systemImage: "eye") { preview = try await app.api.download(path + "/content", name: file.name) }
                    Button("Share a Link…", systemImage: "link") { sharing = file }
                    Button("Upload a New Version…", systemImage: "arrow.up.doc") { isImporting = true }
                    Button("Rename…", systemImage: "pencil") { name = file.name; isRenaming = true }
                }
                Section {
                    LabeledContent("Type", value: file.mediaType)
                    LabeledContent("Size", value: file.sizeBytes.bytes)
                    LabeledContent("Made", value: file.createdAt.full)
                    LabeledContent("Profile", value: app.profileName(file.profileId) ?? "None")
                    if let chat = file.chatId { Button("Open the Chat It Is From") { app.open(.chat(chat)) } }
                }
                Section("Versions") {
                    ForEach(versions) { version in
                        Row("Version \(version.version)", "\(version.createdAt.full) · \(version.sizeBytes.bytes) · by \(version.author == "assistant" ? "the assistant" : "you")") {
                            Menu("Version", systemImage: "ellipsis.circle") {
                                Button("Open", systemImage: "eye") {
                                    app.perform { preview = try await app.api.download(path + "/content", ["version": String(version.version)], name: file.name) }
                                }
                                if version.version != file.version {
                                    Button("Go Back to This", systemImage: "arrow.uturn.backward") {
                                        app.perform { try await app.api.call("POST", path + "/restore", ["version": .int(version.version)]) }
                                    }
                                }
                            }
                            .labelStyle(.iconOnly).menuStyle(.button).buttonStyle(.borderless).fixedSize()
                        }
                    }
                }
                Section {
                    Button("Delete", systemImage: "trash", role: .destructive) {
                        app.confirm("Delete “\(file.name)”?", "All its versions are deleted.") {
                            try await app.api.call("DELETE", path)
                            dismiss()
                        }
                    }
                }
            }
            .formStyle(.grouped)
        }
        .quickLookPreview($preview)
        .sheet(item: $sharing) { ShareEditor(file: $0) }
        .fileImporter(isPresented: $isImporting, allowedContentTypes: [.item]) { result in
            app.perform { _ = try await app.api.upload(try Files.read(try result.get()), "PUT", path + "/content") }
        }
        .alert("Rename File", isPresented: $isRenaming) {
            TextField("Name", text: $name).verbatimInput()
            Button("Rename") { app.perform { try await app.api.call("PATCH", path, ["name": .string(name)]) } }
            Button("Cancel", role: .cancel) {}
        }
    }
}

// MARK: Shared links

struct SharesView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        ResourceList("/v1/shares", empty: Empty("No shared links", "link", "Share a chat or a file from its menu.")) { (share: ShareLinkItem) in
            NavigationLink { ShareDetail(share: share).navigationTitle(share.name) } label: {
                Row(share.name, details(share), icon: share.artifactId == nil ? "bubble.left" : "doc", isDimmed: !share.active) {
                    if share.hasPassword { Image(systemName: "lock.fill").foregroundStyle(.secondary) }
                }
            }
            .deletable(app, "Stop sharing “\(share.name)”?", message: "The link stops working. What it shows stays.", button: "Stop Sharing", path: "/v1/shares/\(share.id)")
        }
    }

    private func details(_ share: ShareLinkItem) -> String {
        let uses = share.maxUses.map { "\(share.uses) of \($0) uses" } ?? "\(share.uses) uses"
        return [share.active ? nil : "No longer works", uses, share.expiresAt.map { "until \($0.full)" }].compactMap(\.self).joined(separator: " · ")
    }

    private struct ShareDetail: View {
        let share: ShareLinkItem
        @Environment(AppModel.self) private var app

        var body: some View {
            if share.artifactId == nil {
                Loading { try await app.api.get("/v1/shares/\(share.id)/content") as SharedChat } content: { SharedChatView(chat: $0) }
            } else {
                Form {
                    LabeledContent("File", value: share.name)
                    if let version = share.artifactVersion { LabeledContent("Version", value: String(version)) }
                    LabeledContent("Shared", value: share.createdAt.full)
                    LabeledContent("Downloads", value: String(share.uses))
                }
                .formStyle(.grouped)
            }
        }
    }
}

private struct SharedChatView: View {
    let chat: SharedChat

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                Text(chat.title).font(.title2.bold())
                ForEach(Array(chat.messages.enumerated()), id: \.offset) { _, line in
                    VStack(alignment: .leading, spacing: 6) {
                        Text(line.role == "user" ? "You" : "Assistant").font(.caption.bold()).foregroundStyle(.tint)
                        MarkdownView(text: line.text)
                    }
                }
            }
            .padding().frame(maxWidth: 800, alignment: .leading).frame(maxWidth: .infinity)
        }
    }
}

/// Makes a link to a chat or a file for anyone who has it.
struct ShareEditor: View {
    var chatID: String?
    var artifactID: String?
    let name: String
    @Environment(AppModel.self) private var app
    @State private var expires = true
    @State private var end = Date.now.addingTimeInterval(7 * 86400)
    @State private var isLimited = false
    @State private var uses = 10
    @State private var password = ""
    @State private var link: String?
    @State private var preview: SharedChat?

    init(chatID: String, name: String) {
        self.chatID = chatID
        self.name = name
    }

    init(file: Artifact) {
        artifactID = file.id
        name = file.name
    }

    var body: some View {
        if let link {
            OneTimeSecret(title: "Link", note: "Anyone who has it can see “\(name)”. The link is shown only now.", value: link)
        } else {
            EditorSheet(title: "Share “\(name)”", action: "Create Link", canSave: password.isEmpty || password.count >= 8) {
                let share: ShareLinkItem = try await app.api.send("POST", "/v1/shares", [
                    "chat_id": .of(chatID), "artifact_id": .of(artifactID), "expires_at": .of(expires ? end : nil),
                    "max_uses": .of(isLimited ? uses : nil), "password": .nonEmpty(password),
                ])
                link = share.url
                return link == nil
            } fields: {
                Section {
                    Toggle("Expires", isOn: $expires)
                    if expires { DatePicker("On", selection: $end, in: Date.now...) }
                    Toggle("Limit how often", isOn: $isLimited)
                    if isLimited { Stepper("\(uses) times", value: $uses, in: 1...10_000) }
                    SecureField("Password", text: $password, prompt: Text("None"))
                } footer: {
                    Text(chatID == nil ? "Later versions of the file are not shown." : "A copy of the chat’s text is shared as it is now, without thinking, tools, or files.")
                }
                if let chatID {
                    Section {
                        if let preview {
                            DisclosureGroup("What others will see") { SharedChatView(chat: preview).frame(height: 320) }
                        } else {
                            ProgressView().task { preview = try? await app.api.get("/v1/chats/\(chatID)/share-preview") }
                        }
                    }
                }
            }
        }
    }
}
