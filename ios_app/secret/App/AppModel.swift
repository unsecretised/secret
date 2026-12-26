import SwiftUI

/// A place in the app that a link, notification, or menu can lead to.
enum Place: Hashable {
    case chat(String)
    case draft
    case inbox
    case feature(Feature)
}

enum AppTab: Hashable { case chats, inbox, manage }

struct Confirmation {
    let title: String
    let message: String
    let button: String
    let action: () async throws -> Void
}

/// The signed-in user, the connection, and where they are in the app.
@Observable final class AppModel {
    static let shared = AppModel()

    enum Phase { case loading, signedOut, offline, signedIn }

    private(set) var phase = Phase.loading
    private(set) var api: API
    private(set) var me: Me?
    /// Went up by one whenever something changed on the server, so lists load again.
    private(set) var revision = 0

    /// The same for the list of chats, which changes far more often.
    var chatRevision = 0

    private(set) var models: [Model] = []
    private(set) var endpoints: [Endpoint] = []
    private(set) var profiles: [Profile] = []
    /// What speech gets wrong.
    private(set) var words: [SpeechWord] = []
    private(set) var approvals: [Approval] = []
    private(set) var questions: [Question] = []

    var alert: String?
    var confirmation: Confirmation?
    var connectionError: String?

    // Navigation
    var tab = AppTab.chats
    var chatPath: [ChatStore] = []
    var managePath: [Feature] = []
    var selection: Place? = .draft
    var draft = ChatStore()
    var isSearching = false
    @ObservationIgnored private var stores: [String: ChatStore] = [:]

    /// Speaking with the assistant fills the screen, on iPhone.
    var voiceRequest: VoiceRequest?

    var approvalMode = ApprovalMode.stored {
        didSet {
            UserDefaults.standard.set(approvalMode.rawValue, forKey: ApprovalMode.key)
            updateWatcher()
        }
    }
    @ObservationIgnored private var approving: Set<String> = []
    @ObservationIgnored private var watcher: Task<Void, Never>?
    @ObservationIgnored private var starting: Task<Void, Never>?
    @ObservationIgnored private var hasOpenedSomething = false

    var inboxCount: Int { approvals.count + questions.count }

    static let defaultServer = URL(string: "https://secret.umangsurana.com")!
    static let serverKey = "server"

    private init() {
        let server = UserDefaults.standard.url(forKey: Self.serverKey) ?? Self.defaultServer
        #if DEBUG
        // Lets a test run start signed in to a mock server.
        let environment = ProcessInfo.processInfo.environment
        if let url = environment["SECRET_URL"].flatMap(URL.init(string:)), let token = environment["SECRET_TOKEN"] {
            api = API(server: url, token: token)
            #if targetEnvironment(simulator)
            try? Credentials(server: url, token: token).save()  // For the extensions.
            #endif
            return
        }
        #endif
        api = Credentials.load().map(API.init) ?? API(server: server)
    }

    // MARK: Session

    /// Waits until the session is known, also when a notification or a shortcut launched the app.
    func ready() async {
        if starting == nil { starting = Task { await start() } }
        await starting?.value
    }

    private func start() async {
        guard api.token != nil else {
            phase = .signedOut
            return
        }
        if let cached: Me = Cache.load("me") {
            me = cached
            restoreLastChat()
            phase = .signedIn
        }
        await connect()
        #if DEBUG
        let environment = ProcessInfo.processInfo.environment
        if let link = environment["SECRET_OPEN"].flatMap(URL.init(string:)) { open(link) }
        if let text = environment["SECRET_SEND"] {
            newChat(text: text)
            await draft.send()
        }
        #endif
    }

    /// Checks the session, and loads what every screen needs.
    func connect() async {
        do {
            let data = try await api.data("GET", "/v1/me")
            me = try API.decode(data)
            Cache.save(data, "me")
            connectionError = nil
            restoreLastChat()
            phase = .signedIn
            updateWatcher()
            await refreshCatalog()
            await refreshInbox()
            #if DEBUG
            if ProcessInfo.processInfo.environment["SECRET_URL"] != nil { return }
            #endif
            Push.register()
        } catch let error as APIError where error.status == 401 {
            endSession()
        } catch {
            guard !error.isCancellation else { return }
            connectionError = error.localizedDescription
            if phase != .signedIn { phase = .offline }
        }
    }

    func signIn(server: URL, token: String) async throws {
        let candidate = API(server: server, token: token)
        let _: Me = try await candidate.get("/v1/me")
        try Credentials(server: server, token: token).save()
        UserDefaults.standard.set(server, forKey: Self.serverKey)
        Cache.clear()
        api = candidate
        await connect()
    }

    func signOut() async {
        try? await api.call("POST", "/v1/auth/sign-out")
        endSession()
    }

    /// Forgets everything about the account on this device.
    func endSession() {
        stores.values.forEach { $0.stopFollowing() }
        draft.stopFollowing()
        Credentials.delete()
        Cache.clear()
        api = API(server: api.server)
        me = nil
        stores = [:]
        chatPath = []
        managePath = []
        draft = ChatStore()
        selection = .draft
        (models, endpoints, profiles, words, approvals, questions) = ([], [], [], [], [], [])
        phase = .signedOut
        // Whoever signs in next decides for themselves.
        approvalMode = .ask
        voiceRequest = nil
        Voice.shared.silence()
        Notifier.clear()
        UserDefaults.standard.removeObject(forKey: Self.lastChatKey)
        Push.setBadge(0)
        Widgets.reload()
    }

    func may(_ permission: String) -> Bool { me?.permissions.contains(permission) ?? false }

    // MARK: Shared data

    func refreshCatalog() async {
        async let models: Page<Model> = api.get("/v1/models")
        async let endpoints: Page<Endpoint> = api.get("/v1/endpoints")
        async let profiles: Page<Profile> = api.get("/v1/profiles")
        if let page = try? await models { self.models = page.items }
        if let page = try? await endpoints { self.endpoints = page.items }
        if let page = try? await profiles { self.profiles = page.items }
        await refreshWords()
    }

    /// The assistant adds words by itself, so look again whenever you speak with it.
    func refreshWords() async {
        let token = api.token
        if let page: Page<SpeechWord> = try? await api.get("/v1/dictionary"), token == api.token { words = page.items }
    }

    func refreshInbox() async {
        guard phase == .signedIn else { return }
        async let approvals: Page<Approval> = api.get("/v1/approvals")
        async let questions: Page<Question> = api.get("/v1/questions")
        let token = api.token
        let before = inboxCount
        if let page = try? await approvals {
            let left = await approveAutomatically(page.items)
            guard token == api.token else { return }
            if left != self.approvals { self.approvals = left }
        }
        if let page = try? await questions, token == api.token, page.items != self.questions { self.questions = page.items }
        guard token == api.token else { return }
        Notifier.sync(self.approvals, self.questions)
        // Chats that are not on the screen go on too.
        for store in stores.values where store.live?.status == "waiting" && !needsYou(in: store.id ?? "") { Task { await store.resume() } }
        if before != inboxCount { Widgets.reload() }
        Push.setBadge(inboxCount)
    }

    func needsYou(in chat: String) -> Bool {
        approvals.contains { $0.chatId == chat } || questions.contains { $0.chatId == chat }
    }

    // MARK: SuperApprove

    var approvesAutomatically: Bool {
        approvalMode == .everything && me?.credential != "api_token" && !UserDefaults.standard.bool(forKey: AppLock.approveKey)
    }

    /// Allows what waits, if that is what you chose. Gives back what still needs you.
    private func approveAutomatically(_ items: [Approval]) async -> [Approval] {
        var left: [Approval] = []
        for item in items {
            guard approvesAutomatically else {
                left.append(item)
                continue
            }
            // Another refresh is at it.
            guard approving.insert(item.id).inserted else { continue }
            do {
                try await api.call("POST", "/v1/approvals/\(item.id)/approve", ["always": false])
            } catch let error as APIError where [404, 409, 410].contains(error.status) {
                // Settled elsewhere.
            } catch { left.append(item) }
            approving.remove(item.id)
        }
        return left
    }

    /// Looks at the inbox even when the app is not in front, if something here depends on it.
    func updateWatcher() {
        watcher?.cancel()
        watcher = nil
        guard phase == .signedIn, approvesAutomatically || Push.delivers == false else { return }
        watcher = Task { [weak self] in
            // Otherwise the Mac slows down apps in the background.
            let activity = ProcessInfo.processInfo.beginActivity(options: .userInitiatedAllowingIdleSystemSleep, reason: "Watching the inbox")
            defer { ProcessInfo.processInfo.endActivity(activity) }
            while let self, !Task.isCancelled {
                await refreshInbox()
                try? await Task.sleep(for: .seconds(approvesAutomatically ? 5 : 15))
            }
        }
    }

    /// Chats that can answer, by the endpoint that offers them.
    var chatModels: [Model] {
        models.filter { $0.available && !$0.capabilities.contains { ["embeddings", "reranking", "transcription", "speech"].contains($0) } }
    }

    func modelName(_ id: String?) -> String? { id.flatMap { id in models.first { $0.id == id }?.name } }
    func profileName(_ id: String?) -> String? { id.flatMap { id in profiles.first { $0.id == id }?.name } }

    // MARK: Changes

    /// Call after changing something on the server.
    func changed() {
        revision += 1
        Task { await refreshCatalog() }
    }

    /// Runs a change from a menu or swipe, where there is no room for an error.
    func perform(_ action: @escaping () async throws -> Void) {
        Task {
            do {
                try await action()
                changed()
            } catch {
                if !error.isCancellation { alert = error.localizedDescription }
            }
        }
    }

    func confirm(_ title: String, _ message: String, button: String = "Delete", action: @escaping () async throws -> Void) {
        confirmation = Confirmation(title: title, message: message, button: button, action: action)
    }

    // MARK: Navigation

    func store(for id: String, chat: Chat? = nil) -> ChatStore {
        if let store = stores[id] { return store }
        let store = ChatStore(id: id, chat: chat)
        stores[id] = store
        return store
    }

    /// A draft became a real chat; keep using the same store for it.
    func adopt(_ store: ChatStore, id: String) {
        stores[id] = store
        if store === draft {
            draft = ChatStore()
            if selection == .draft { selection = .chat(id) }
        }
    }

    func forget(chat id: String) {
        stores.removeValue(forKey: id)?.stopFollowing()
        Cache.remove("chat-\(id)")
        chatPath.removeAll { $0.id == id }
        if selection == .chat(id) { selection = .draft }
    }

    func newChat(profile: String? = nil, text: String = "", noMemory: Bool = false) {
        // What you typed but did not send is still there.
        let old = draft
        draft = ChatStore()
        draft.profileID = profile
        draft.noMemory = noMemory
        draft.text = text
        if text.isEmpty, old.id == nil, !old.isSending { (draft.text, draft.attachments) = (old.text, old.attachments.filter { $0.artifact != nil }) }
        open(.draft)
    }

    private static let lastChatKey = "lastChat"

    var currentChat: String? {
        #if os(macOS)
        if case .chat(let id) = selection { id } else { nil }
        #else
        tab == .chats ? chatPath.last?.id : nil
        #endif
    }

    func rememberChat() {
        guard phase == .signedIn else { return }
        UserDefaults.standard.set(currentChat.map { ["id": $0, "at": Date.now] as [String: Any] }, forKey: Self.lastChatKey)
    }

    /// Goes back to the chat you were in, if that was within the last hour.
    private func restoreLastChat() {
        guard !hasOpenedSomething, phase != .signedIn else { return }
        guard let last = UserDefaults.standard.dictionary(forKey: Self.lastChatKey), let id = last["id"] as? String,
              let date = last["at"] as? Date, date.timeIntervalSinceNow > -3600 else { return }
        open(.chat(id))
    }

    /// Speaks with the assistant in a new chat.
    func talk(volume: Double? = nil) {
        #if os(iOS)
        voiceRequest = VoiceRequest(volume: volume)
        #else
        newChat()
        Voice.shared.listen(in: draft)
        #endif
    }

    func open(_ place: Place) {
        hasOpenedSomething = true
        selection = place
        switch place {
        case .chat(let id):
            tab = .chats
            chatPath = [store(for: id)]
        case .draft:
            tab = .chats
            chatPath = [draft]
        case .inbox:
            tab = .inbox
        case .feature(let feature):
            tab = .manage
            managePath = [feature]
        }
    }

    func open(_ url: URL) {
        guard url.scheme == DeepLink.scheme else { return }
        switch url.host() {
        case "chat": if let id = UUID(uuidString: url.lastPathComponent) { open(.chat(id.uuidString.lowercased())) }
        case "new": newChat()
        case "inbox": open(.inbox)
        case "manage": if let feature = Feature(rawValue: url.lastPathComponent) { open(.feature(feature)) }
        default: break
        }
    }
}
