import AppIntents
import Foundation

private nonisolated func signedInAPI() throws -> API {
    guard let credentials = Credentials.load() else {
        throw APIError(status: 401, code: "signed_out", message: "Open Secret and sign in first.")
    }
    return API(credentials)
}

struct AskSecretIntent: AppIntent {
    static let title: LocalizedStringResource = "Ask Secret"
    static let description = IntentDescription("Asks your assistant in a new chat, and gives back the answer.")
    /// The assistant can act for you, so not from a locked device.
    static let authenticationPolicy: IntentAuthenticationPolicy = .requiresAuthentication

    @Parameter(title: "Question", inputOptions: String.IntentInputOptions(multiline: true), requestValueDialog: "What do you want to ask?")
    var question: String
    @Parameter(title: "Chat", description: "Goes on with this chat, instead of starting a new one.") var chat: ChatEntity?
    @Parameter(title: "Seconds to Wait", description: "How long to wait for the answer.", default: 24, inclusiveRange: (0, 25)) var seconds: Int

    static var parameterSummary: some ParameterSummary {
        Summary("Ask Secret \(\.$question)") {
            \.$chat
            \.$seconds
        }
    }

    func perform() async throws -> some IntentResult & ReturnsValue<String> & ProvidesDialog {
        let api = try signedInAPI()
        let seconds = seconds
        let started: Started = try await api.send(
            "POST", chat.map { "/v1/chats/\($0.id)/messages" } ?? "/v1/chats", ["text": .string(question)], headers: ["Idempotency-Key": UUID().uuidString])
        guard let run = started.runId else { return .result(value: "", dialog: "It’s in your chats.") }

        // Shortcuts gives an intent about half a minute. The answer goes on without us.
        let answer = await withTaskGroup(of: String?.self) { group in
            group.addTask {
                var text = ""
                do {
                    for try await event in api.events(run: run, after: 0) {
                        if event.name == "text" { text += event.data["text"]?.string ?? "" }
                        if event.name == "done" { return event.data["status"]?.string == "complete" ? text : nil }
                    }
                } catch {}
                return nil
            }
            group.addTask {
                try? await Task.sleep(for: .seconds(seconds))
                return nil
            }
            let first = await group.next() ?? nil
            group.cancelAll()
            return first
        }
        guard let answer, !answer.isEmpty else {
            let page: Page<Approval>? = try? await api.get("/v1/approvals")
            if let approval = page?.items.first(where: { $0.chatId == started.chatId }) {
                return .result(value: "", dialog: "It needs your permission to use \(approval.tool). Open Secret to decide.")
            }
            return .result(value: "", dialog: "Still working on it. You’ll find the answer in Secret.")
        }
        return .result(value: answer, dialog: "\(await ReplyReader.spoken(answer))")
    }
}

struct NewChatIntent: AppIntent {
    static let title: LocalizedStringResource = "New Chat"
    static let description = IntentDescription("Opens Secret with a new chat.")
    static let supportedModes: IntentModes = .foreground

    func perform() async throws -> some IntentResult {
        await AppModel.shared.newChat()
        return .result()
    }
}

/// Listens at once. For Siri, Shortcuts, and the Action button.
struct TalkIntent: AppIntent {
    static let title: LocalizedStringResource = "Talk to Secret"
    static let description = IntentDescription("Opens Secret listening, and reads the answer aloud.")
    static let supportedModes: IntentModes = .foreground
    static let authenticationPolicy: IntentAuthenticationPolicy = .requiresAuthentication

    @Parameter(title: "Turn Up Volume", description: "So that you hear the answer. It is never turned down.", default: false) var turnsUpVolume: Bool
    @Parameter(title: "Volume", description: "In percent.", default: 75, inclusiveRange: (10, 100)) var volume: Int

    static var parameterSummary: some ParameterSummary {
        When(\.$turnsUpVolume, .equalTo, true) {
            Summary("Talk to Secret, volume at least \(\.$volume)%") { \.$turnsUpVolume }
        } otherwise: {
            Summary("Talk to Secret") { \.$turnsUpVolume }
        }
    }

    @MainActor func perform() async throws -> some IntentResult {
        _ = try signedInAPI()
        AppModel.shared.talk(volume: turnsUpVolume ? Double(volume) / 100 : nil)
        return .result()
    }
}

#if os(iOS)
/// The side button, where iOS lets you choose an app for it.
@AppIntent(schema: .assistant.activate)
struct ActivateIntent {
    static let supportedModes: IntentModes = .foreground

    @MainActor func perform() async throws -> some IntentResult {
        _ = try signedInAPI()
        AppModel.shared.talk()
        return .result()
    }
}
#endif

struct CheckInboxIntent: AppIntent {
    static let title: LocalizedStringResource = "Check Inbox"
    static let description = IntentDescription("Says what the assistant waits for.")
    static let authenticationPolicy: IntentAuthenticationPolicy = .requiresAuthentication

    func perform() async throws -> some IntentResult & ReturnsValue<Int> & ProvidesDialog {
        let api = try signedInAPI()
        async let approvals: Page<Approval> = api.get("/v1/approvals")
        async let questions: Page<Question> = api.get("/v1/questions")
        let (tools, asked) = try await (approvals.items.map(\.tool), questions.items.count)
        var parts: [String] = []
        if !tools.isEmpty { parts.append("It asks to use \(tools.formatted(.list(type: .and))).") }
        if asked > 0 { parts.append(asked == 1 ? "It has a question for you." : "It has \(asked) questions for you.") }
        let text = parts.isEmpty ? "Nothing waits for you." : parts.joined(separator: " ")
        return .result(value: tools.count + asked, dialog: "\(text)")
    }
}

struct OpenInboxIntent: AppIntent {
    static let title: LocalizedStringResource = "Open Inbox"
    static let supportedModes: IntentModes = .foreground

    @MainActor func perform() async throws -> some IntentResult {
        AppModel.shared.open(.inbox)
        return .result()
    }
}

struct OpenChatIntent: AppIntent {
    static let title: LocalizedStringResource = "Open Chat"
    static let supportedModes: IntentModes = .foreground

    @Parameter(title: "Chat") var chat: ChatEntity
    static var parameterSummary: some ParameterSummary { Summary("Open \(\.$chat)") }

    @MainActor func perform() async throws -> some IntentResult {
        AppModel.shared.open(.chat(chat.id))
        return .result()
    }
}

nonisolated struct ChatEntity: AppEntity {
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Chat"
    static let defaultQuery = ChatQuery()
    let id: String
    let title: String
    var displayRepresentation: DisplayRepresentation { DisplayRepresentation(title: "\(title)", image: .init(systemName: "bubble.left")) }

    init(_ chat: Chat) { (id, title) = (chat.id, chat.title.isEmpty ? "Untitled" : chat.title) }
    init(_ hit: SearchHit) { (id, title) = (hit.chatId, hit.title) }
}

nonisolated struct ChatQuery: EntityStringQuery {
    func entities(for identifiers: [String]) async throws -> [ChatEntity] {
        let api = try signedInAPI()
        var found: [ChatEntity] = []
        for id in identifiers {
            if let detail: ChatDetail = try? await api.get("/v1/chats/\(API.escape(id))") { found.append(ChatEntity(detail.chat)) }
        }
        return found
    }

    func entities(matching string: String) async throws -> [ChatEntity] {
        let page: Page<SearchHit> = try await signedInAPI().get("/v1/chats/search", ["q": string, "limit": "20"])
        return page.items.map(ChatEntity.init)
    }

    func suggestedEntities() async throws -> [ChatEntity] {
        let page: Page<Chat> = try await signedInAPI().get("/v1/chats", ["limit": "10"])
        return page.items.map(ChatEntity.init)
    }
}

struct SecretShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(intent: AskSecretIntent(), phrases: ["Ask \(.applicationName)", "Tell \(.applicationName)"], shortTitle: "Ask", systemImageName: "sparkles")
        AppShortcut(
            intent: NewChatIntent(), phrases: ["New chat in \(.applicationName)", "Start a \(.applicationName) chat"],
            shortTitle: "New Chat", systemImageName: "square.and.pencil")
        AppShortcut(
            intent: TalkIntent(), phrases: ["Talk to \(.applicationName)", "Speak to \(.applicationName)", "Start \(.applicationName) voice"],
            shortTitle: "Talk", systemImageName: "waveform")
        AppShortcut(
            intent: CheckInboxIntent(), phrases: ["Check \(.applicationName) inbox", "Does \(.applicationName) need anything"],
            shortTitle: "Check Inbox", systemImageName: "tray")
        AppShortcut(
            intent: OpenChatIntent(), phrases: ["Open \(\.$chat) in \(.applicationName)"], shortTitle: "Open Chat", systemImageName: "bubble.left")
    }
}
