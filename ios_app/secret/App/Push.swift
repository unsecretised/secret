import SwiftUI
import UserNotifications

/// Notifications from the server, and what happens when one is tapped.
enum Push {
    /// Whether the server's notifications reach this device. Not known until it was asked.
    private(set) static var delivers: Bool? { didSet { if delivers != oldValue { AppModel.shared.updateWatcher() } } }

    static func registrationFailed() { delivers = false }

    static func register() {
        Task {
            let center = UNUserNotificationCenter.current()
            guard (try? await center.requestAuthorization(options: [.alert, .sound, .badge])) == true else { return }
            #if os(macOS)
            NSApplication.shared.registerForRemoteNotifications()
            #else
            UIApplication.shared.registerForRemoteNotifications()
            #endif
        }
    }

    static func setBadge(_ count: Int) {
        UNUserNotificationCenter.current().setBadgeCount(count) { _ in }
    }

    static func send(_ token: Data) async {
        let app = AppModel.shared
        guard app.phase == .signedIn else { return }
        let hex = token.map { String(format: "%02x", $0) }.joined()
        do {
            try await app.api.call("POST", "/v1/devices", [
                "token": .string(hex), "name": .string(deviceName), "environment": .string(environment),
            ])
            let status: PushStatus = try await app.api.get("/v1/push")
            delivers = status.ready
        } catch {}
    }

    /// Which of Apple's servers knows this copy of the app: `sandbox` if it was signed for development.
    static var environment: String {
        #if os(macOS)
        let profile = Bundle.main.bundleURL.appending(path: "Contents/embedded.provisionprofile")
        #else
        let profile = Bundle.main.bundleURL.appending(path: "embedded.mobileprovision")
        #endif
        guard let data = try? Data(contentsOf: profile) else { return "production" }
        // A signed envelope around a property list, which is readable text.
        let text = String(decoding: data, as: UTF8.self)
        guard let key = text.range(of: "aps-environment</key>") else { return "production" }
        return text[key.upperBound...].prefix(60).contains("development") ? "sandbox" : "production"
    }

    /// The chat a notification is about. The server also groups notifications by chat.
    nonisolated static func chat(in content: UNNotificationContent) -> String? {
        let candidates = [content.userInfo["chat_id"] as? String, content.threadIdentifier]
        return candidates.compactMap { $0.flatMap(UUID.init(uuidString:)) }.first?.uuidString.lowercased()
    }
}

final class AppDelegate: NSObject, UNUserNotificationCenterDelegate {
    private func prepare() {
        UNUserNotificationCenter.current().delegate = self
        Notifier.prepare()
        NaturalVoice.shared.prepareIfUsed()
    }

    // With completion handlers, because the system wants them called on the main thread.
    // The `async` variants call them on another one, which can crash the app as it launches.

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification,
        withCompletionHandler done: @escaping @Sendable (UNNotificationPresentationOptions) -> Void
    ) {
        let chat = Push.chat(in: notification.request.content)
        Task { @MainActor in done(await self.presentation(chat)) }
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
        withCompletionHandler done: @escaping @Sendable () -> Void
    ) {
        let content = response.notification.request.content
        let chat = Push.chat(in: content)
        let item = content.userInfo["item_id"] as? String
        let action = response.actionIdentifier
        let text = (response as? UNTextInputNotificationResponse)?.userText
        Task { @MainActor in
            if !(await Notifier.handle(action, chat: chat, item: item, text: text)) { await self.open(chat) }
            done()
        }
    }

    private func presentation(_ chat: String?) async -> UNNotificationPresentationOptions {
        let app = AppModel.shared
        await app.refreshInbox()
        // No need to announce what is already on the screen.
        if let chat {
            #if os(macOS)
            if app.selection == .chat(chat), NSApplication.shared.isActive { return [] }
            #else
            if app.tab == .chats, app.chatPath.last?.id == chat { return [] }
            #endif
        }
        return [.banner, .sound, .list]
    }

    private func open(_ chat: String?) async {
        let app = AppModel.shared
        if let chat {
            app.open(.chat(chat))
            await app.store(for: chat).load()
        } else {
            app.open(.feature(.notifications))
        }
    }
}

#if os(macOS)
extension AppDelegate: NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) { prepare() }
    func application(_ application: NSApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        Task { await Push.send(deviceToken) }
    }
    func application(_ application: NSApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) { Push.registrationFailed() }
}
#else
extension AppDelegate: UIApplicationDelegate {
    func application(_ application: UIApplication, didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]? = nil) -> Bool {
        prepare()
        LiveAnswerActivity.endAll()
        return true
    }
    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        Task { await Push.send(deviceToken) }
    }
    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) { Push.registrationFailed() }
}
#endif
