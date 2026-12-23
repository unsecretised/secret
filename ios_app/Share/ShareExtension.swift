import SwiftUI
import UniformTypeIdentifiers

// "Send to Secret" in the share sheet, on iPhone and Mac.

#if os(macOS)
@objc(ShareViewController)
final class ShareViewController: NSViewController {
    override func loadView() {
        let context = extensionContext
        view = NSHostingView(rootView: ShareForm(items: context?.inputItems as? [NSExtensionItem] ?? []) { finish(context, $0) }.frame(width: 440, height: 420))
    }
}
#else
@objc(ShareViewController)
final class ShareViewController: UIViewController {
    override func viewDidLoad() {
        super.viewDidLoad()
        let context = extensionContext
        let host = UIHostingController(rootView: ShareForm(items: context?.inputItems as? [NSExtensionItem] ?? []) { finish(context, $0) })
        addChild(host)
        host.view.frame = view.bounds
        host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(host.view)
        host.didMove(toParent: self)
    }
}
#endif

private func finish(_ context: NSExtensionContext?, _ isSent: Bool) {
    if isSent { context?.completeRequest(returningItems: nil) } else { context?.cancelRequest(withError: CancellationError()) }
}

private struct SharedFile: Identifiable, Sendable {
    let id = UUID()
    let name: String
    let data: Data
}

struct ShareForm: View {
    let items: [NSExtensionItem]
    let done: (Bool) -> Void

    @State private var text = ""
    @State private var files: [SharedFile] = []
    @State private var chats: [Chat] = []
    @State private var chatID: String?
    @State private var isLoading = true
    @State private var isSending = false
    @State private var error: String?
    /// The same for every try, so that nothing is sent twice.
    @State private var key = UUID().uuidString
    @State private var uploaded: [UUID: String] = [:]

    private let credentials = Credentials.load()

    var body: some View {
        NavigationStack {
            Form {
                if credentials == nil {
                    Label("Open Secret and sign in first.", systemImage: "person.crop.circle.badge.exclamationmark")
                } else {
                    if let error { Section { Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.red) } }
                    Section { TextField("Say something about it", text: $text, axis: .vertical).lineLimit(4...10) }
                    if !files.isEmpty { Section("Files") { ForEach(files) { Label($0.name, systemImage: "doc").lineLimit(1) } } }
                    if isLoading { ProgressView() }
                    Section {
                        Picker("Send to", selection: $chatID) {
                            Text("A new chat").tag(String?.none)
                            ForEach(chats) { Text($0.title).tag(Optional($0.id)) }
                        }
                    }
                }
            }
            .formStyle(.grouped)
            .navigationTitle("Secret")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { done(false) } }
                ToolbarItem(placement: .confirmationAction) {
                    if isSending { ProgressView().controlSize(.small) } else {
                        Button("Send") { Task { await send() } }.disabled(credentials == nil || isLoading || (text.isEmpty && files.isEmpty))
                    }
                }
            }
        }
        .tint(Color("AccentColor"))
        .task { await load() }
    }

    private func load() async {
        if let credentials {
            let page: Page<Chat>? = try? await API(credentials).get("/v1/chats", ["limit": "20"])
            chats = page?.items ?? []
        }
        var words: [String] = []
        for provider in items.flatMap({ $0.attachments ?? [] }) {
            // A web page before its text, and text before a file that holds it.
            if provider.hasItemConformingToTypeIdentifier(UTType.url.identifier), !provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) {
                if let url = await loadURL(provider) { words.append(url.absoluteString) }
            } else if provider.canLoadObject(ofClass: String.self), !provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier), provider.suggestedName == nil {
                if let string = await loadString(provider) { words.append(string) }
            } else if let file = await loadFile(provider) {
                files.append(file)
            }
        }
        if !words.isEmpty { text = words.joined(separator: "\n\n") }
        isLoading = false
    }

    private func send() async {
        guard let credentials else { return }
        let api = API(credentials)
        isSending = true
        defer { isSending = false }
        do {
            for file in files where uploaded[file.id] == nil {
                uploaded[file.id] = try await api.upload(file.data, query: ["name": file.name]).id
            }
            let _: Started = try await api.send(
                "POST", chatID.map { "/v1/chats/\($0)/messages" } ?? "/v1/chats",
                ["text": .string(text), "attachments": .of(files.compactMap { uploaded[$0.id] })], headers: ["Idempotency-Key": key])
            done(true)
        } catch { self.error = error.localizedDescription }
    }

    private func loadURL(_ provider: NSItemProvider) async -> URL? {
        await withCheckedContinuation { result in _ = provider.loadObject(ofClass: URL.self) { url, _ in result.resume(returning: url) } }
    }

    private func loadString(_ provider: NSItemProvider) async -> String? {
        await withCheckedContinuation { result in _ = provider.loadObject(ofClass: String.self) { text, _ in result.resume(returning: text) } }
    }

    private func loadFile(_ provider: NSItemProvider) async -> SharedFile? {
        let types = provider.registeredTypeIdentifiers.compactMap { UTType($0) }
        guard let type = types.first(where: { $0.conforms(to: .data) && $0 != .fileURL && $0 != .url }) ?? types.first else { return nil }
        let suggested = provider.suggestedName
        return await withCheckedContinuation { result in
            _ = provider.loadFileRepresentation(forTypeIdentifier: type.identifier) { url, _ in
                guard let url, let data = try? Data(contentsOf: url) else { return result.resume(returning: nil) }
                var name = suggested ?? url.lastPathComponent
                if !name.contains("."), let ending = type.preferredFilenameExtension ?? url.pathExtension.nonEmpty { name += "." + ending }
                result.resume(returning: SharedFile(name: name, data: data))
            }
        }
    }
}

nonisolated private extension String { var nonEmpty: String? { isEmpty ? nil : self } }
