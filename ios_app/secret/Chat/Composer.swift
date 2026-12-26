import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

struct Composer: View {
    @Bindable var store: ChatStore
    @Environment(AppModel.self) private var app
    #if os(macOS)
    @State private var focusRequests = 0
    #else
    @FocusState private var isFocused: Bool
    #endif
    @State private var photos: [PhotosPickerItem] = []
    @State private var isPickingPhotos = false
    @State private var isPickingFiles = false
    @State private var isPickingPrompt = false
    #if os(iOS)
    @State private var isTakingPhoto = false
    #endif
    @AppStorage(Self.placeholderKey) private var placeholder = ""
    @State private var highlight = 0
    /// Escape hides the commands until the text changes.
    @State private var dismissed: String?

    static let placeholderKey = "composer.placeholder"
    private var voice: Voice { .shared }
    private var dictation: Dictation { voice.dictation }
    private var isDictating: Bool { voice.store === store && dictation.isActive }
    private var commands: SlashCommands { SlashCommands(store: store) }
    private var menu: SlashMenu? { dismissed == store.text || isDictating ? nil : commands.menu }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if !store.attachments.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) { HStack { ForEach(store.attachments) { chip($0) } } }
            }
            if let menu { SlashPicker(menu: menu, highlight: highlight) { pick($0, menu) } }
            if voice.store === store, dictation.isReplying || (dictation.isActive && !voice.writesToBox) { SpeakingStatus() }
            if let notice = store.notice { Text(notice).font(.footnote).foregroundStyle(.secondary) }
            input
                .onChange(of: store.text) { highlight = 0 }
            HStack(spacing: 14) {
                addMenu
                modelMenu
                Spacer()
                Button(isDictating ? "Stop Dictation" : "Dictate", systemImage: isDictating ? "mic.fill" : "mic") {
                    if isDictating { stopDictating() } else { voice.dictate(in: store) }
                }
                .keyboardShortcut("d", modifiers: [.command, .shift])
                .foregroundStyle(isDictating ? AnyShapeStyle(.red) : AnyShapeStyle(.secondary))
                .symbolEffect(.pulse, isActive: isDictating)
                sendButton
            }
            .labelStyle(.iconOnly)
            .buttonStyle(.borderless)
            .font(.title3)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 11)
        .glassEffect(.regular.interactive(), in: .rect(cornerRadius: 24))
        .onAppear { if store.id == nil { focus() } }
        .photosPicker(isPresented: $isPickingPhotos, selection: $photos, maxSelectionCount: 20, matching: .images)
        .onChange(of: photos) { _, items in
            guard !items.isEmpty else { return }
            photos = []
            Task {
                for item in items {
                    if let data = try? await item.loadTransferable(type: Data.self) { store.attach(data, type: item.supportedContentTypes.first) }
                }
            }
        }
        .fileImporter(isPresented: $isPickingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            if case .success(let urls) = result { urls.forEach { store.attach($0) } }
        }
        .dropDestination(for: URL.self) { urls, _ in
            urls.filter(\.isFileURL).forEach { store.attach($0) }
            return true
        }
        .sheet(isPresented: $isPickingPrompt) { PromptPicker { store.text = $0 } }
        #if os(iOS)
        .fullScreenCover(isPresented: $isTakingPhoto) {
            CameraView { image in if let data = image.jpegData(compressionQuality: 0.9) { store.attach(data, type: .jpeg) } }.ignoresSafeArea()
        }
        #endif
        .errorAlert(Binding(
            get: { voice.store === store && app.voiceRequest == nil ? dictation.error : nil }, set: { dictation.error = $0 }))
    }

    @ViewBuilder private var input: some View {
        let prompt = placeholder.isEmpty ? "Message" : placeholder
        #if os(macOS)
        // The editor scrolls and fills its space. Hidden text gives it its height.
        Text(store.text.isEmpty || store.text.hasSuffix("\n") ? store.text + " " : store.text)
            .lineLimit(1...10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .hidden()
            .overlay(alignment: .topLeading) {
                if store.text.isEmpty { Text(prompt).foregroundStyle(.tertiary).lineLimit(1).allowsHitTesting(false).accessibilityHidden(true) }
            }
            .overlay {
                MessageEditor(
                    text: $store.text, label: prompt, focusRequests: focusRequests, move: { move($0) == .handled }, send: send,
                    attach: { $0.forEach { store.attach($0) } })
            }
        #else
        TextField(prompt, text: $store.text, axis: .vertical)
            .textFieldStyle(.plain)
            .lineLimit(1...10)
            .focused($isFocused)
            .onKeyPress(keys: [.upArrow, .downArrow, .tab, .escape], phases: .down) { move($0.key) }
        #endif
    }

    private func send() {
        if isDictating {
            if voice.writesToBox, dictation.awaitsServer, !dictation.text.isEmpty { return voice.endDictation(sending: true) }
            voice.silence()
        }
        if let menu, menu.options.indices.contains(highlight) { return pick(menu.options[highlight], menu) }
        if commands.submit() { return }
        Task { if await store.send() { voice.read(store, typed: true) } }
    }

    private func stopDictating() {
        if voice.writesToBox, dictation.awaitsServer { voice.endDictation(sending: false) } else { voice.silence() }
    }

    private func pick(_ option: SlashOption, _ menu: SlashMenu) {
        commands.pick(option, menu.token)
        focus()
    }

    private func focus() {
        #if os(macOS)
        focusRequests += 1
        #else
        isFocused = true
        #endif
    }

    /// Chooses a command with the keyboard.
    private func move(_ key: KeyEquivalent) -> KeyPress.Result {
        guard let menu else { return .ignored }
        if key == .escape {
            dismissed = store.text
            return .handled
        }
        let count = menu.options.count
        guard count > 0 else { return .ignored }
        switch key {
        case .upArrow: highlight = (highlight - 1 + count) % count
        case .downArrow: highlight = (highlight + 1) % count
        default: pick(menu.options[min(highlight, count - 1)], menu)
        }
        return .handled
    }

    private var addMenu: some View {
        Menu("Add", systemImage: "plus") {
            #if os(iOS)
            if UIImagePickerController.isSourceTypeAvailable(.camera) {
                Button("Take Photo", systemImage: "camera") { isTakingPhoto = true }
            }
            #endif
            Button("Photos", systemImage: "photo.on.rectangle") { isPickingPhotos = true }
            Button("Files", systemImage: "folder") { isPickingFiles = true }.keyboardShortcut("a", modifiers: [.command, .shift])
            Divider()
            Button("MCP Prompt", systemImage: "text.badge.plus") { isPickingPrompt = true }
        }
        .menuIndicator(.hidden)
        .menuStyle(.button)
    }

    private var modelMenu: some View {
        Menu {
            Picker("Model", selection: $store.nextModel) {
                Text(store.id == nil ? "Default" : "Same as the chat").tag(String?.none)
                ForEach(app.chatModels) { Text($0.name).tag(Optional($0.id)) }
            }
            .pickerStyle(.inline)
        } label: {
            HStack(spacing: 4) {
                Text(app.modelName(store.nextModel ?? store.chat?.modelId) ?? "Default model").lineLimit(1).truncationMode(.middle)
                Image(systemName: "chevron.down").font(.caption2)
            }
            .font(.subheadline)
        }
        .menuIndicator(.hidden)
        .menuStyle(.button)
        .foregroundStyle(store.nextModel == nil ? AnyShapeStyle(.secondary) : AnyShapeStyle(.tint))
        .accessibilityLabel("Model for the next answer")
    }

    @ViewBuilder private var sendButton: some View {
        if store.isAnswering {
            Button("Stop", systemImage: "stop.circle.fill") { Task { await store.stop() } }
                .font(.title).keyboardShortcut(".", modifiers: .command)
        } else if store.isSending {
            ProgressView().controlSize(.small)
        } else {
            Button("Send", systemImage: "arrow.up.circle.fill", action: send)
                .font(.title).keyboardShortcut(.return, modifiers: .command).disabled(!store.canSend)
        }
    }

    private func chip(_ attachment: Attachment) -> some View {
        HStack(spacing: 6) {
            if attachment.error != nil {
                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.red)
            } else if let artifact = attachment.artifact {
                Image(systemName: Files.icon(artifact.mediaType)).foregroundStyle(.tint)
            } else {
                ProgressView().controlSize(.mini)
            }
            Text(attachment.error ?? attachment.name).lineLimit(1).frame(maxWidth: 180)
            Button("Remove", systemImage: "xmark.circle.fill") { store.attachments.removeAll { $0.id == attachment.id } }
                .labelStyle(.iconOnly).buttonStyle(.plain).foregroundStyle(.secondary)
        }
        .font(.footnote).padding(.horizontal, 10).padding(.vertical, 6).background(.quaternary.opacity(0.6), in: .capsule)
    }
}

/// Fills in a prompt that an MCP server offers.
private struct PromptPicker: View {
    let use: (String) -> Void

    var body: some View {
        SheetPage("MCP Prompts") {
            ResourceList("/v1/mcp-servers", empty: Empty("No MCP servers", "text.badge.plus", "Prompts come from MCP servers. Add one under Manage.")) {
                (server: MCPServer) in
                NavigationLink { MCPPromptsView(server: server.name, use: use).navigationTitle(server.name) } label: {
                    Row(server.name, server.error, icon: Feature.mcp.icon, isDimmed: !server.enabled)
                }
            }
        }
    }
}

#if os(iOS)
private struct CameraView: UIViewControllerRepresentable {
    let onImage: (UIImage) -> Void
    @Environment(\.dismiss) private var dismiss

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = .camera
        picker.delegate = context.coordinator
        return picker
    }
    func updateUIViewController(_ picker: UIImagePickerController, context: Context) {}
    func makeCoordinator() -> Coordinator { Coordinator(self) }

    final class Coordinator: NSObject, UIImagePickerControllerDelegate, UINavigationControllerDelegate {
        let parent: CameraView
        init(_ parent: CameraView) { self.parent = parent }
        func imagePickerController(_ picker: UIImagePickerController, didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]) {
            if let image = info[.originalImage] as? UIImage { parent.onImage(image) }
            parent.dismiss()
        }
        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) { parent.dismiss() }
    }
}
#endif
