import QuickLook
import SwiftUI

struct MessageView: View {
    let message: Message
    /// Set while this answer is being written.
    let live: LiveAnswer?
    let store: ChatStore
    @Binding var sheet: ChatSheet?
    @Environment(AppModel.self) private var app

    private var parts: [Part] {
        if let live, !live.parts.isEmpty { return live.parts }
        return message.parts
    }

    var body: some View {
        if message.isUser { userMessage } else { answer }
    }

    // MARK: Yours

    private var userMessage: some View {
        VStack(alignment: .trailing, spacing: 6) {
            ForEach(Array(message.attachments.enumerated()), id: \.offset) { _, part in AttachmentView(part: part) }
            ForEach(Array(message.parts.filter { $0.type == "notice" }.enumerated()), id: \.offset) { _, part in NoticeView(text: part.text ?? "") }
            if !message.text.isEmpty {
                Text(message.text)
                    .textSelection(.enabled)
                    .foregroundStyle(Color.onBrand)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(Color.brand, in: .rect(cornerRadius: 18))
                    .contextMenu {
                        Button("Copy", systemImage: "doc.on.doc") { Clipboard.copy(message.text) }
                        Button("Edit", systemImage: "pencil") { sheet = .edit(message) }.disabled(store.isAnswering)
                        Button("Branch from Here", systemImage: "arrow.triangle.branch") { Task { await store.branch(from: message) } }
                    }
            }
            VersionSwitcher(message: message, store: store)
        }
        .padding(.leading, 48)
        .frame(maxWidth: .infinity, alignment: .trailing)
    }

    // MARK: The assistant's

    private var answer: some View {
        let outputs = Dictionary(
            parts.filter { $0.type == "tool_output" }.compactMap { part in part.id.map { ($0, part) } }, uniquingKeysWith: { $1 })
        let files = madeFiles
        return VStack(alignment: .leading, spacing: 12) {
            ForEach(Array(parts.enumerated()), id: \.offset) { index, part in
                switch part.type {
                case "text": MarkdownView(text: part.text ?? "").equatable()
                case "thinking": ThinkingView(text: part.text ?? "", isActive: live != nil && index == parts.count - 1)
                case "tool_call":
                    ToolCallView(call: part, output: part.id.flatMap { outputs[$0] }, isLive: live != nil, chatID: store.id)
                    ForEach(part.id.flatMap { files[$0] } ?? [], id: \.self) { AttachmentView(part: $0, showsSave: true) }
                case "attachment": AttachmentView(part: part)
                case "notice": NoticeView(text: part.text ?? "")
                default: EmptyView()
                }
            }
            if let live {
                if live.status != "waiting" { WorkingView(note: live.note, hasText: !live.parts.isEmpty) }
            } else {
                if let problem {
                    Label(problem, systemImage: "exclamationmark.triangle.fill").font(.callout)
                        .foregroundStyle(message.status == "failed" ? .red : .secondary)
                }
                footer
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// What each tool call made. A file that was changed again is only shown where it was changed last.
    private var madeFiles: [String: [Part]] {
        var seen = Set<String>()
        var files: [String: [Part]] = [:]
        for output in parts.reversed() {
            guard let call = output.id else { continue }
            let made = output.madeFiles.filter { seen.insert($0.id ?? "").inserted }
            if !made.isEmpty { files[call] = made }
        }
        return files
    }

    private var problem: String? {
        switch message.status {
        case "failed": message.error ?? "The answer failed."
        case "interrupted": "The server stopped while writing this."
        case "stopped": "Stopped."
        default: nil
        }
    }

    private var footer: some View {
        HStack(spacing: 14) {
            Button("Copy", systemImage: "doc.on.doc") { Clipboard.copy(message.text) }
            Menu("Regenerate", systemImage: "arrow.clockwise") {
                Button("Same Model") { Task { await store.regenerate(message) } }
                Section("With") {
                    ForEach(app.chatModels) { model in Button(model.name) { Task { await store.regenerate(message, model: model.id) } } }
                }
            } primaryAction: {
                Task { await store.regenerate(message) }
            }
            .menuIndicator(.hidden)
            .disabled(store.isAnswering)
            Menu("More", systemImage: "ellipsis") {
                Button("Branch from Here", systemImage: "arrow.triangle.branch") { Task { await store.branch(from: message) } }
                Button("Used Memories", systemImage: "brain") { sheet = .memories(message) }
                ShareLink(item: message.text)
                Section("Details") { ForEach(details, id: \.self) { Text($0) } }
            }
            .menuIndicator(.hidden)
            VersionSwitcher(message: message, store: store)
            Spacer()
            Text([message.model, message.tokensPerSecond.map { "\($0.formatted(.number.precision(.fractionLength(0)))) tok/s" }]
                .compactMap(\.self).joined(separator: " · "))
                .font(.caption).lineLimit(1).truncationMode(.middle)
        }
        .labelStyle(.iconOnly)
        .buttonStyle(.borderless)
        .menuStyle(.button)
        .font(.subheadline)
        .foregroundStyle(.secondary)
        .tint(.secondary)
    }

    private var details: [String] {
        [
            message.model.map { "Model: \($0)" },
            message.endpoint.map { "Endpoint: \($0)" },
            message.promptTokens.map { "Read: \($0.formatted()) tokens" },
            message.completionTokens.map { "Wrote: \($0.formatted()) tokens" },
            message.firstOutputMs.map { "First word after \((Double($0) / 1000).formatted(.number.precision(.fractionLength(1)))) s" },
            message.durationMs.map { "Took \((Double($0) / 1000).formatted(.number.precision(.fractionLength(1)))) s" },
            message.createdAt.full,
        ].compactMap(\.self)
    }
}

private struct VersionSwitcher: View {
    let message: Message
    let store: ChatStore

    var body: some View {
        if message.versions.count > 1, let index = message.versions.firstIndex(of: message.id) {
            HStack(spacing: 4) {
                Button("Previous Version", systemImage: "chevron.left") { show(index - 1) }.disabled(index == 0)
                Text("\(index + 1)/\(message.versions.count)").monospacedDigit()
                Button("Next Version", systemImage: "chevron.right") { show(index + 1) }.disabled(index == message.versions.count - 1)
            }
            .labelStyle(.iconOnly).buttonStyle(.borderless).font(.caption).foregroundStyle(.secondary)
            .disabled(store.isAnswering)
        }
    }

    private func show(_ index: Int) { Task { await store.show(version: message.versions[index]) } }
}

private struct NoticeView: View {
    let text: String
    var body: some View {
        Label(text, systemImage: "info.circle").font(.footnote).foregroundStyle(.secondary).frame(maxWidth: .infinity)
    }
}

private struct WorkingView: View {
    let note: String?
    let hasText: Bool

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "sparkles").foregroundStyle(.tint).symbolEffect(.pulse)
            if let note { Text(note) } else if !hasText { Text("Thinking…") }
        }
        .font(.callout).foregroundStyle(.secondary)
    }
}

private struct ThinkingView: View {
    let text: String
    let isActive: Bool
    @State private var isExpanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button { withAnimation { isExpanded.toggle() } } label: {
                HStack(spacing: 6) {
                    Image(systemName: "brain")
                    Text(isActive ? "Thinking…" : "Thoughts")
                    Image(systemName: "chevron.right").font(.caption2).rotationEffect(.degrees(isExpanded ? 90 : 0))
                }
                .font(.subheadline).foregroundStyle(.secondary).contentShape(.rect)
            }
            .buttonStyle(.plain)
            if isExpanded {
                Text(text).font(.callout).foregroundStyle(.secondary).textSelection(.enabled)
                    .padding(.leading, 12)
                    .overlay(alignment: .leading) { Capsule().fill(.quaternary).frame(width: 3) }
            }
        }
    }
}

/// One use of a tool, with what it gave back, or what it waits for.
private struct ToolCallView: View {
    let call: Part
    let output: Part?
    let isLive: Bool
    let chatID: String?
    @Environment(AppModel.self) private var app
    @State private var isExpanded = false

    var body: some View {
        if let approval = app.approvals.first(where: { $0.callId == call.id && $0.chatId == chatID }) {
            ApprovalCard(approval: approval)
        } else if let question = app.questions.first(where: { $0.callId == call.id && $0.chatId == chatID }) {
            QuestionCard(question: question)
        } else {
            VStack(alignment: .leading, spacing: 10) {
                Button { withAnimation { isExpanded.toggle() } } label: {
                    HStack(spacing: 8) {
                        icon.frame(width: 18)
                        Text(call.name ?? "Tool").fontWeight(.medium)
                        Text(summary).foregroundStyle(.secondary).lineLimit(1)
                        Spacer(minLength: 4)
                        Image(systemName: "chevron.right").font(.caption2).foregroundStyle(.secondary).rotationEffect(.degrees(isExpanded ? 90 : 0))
                    }
                    .font(.subheadline).contentShape(.rect)
                }
                .buttonStyle(.plain)
                if isExpanded {
                    CodeBox(text: ToolArguments.pretty(call.arguments ?? ""))
                    if let text = output?.text, !text.isEmpty { CodeBox(text: String(text.prefix(20_000))) }
                }
            }
            .padding(10)
            .background(.quaternary.opacity(0.4), in: .rect(cornerRadius: 10))
        }
    }

    @ViewBuilder private var icon: some View {
        if let output {
            Image(systemName: output.ok == false ? "xmark.circle.fill" : "checkmark.circle.fill")
                .foregroundStyle(output.ok == false ? .red : .green)
        } else if isLive {
            ProgressView().controlSize(.mini)
        } else {
            Image(systemName: "minus.circle").foregroundStyle(.secondary)
        }
    }

    private var summary: String {
        guard let object = JSON.parse(call.arguments ?? "")?.object else { return "" }
        let values = object.sorted { $0.key < $1.key }.compactMap { $0.value.string }
        return (values.first ?? "").replacing("\n", with: " ")
    }
}

enum ToolArguments {
    /// The model wrote it, so it may not be JSON. A single text is shown as it is, such as a command.
    static func pretty(_ text: String) -> String {
        guard let value = JSON.parse(text) else { return text }
        guard let object = value.object else { return value.pretty }
        if object.isEmpty { return "No arguments" }
        return object.sorted { $0.key < $1.key }.map { key, value in
            let text = value.pretty
            return text.contains("\n") ? "\(key):\n\(text)" : "\(key): \(text)"
        }.joined(separator: "\n")
    }
}

/// A picture, or a file to open.
struct AttachmentView: View {
    let part: Part
    /// Shows a button to save a picture, not only the menu.
    var showsSave = false
    @Environment(AppModel.self) private var app
    @State private var image: PlatformImage?
    @State private var preview: URL?
    @State private var isSaving = false
    @State private var isSaved = false
    @State private var error: String?

    private var path: String { "/v1/artifacts/\(part.id ?? "")/content" }
    private var query: Query { ["version": part.version.map(String.init)] }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            file
            #if os(iOS)
            if showsSave, image != nil { saveButton.font(.subheadline).buttonStyle(.borderless) }
            #endif
        }
        .quickLookPreview($preview)
        .errorAlert($error)
        .sensoryFeedback(.success, trigger: isSaved) { $1 }
        .task(id: part.id) {
            guard image == nil, part.id != nil, part.mediaType?.hasPrefix("image/") == true else { return }
            image = (try? await app.api.data("GET", path, query)).flatMap(PlatformImage.init(data:))
        }
    }

    private var file: some View {
        AsyncButton {
            guard part.id != nil else { return }
            preview = try await app.api.download(path, query, name: part.name ?? "file")
        } label: {
            if let image {
                Image(platform: image).resizable().scaledToFit()
                    .frame(maxWidth: showsSave ? 340 : 260, maxHeight: showsSave ? 340 : 260, alignment: .leading)
                    .clipShape(.rect(cornerRadius: 14))
            } else {
                Label(part.name ?? "File", systemImage: Files.icon(part.mediaType ?? ""))
                    .font(.callout).lineLimit(1).padding(.horizontal, 12).padding(.vertical, 9)
                    .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 12))
            }
        }
        .buttonStyle(.plain)
        .accessibilityLabel(part.name ?? "File")
        #if os(iOS)
        .contextMenu { if image != nil { saveButton } }
        #endif
    }

    #if os(iOS)
    private var saveButton: some View {
        Button(isSaved ? "Saved to Photos" : "Save to Photos", systemImage: isSaved ? "checkmark" : "square.and.arrow.down", action: save)
            .disabled(isSaving || isSaved)
    }

    private func save() {
        isSaving = true
        Task {
            do {
                try await Photos.save(try await app.api.data("GET", path, query), name: part.name)
                isSaved = true
            } catch {
                if !error.isCancellation { self.error = error.localizedDescription }
            }
            isSaving = false
        }
    }
    #endif
}
