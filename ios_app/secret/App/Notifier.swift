import Foundation
import UserNotifications

/// Notifications you can answer without opening the app. The server sends them; if it is not
/// set up for that, the app shows its own for as long as it runs.
enum Notifier {
    private enum Category {
        static let approval = "secret.approval", guarded = "secret.approval.guarded"
        static let question = "secret.question", questions = "secret.questions", chat = "secret.chat"
    }
    private enum Action {
        static let allow = "allow", deny = "deny", answer = "answer", dismiss = "dismiss", reply = "reply"
    }

    private static var center: UNUserNotificationCenter { .current() }
    /// What was already shown since the app started.
    private static var shown: Set<String> = []

    static func prepare() {
        let allow = UNNotificationAction(identifier: Action.allow, title: "Allow", options: .authenticationRequired)
        let deny = UNNotificationAction(identifier: Action.deny, title: "Deny", options: [.authenticationRequired, .destructive])
        let answer = UNTextInputNotificationAction(
            identifier: Action.answer, title: "Answer", options: .authenticationRequired, textInputButtonTitle: "Send", textInputPlaceholder: "Your answer")
        let dismiss = UNNotificationAction(identifier: Action.dismiss, title: "Dismiss", options: .authenticationRequired)
        let reply = UNTextInputNotificationAction(
            identifier: Action.reply, title: "Reply", options: .authenticationRequired, textInputButtonTitle: "Send", textInputPlaceholder: "Message")
        func category(_ id: String, _ actions: [UNNotificationAction]) -> UNNotificationCategory {
            UNNotificationCategory(identifier: id, actions: actions, intentIdentifiers: [])
        }
        center.setNotificationCategories([
            category(Category.approval, [allow, deny]), category(Category.guarded, [deny]),
            category(Category.question, [answer, dismiss]), category(Category.questions, [dismiss]), category(Category.chat, [reply]),
        ])
    }

    // MARK: Showing

    /// Shows what is new in the inbox, and takes away what was settled.
    static func sync(_ approvals: [Approval], _ questions: [Question]) {
        guard Push.delivers == false else { return }
        let waiting = Set(approvals.map(\.id) + questions.map(\.id))
        let new = waiting.subtracting(shown)
        shown.formUnion(waiting)
        Task {
            let delivered = await center.deliveredNotifications().map(\.request)
            let settled = delivered.filter { ($0.content.userInfo["item_id"] as? String).map { !waiting.contains($0) } ?? false }
            if !settled.isEmpty { center.removeDeliveredNotifications(withIdentifiers: settled.map(\.identifier)) }

            // They stay in Notification Center when the app is opened again.
            let old = Set(delivered.map(\.identifier))
            guard !new.subtracting(old).isEmpty, let wishes = await Wishes.load(), wishes.waiting else { return }
            let isGuarded = UserDefaults.standard.bool(forKey: AppLock.approveKey)
            for item in approvals where new.contains(item.id) && !old.contains(item.id) {
                show(item.id, "Allow \(item.tool)?", item.reason, chat: item.chatId, item: item.id, isGuarded ? Category.guarded : Category.approval, wishes)
            }
            for item in questions where new.contains(item.id) && !old.contains(item.id) {
                let text = item.questions.map { asked in
                    ([asked.question] + asked.options.map { "• \($0)" }).joined(separator: "\n")
                }.joined(separator: "\n")
                show(item.id, "The assistant has a question", text, chat: item.chatId, item: item.id,
                     item.questions.count == 1 ? Category.question : Category.questions, wishes)
            }
        }
    }

    static func finished(_ store: ChatStore, status: String) {
        guard Push.delivers == false, let chat = store.id, status != "stopped" else { return }
        let text = store.messages.last { !$0.isUser }.flatMap { ReplyReader.speakable($0.text) } ?? ""
        let title = store.title
        Task {
            guard let wishes = await Wishes.load(), wishes.finished else { return }
            show(UUID().uuidString, status == "complete" ? title : "\(title): stopped", String(text.prefix(300)), chat: chat, item: nil, Category.chat, wishes)
        }
    }

    private static func show(_ id: String, _ title: String, _ body: String, chat: String?, item: String?, _ category: String, _ wishes: Wishes) {
        let content = UNMutableNotificationContent()
        content.title = wishes.showsContent ? title : "Secret"
        content.body = wishes.showsContent ? body : item == nil ? "An answer is ready." : "Something waits for you."
        content.sound = .default
        content.categoryIdentifier = category
        if let chat { content.threadIdentifier = chat }
        var info: [String: String] = [:]
        info["chat_id"] = chat
        info["item_id"] = item
        content.userInfo = info
        center.add(UNNotificationRequest(identifier: id, content: content, trigger: nil))
    }

    private static func failed(_ error: Error, chat: String?) {
        guard !error.isCancellation else { return }
        let content = UNMutableNotificationContent()
        content.title = "That didn’t work"
        content.body = error.localizedDescription
        if let chat { content.userInfo = ["chat_id": chat] }
        center.add(UNNotificationRequest(identifier: UUID().uuidString, content: content, trigger: nil))
    }

    static func clear() {
        shown = []
        center.removeAllDeliveredNotifications()
    }

    /// What you chose to be told about.
    private struct Wishes {
        var waiting = true, finished = true, showsContent = true

        /// Nothing if it is quiet now, or if your choices are not known.
        static func load() async -> Wishes? {
            guard let page: Page<Setting> = try? await AppModel.shared.api.get("/v1/settings") else { return nil }
            let settings = page.items.filter { $0.key.hasPrefix("notifications.") }
            func isOn(_ name: String) -> Bool { settings.first { $0.key == "notifications.\(name)" }?.value.bool ?? true }
            guard !settings.contains(where: { $0.value.string.map { isQuiet($0) } ?? false }) else { return nil }
            return Wishes(waiting: isOn("waiting"), finished: isOn("response_finished"), showsContent: isOn("show_content"))
        }
    }

    /// Whether now is within hours like `22:00-07:00`.
    static func isQuiet(_ hours: String, now: Date = .now) -> Bool {
        let times = hours.split(separator: "-").map { $0.split(separator: ":").compactMap { Int($0.trimmingCharacters(in: .whitespaces)) } }
        guard times.count == 2, times.allSatisfy({ $0.count == 2 }) else { return false }
        let (start, end) = (times[0][0] * 60 + times[0][1], times[1][0] * 60 + times[1][1])
        let clock = Calendar.current.dateComponents([.hour, .minute], from: now)
        let minute = (clock.hour ?? 0) * 60 + (clock.minute ?? 0)
        return start <= end ? (start..<end).contains(minute) : minute >= start || minute < end
    }

    // MARK: Answering

    /// False if the notification was only tapped.
    static func handle(_ action: String, chat: String?, item: String?, text: String?) async -> Bool {
        guard [Action.allow, Action.deny, Action.answer, Action.dismiss, Action.reply].contains(action) else { return false }
        let app = AppModel.shared
        await app.ready()
        do {
            guard app.phase == .signedIn else { throw APIError(status: 401, code: "signed_out", message: "Open Secret and sign in first.") }
            let words = text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            switch action {
            case Action.allow:
                guard let item else { return true }
                // Face ID cannot be asked for from here.
                guard !UserDefaults.standard.bool(forKey: AppLock.approveKey) else {
                    throw APIError(status: 0, code: "guarded", message: "Open Secret to confirm this approval.")
                }
                try await app.api.call("POST", "/v1/approvals/\(item)/approve", ["always": false])
            case Action.deny:
                guard let item else { return true }
                try await app.api.call("POST", "/v1/approvals/\(item)/deny", ["note": nil])
            case Action.answer:
                guard let item, !words.isEmpty else { return true }
                let page: Page<Question> = try await app.api.get("/v1/questions")
                guard let question = page.items.first(where: { $0.id == item }), let asked = question.questions.first, question.questions.count == 1 else {
                    throw APIError(status: 404, code: "gone", message: "This question was already settled.")
                }
                let choice = asked.options.first { $0.localizedCaseInsensitiveCompare(words) == .orderedSame }
                let answer: JSON = ["choices": .of(choice.map { [$0] } ?? []), "text": choice == nil ? .string(words) : nil]
                try await app.api.call("POST", "/v1/questions/\(item)/answer", ["answers": [answer]])
            case Action.dismiss:
                guard let item else { return true }
                try await app.api.call("POST", "/v1/questions/\(item)/dismiss")
            default:
                guard let chat, !words.isEmpty else { return true }
                let store = app.store(for: chat)
                await store.load()
                guard await store.send(words) else {
                    let reason = store.error ?? "The assistant is still busy with the last message."
                    store.error = nil
                    throw APIError(status: 0, code: "busy", message: reason)
                }
            }
            await app.refreshInbox()
        } catch { failed(error, chat: chat) }
        return true
    }
}
