import SwiftUI
#if os(iOS)
import BackgroundTasks
#endif

@main
struct secretApp: App {
    #if os(macOS)
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    #else
    @UIApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    #endif
    @State private var app = AppModel.shared

    #if os(macOS)
    init() {
        // Selections and focus rings do not follow the tint. In this app they are close to the chosen accent colour, whatever the system uses.
        UserDefaults.standard.set(Appearance.shared.look.accent.systemNumber, forKey: "AppleAccentColor")
    }
    #endif

    var body: some Scene {
        #if os(macOS)
        // One window: its place in the app is shared state, which notifications and links steer.
        Window("Secret", id: "main") { root.frame(minWidth: 760, minHeight: 480) }
            .defaultSize(width: 1100, height: 760)
            .commands {
                CommandGroup(replacing: .newItem) {
                    Button("New Chat") { app.newChat() }.keyboardShortcut("n")
                    Button("New Chat Without Memory") { app.newChat(noMemory: true) }.keyboardShortcut("n", modifiers: [.command, .shift])
                }
                CommandGroup(replacing: .appSettings) {
                    Button("Settings…") { app.open(.feature(.settings)) }.keyboardShortcut(",")
                }
                CommandMenu("Go") {
                    Button("Search Chats") { app.isSearching = true }.keyboardShortcut("k")
                    Button("Inbox") { app.open(.inbox) }.keyboardShortcut("i", modifiers: [.command, .shift])
                }
            }
        #else
        WindowGroup { root }
            .backgroundTask(.appRefresh(InboxRefresh.id)) { await InboxRefresh.run() }
        #endif
    }

    private var root: some View {
        RootView()
            .environment(app)
            .modifier(AppearanceRoot())
            .onOpenURL { app.open($0) }
    }
}

#if os(iOS)
/// iOS lets the app look at the inbox now and then while it is closed.
enum InboxRefresh {
    nonisolated static let id = "com.umangsurana.secret.refresh"

    static func schedule() {
        guard AppModel.shared.phase == .signedIn, AppModel.shared.approvesAutomatically || Push.delivers == false else { return }
        let request = BGAppRefreshTaskRequest(identifier: id)
        request.earliestBeginDate = .now.addingTimeInterval(15 * 60)
        try? BGTaskScheduler.shared.submit(request)
    }

    static func run() async {
        await AppModel.shared.ready()
        schedule()
        await AppModel.shared.refreshInbox()
    }
}
#endif
