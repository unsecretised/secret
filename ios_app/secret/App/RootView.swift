import SwiftUI

struct RootView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.scenePhase) private var scenePhase
    @State private var lock = AppLock.shared

    var body: some View {
        @Bindable var app = app
        Group {
            switch app.phase {
            case .loading: ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            case .signedOut: SignInView()
            case .offline: OfflineView()
            case .signedIn: MainView()
            }
        }
        #if os(iOS)
        .overlay { if app.voiceRequest != nil, app.phase == .signedIn { VoiceModeView() } }
        #endif
        .overlay { if lock.isCovering, app.phase == .signedIn { LockView() } }
        .errorAlert($app.alert)
        .alert(
            app.confirmation?.title ?? "",
            isPresented: Binding(get: { app.confirmation != nil }, set: { if !$0 { app.confirmation = nil } }),
            presenting: app.confirmation
        ) { item in
            Button(item.button, role: .destructive) { app.perform(item.action) }
            Button("Cancel", role: .cancel) {}
        } message: { Text($0.message) }
        .task { await app.ready() }
        .task(id: scenePhase) {
            guard scenePhase == .active else { return }
            // Push tells us when the app is closed. While it is open, look from time to time.
            while !Task.isCancelled {
                await app.refreshInbox()
                try? await Task.sleep(for: .seconds(15))
            }
        }
        .onChange(of: scenePhase) { _, phase in
            lock.sceneChanged(to: phase)
            if phase != .active { app.rememberChat() }
            #if os(iOS)
            if phase == .background {
                Voice.shared.silence()
                InboxRefresh.schedule()
            }
            #endif
            if phase == .active, app.phase != .loading, app.connectionError != nil { Task { await app.connect() } }
        }
        .onChange(of: app.currentChat) { app.rememberChat() }
        .onReceive(NotificationCenter.default.publisher(for: .sessionRejected)) { note in
            // Ignore late answers to requests from an earlier session.
            if note.userInfo?["token"] as? String == app.api.token, app.phase == .signedIn {
                app.endSession()
                app.alert = "Your session has ended. Please sign in again."
            }
        }
    }
}

private struct OfflineView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        ContentUnavailableView {
            Label("Can’t reach your server", systemImage: "wifi.slash")
        } description: {
            Text(app.connectionError ?? "")
            Text(app.api.server.absoluteString)
        } actions: {
            AsyncButton("Try Again") { await app.connect() }.buttonStyle(.borderedProminent)
            Button("Use Another Server") { app.endSession() }
        }
    }
}

#if os(macOS)
struct MainView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        NavigationSplitView {
            Sidebar().navigationSplitViewColumnWidth(min: 220, ideal: 260, max: 380)
        } detail: {
            NavigationStack { detail }
                .id(app.selection)
        }
    }

    @ViewBuilder private var detail: some View {
        switch app.selection {
        case .chat(let id): ChatView(store: app.store(for: id))
        case .inbox: InboxView()
        case .feature(let feature): feature.screen.backdrop().navigationTitle(feature.title)
        case .draft, nil: ChatView(store: app.draft)
        }
    }
}

private struct Sidebar: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        @Bindable var app = app
        ChatList { chats in
            List(selection: $app.selection) {
                Label("New Chat", systemImage: "square.and.pencil").tag(Place.draft)
                Label("Inbox", systemImage: "tray").badge(app.inboxCount).tag(Place.inbox)
                chats
                ForEach(Feature.Group.allCases) { group in
                    let features = group.features.filter { $0.permission.map(app.may) ?? true }
                    if !features.isEmpty { FeatureGroup(group: group, features: features) }
                }
            }
        }
    }

    private struct FeatureGroup: View {
        let group: Feature.Group
        let features: [Feature]
        @AppStorage private var isExpanded: Bool

        init(group: Feature.Group, features: [Feature]) {
            (self.group, self.features) = (group, features)
            _isExpanded = AppStorage(wrappedValue: false, "sidebar.\(group.rawValue)")
        }

        var body: some View {
            Section(group.rawValue, isExpanded: $isExpanded) {
                ForEach(features) { Label($0.title, systemImage: $0.icon).tag(Place.feature($0)) }
            }
        }
    }
}
#else
struct MainView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        @Bindable var app = app
        TabView(selection: $app.tab) {
            Tab("Chats", systemImage: "bubble.left.and.bubble.right", value: .chats) {
                NavigationStack(path: $app.chatPath) {
                    ChatList { chats in List { chats } }
                        .backdrop()
                        .navigationTitle("Chats")
                        .toolbar {
                            ToolbarItem(placement: .primaryAction) {
                                Button("New Chat", systemImage: "square.and.pencil") { app.newChat() }
                            }
                        }
                        .navigationDestination(for: ChatStore.self) { ChatView(store: $0).toolbarVisibility(.hidden, for: .tabBar) }
                }
            }
            Tab("Inbox", systemImage: "tray", value: .inbox) {
                NavigationStack { InboxView() }
            }
            .badge(app.inboxCount)
            Tab("Manage", systemImage: "slider.horizontal.3", value: .manage) {
                NavigationStack(path: $app.managePath) { ManageView() }
            }
        }
    }
}

private struct ManageView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        List {
            if let user = app.me?.user {
                NavigationLink(value: Feature.account) {
                    Row(user.displayName, "@\(user.handle) · \(app.api.server.host() ?? "")", icon: "person.crop.circle.fill")
                }
            }
            ForEach(Feature.Group.allCases) { group in
                let features = group.features.filter { $0 != .account && ($0.permission.map(app.may) ?? true) }
                if !features.isEmpty {
                    Section(group.rawValue) {
                        ForEach(features) { feature in
                            NavigationLink(value: feature) { Label(feature.title, systemImage: feature.icon) }
                        }
                    }
                }
            }
        }
        .backdrop()
        .navigationTitle("Manage")
        .navigationDestination(for: Feature.self) { $0.screen.backdrop().navigationTitle($0.title).inlineTitle() }
    }
}
#endif
