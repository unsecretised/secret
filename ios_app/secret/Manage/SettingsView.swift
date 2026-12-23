import SwiftUI

/// What a setting accepts. The server describes this in its API document.
struct SettingRule: Sendable {
    var type = "string"
    var options: [String] = []
    var minimum: Int?
    var maximum: Int?
    var hint: String?

    @MainActor private static var cached: (server: URL, rules: [String: SettingRule])?

    static func load(_ api: API) async throws -> [String: SettingRule] {
        if let cached, cached.server == api.server { return cached.rules }
        let document = try JSONDecoder().decode(JSON.self, from: await api.data("GET", "/v1/openapi.json"))
        let prefix = "/v1/settings/"
        var rules: [String: SettingRule] = [:]
        for (path, operations) in document["paths"]?.object ?? [:] where path.hasPrefix(prefix) {
            guard let value = operations["put"]?["requestBody"]?["content"]?["application/json"]?["schema"]?["properties"]?["value"] else { continue }
            rules[String(path.dropFirst(prefix.count))] = SettingRule(
                type: value["type"]?.string ?? "string", options: (value["enum"]?.array ?? []).compactMap(\.string),
                minimum: value["minimum"]?.int, maximum: value["maximum"]?.int, hint: value["description"]?.string)
        }
        cached = (api.server, rules)
        return rules
    }
}

/// Every setting: yours and the server's, or what applies to one profile or chat.
struct SettingsView: View {
    var profileID: String?
    var chatID: String?
    @Environment(AppModel.self) private var app
    @State private var search = ""
    @State private var editing: Setting?
    @AppStorage(Composer.placeholderKey) private var placeholder = ""

    private var isGeneral: Bool { profileID == nil && chatID == nil }

    var body: some View {
        Loading {
            async let settings: Page<Setting> = app.api.get("/v1/settings", ["profile_id": profileID, "chat_id": chatID])
            async let rules = SettingRule.load(app.api)
            return try await (settings.items, rules)
        } content: { settings, rules in
            let shown = settings.filter { setting in
                (profileID == nil || setting.scopes.contains("profile")) && (chatID == nil || setting.scopes.contains("chat"))
                    && (search.isEmpty || (setting.key + setting.summary).localizedCaseInsensitiveContains(search))
            }
            let groups = Dictionary(grouping: shown) { String($0.key.prefix { $0 != "." }) }
            Form {
                if isGeneral, search.isEmpty {
                    DeviceSettings()
                    ApprovalModePicker()
                    Section("Chat") {
                        NavigationLink("Voice") { VoiceSettingsView().backdrop().navigationTitle("Voice") }
                        NavigationLink("Snippets") { SnippetsView().backdrop().navigationTitle("Snippets") }
                        LabeledContent("Message box hint") { TextField("Message box hint", text: $placeholder, prompt: Text("Message")).labelsHidden().multilineTextAlignment(.trailing) }
                    }
                    Section { NavigationLink("Changes") { SettingChangesView().backdrop().navigationTitle("Changes") } }
                }
                ForEach(groups.keys.sorted(), id: \.self) { group in
                    Section(Self.title(group)) {
                        ForEach(groups[group] ?? []) { setting in
                            Button { editing = setting } label: { SettingLabel(setting: setting) }.buttonStyle(.plain)
                        }
                    }
                }
            }
            .formStyle(.grouped)
            .sheet(item: $editing) { SettingEditor(setting: $0, rule: rules[$0.key], profileID: profileID, chatID: chatID) }
        }
        .searchable(text: $search, prompt: "Search settings")
    }

    static func title(_ name: String) -> String {
        ["api": "API", "apns": "Apple Push", "auth": "Signing In", "mcp": "MCP", "claude_code": "Claude Code"][name]
            ?? name.replacing("_", with: " ").capitalized
    }
}

struct SettingLabel: View {
    let setting: Setting

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline) {
                Text(setting.key.drop { $0 != "." }.dropFirst().replacing("_", with: " ").capitalized(with: nil))
                Spacer(minLength: 12)
                Text(setting.value.short).lineLimit(1).foregroundStyle(setting.source == "default" ? AnyShapeStyle(.secondary) : AnyShapeStyle(.tint))
            }
            Text(setting.summary).font(.footnote).foregroundStyle(.secondary)
        }
        .contentShape(.rect)
    }
}

/// What is kept on this device only.
private struct DeviceSettings: View {
    @AppStorage(AppLock.lockKey) private var locks = false
    @AppStorage(AppLock.approveKey) private var asksToApprove = false
    #if os(iOS)
    @AppStorage("liveActivities") private var liveActivities = true
    #endif

    var body: some View {
        Section("This Device") {
            // Turning either off must be as hard as getting past it.
            Toggle("Lock the app", isOn: guarded($locks))
            Toggle("Confirm approvals with \(Self.method)", isOn: guarded($asksToApprove))
            #if os(iOS)
            Toggle("Show answers as Live Activities", isOn: $liveActivities)
            #endif
        }
    }

    private static var method: String {
        #if os(macOS)
        "Touch ID"
        #else
        "Face ID"
        #endif
    }

    private func guarded(_ value: Binding<Bool>) -> Binding<Bool> {
        Binding(get: { value.wrappedValue }, set: { new in
            Task { if await AppLock.shared.ask("Change how Secret is protected") { value.wrappedValue = new } }
        })
    }
}

struct SettingEditor: View {
    let setting: Setting
    let rule: SettingRule?
    var profileID: String?
    var chatID: String?
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var scope: String
    @State private var isOn: Bool
    @State private var text: String
    @State private var isConfirming = false

    init(setting: Setting, rule: SettingRule?, profileID: String? = nil, chatID: String? = nil) {
        (self.setting, self.rule, self.profileID, self.chatID) = (setting, rule, profileID, chatID)
        let fixed = chatID != nil ? "chat" : profileID != nil ? "profile" : nil
        _scope = State(initialValue: fixed ?? (setting.scopes.contains("user") ? "user" : "system"))
        _isOn = State(initialValue: setting.value.bool ?? false)
        _text = State(initialValue: setting.value.array.map { $0.compactMap(\.string).joined(separator: "\n") }
            ?? (setting.value.string ?? (setting.value == .null ? "" : setting.value.short)))
    }

    private var scopes: [String] {
        if chatID != nil || profileID != nil { return [scope] }
        return setting.scopes.filter { $0 == "user" || ($0 == "system" && app.may("system.configure")) }
    }
    private var type: String { rule?.type ?? (setting.value.bool != nil ? "boolean" : setting.value.int != nil ? "integer" : setting.value.array != nil ? "array" : "string") }
    private var query: Query { ["scope": scope, "profile_id": profileID, "chat_id": chatID, "confirm": setting.needsConfirmation ? "true" : nil] }
    private var path: String { "/v1/settings/\(setting.key)" }

    private var value: JSON? {
        switch type {
        case "boolean": .bool(isOn)
        case "integer": Int(text).flatMap { ($0 >= rule?.minimum ?? .min && $0 <= rule?.maximum ?? .max) ? .int($0) : nil }
        case "number": Double(text).map(JSON.double)
        case "array": .of(text.split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty })
        default: .string(text)
        }
    }

    var body: some View {
        EditorSheet(title: setting.key, canSave: value != nil && scopes.contains(scope) && (!setting.needsConfirmation || isConfirming)) {
            guard let value else { return false }
            let result: WriteResult = try await app.api.send("PUT", path, ["value": value, "confirm": .bool(setting.needsConfirmation)], query: query)
            if result.needsRestart { app.alert = "Saved. It takes effect after the server restarts." }
            return true
        } fields: {
            Section {
                switch type {
                case "boolean": Toggle("On", isOn: $isOn)
                case "array": TextArea(prompt: "One on each line", text: $text, isCode: true)
                case _ where !(rule?.options.isEmpty ?? true):
                    Picker("Value", selection: $text) { ForEach(rule?.options ?? [], id: \.self) { Text($0) } }
                default: TextField("Value", text: $text).verbatimInput()
                }
            } footer: {
                VStack(alignment: .leading, spacing: 4) {
                    Text(setting.summary)
                    if let hint = rule?.hint { Text(hint.prefix(1).uppercased() + hint.dropFirst() + ".") }
                    if let low = rule?.minimum, let high = rule?.maximum { Text("From \(low.formatted()) to \(high.formatted()).") }
                    if setting.needsRestart { Text("Takes effect after the server restarts.") }
                }
            }
            Section {
                if scopes.count > 1 {
                    Picker("Applies to", selection: $scope) { ForEach(scopes, id: \.self) { Text($0 == "system" ? "Everyone" : "Me").tag($0) } }
                }
                if scopes.isEmpty { Text("Only administrators can change this.").foregroundStyle(.secondary) }
                LabeledContent("Comes from", value: setting.source.capitalized)
                LabeledContent("Default", value: setting.default.short)
                if setting.needsConfirmation { Toggle("I know that this affects security", isOn: $isConfirming) }
            }
            if !scopes.isEmpty {
                Section {
                    AsyncButton("Reset", role: .destructive) {
                        try await app.api.call("DELETE", path, query: query)
                        app.changed()
                        dismiss()
                    }
                    .disabled(setting.needsConfirmation && !isConfirming)
                } footer: { Text("Removes the value stored for \(["system": "everyone", "user": "you"][scope] ?? "this \(scope)"), so that the next one applies.") }
            }
        }
    }
}

private struct SettingChangesView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        ResourceList("/v1/setting-changes", empty: Empty("No changes", "clock.arrow.circlepath", "")) { (change: SettingChange) in
            Row(change.key, "\(text(change.oldValue)) → \(text(change.newValue))\n\(change.createdAt.full) · \(change.scope)\(change.undoOf == nil ? "" : " · undone")") {
                Button("Undo") {
                    app.confirm("Undo this change?", "\(change.key) goes back to \(text(change.oldValue)).", button: "Undo") {
                        let result: WriteResult = try await app.api.send("POST", "/v1/setting-changes/\(change.id)/undo", query: ["confirm": "true"])
                        if result.needsRestart { app.alert = "Undone. It takes effect after the server restarts." }
                    }
                }
                .buttonStyle(.bordered).controlSize(.small)
            }
        }
    }

    private func text(_ value: JSON?) -> String { value.map { $0 == .null ? "not set" : $0.short } ?? "not set" }
}

// MARK: Notifications

struct NotificationsView: View {
    @Environment(AppModel.self) private var app
    @State private var editing: Setting?

    private static let titles = [
        "notifications.response_finished": "Answers are ready", "notifications.waiting": "Something waits for me",
        "notifications.schedule_finished": "Schedules", "notifications.webhook_finished": "Webhooks", "notifications.job_finished": "Background commands",
        "notifications.assistant": "The assistant tells me something", "notifications.sign_up": "New sign-ups", "notifications.backup_failed": "Failed backups",
        "notifications.show_content": "Show what it says",
    ]

    var body: some View {
        Loading {
            async let settings: Page<Setting> = app.api.get("/v1/settings")
            async let devices: Page<Device> = app.api.get("/v1/devices")
            async let push: PushStatus = app.api.get("/v1/push")
            return try await (settings.items.filter { $0.key.hasPrefix("notifications.") }, devices.items, push)
        } content: { settings, devices, push in
            Form {
                if !push.ready {
                    Section {
                        Label("The server cannot send notifications yet.", systemImage: "bell.slash")
                        if !push.missing.isEmpty { Text("Missing: \(push.missing.joined(separator: ", "))").font(.footnote) }
                        if app.may("system.configure") { Button("Set Up") { app.open(.feature(.server)) } }
                    }
                }
                Section { NavigationLink("History") { NotificationHistory().backdrop().navigationTitle("History") } }
                Section("Tell me about") {
                    ForEach(settings.filter { $0.value.bool != nil }) { setting in
                        Toggle(isOn: Binding(get: { setting.value.bool ?? false }, set: { set(setting, .bool($0)) })) {
                            Text(Self.titles[setting.key] ?? setting.summary)
                            if setting.key == "notifications.show_content" { Text("Otherwise, only that there is something.") }
                        }
                    }
                }
                Section {
                    ForEach(settings.filter { $0.value.bool == nil }) { setting in
                        Button { editing = setting } label: { SettingLabel(setting: setting) }.buttonStyle(.plain)
                    }
                }
                Section("Devices") {
                    ForEach(devices) { device in
                        Row(device.name, "Since \(device.createdAt.relative)", icon: "iphone.gen3") {
                            AsyncButton("Test") { try await app.api.call("POST", "/v1/devices/\(device.id)/test") }.buttonStyle(.bordered).controlSize(.small)
                        }
                        .deletable(app, "Remove “\(device.name)”?", message: "Nothing is sent there any more, until the app is opened again.", button: "Remove", path: "/v1/devices/\(device.id)")
                    }
                    if devices.isEmpty { Text("None yet. Allow notifications for Secret, and open the app again.").foregroundStyle(.secondary) }
                }
            }
            .formStyle(.grouped)
        }
        .sheet(item: $editing) { SettingEditor(setting: $0, rule: SettingRule(hint: "Hours like 22:00-07:00, or empty for none")) }
    }

    private func set(_ setting: Setting, _ value: JSON) {
        app.perform { try await app.api.call("PUT", "/v1/settings/\(setting.key)", ["value": value], query: ["scope": "user"]) }
    }

    private struct NotificationHistory: View {
        @Environment(AppModel.self) private var app

        var body: some View {
            ResourceList("/v1/notifications", empty: Empty("Nothing yet", "bell", "What you were told in the last 30 days appears here.")) { (item: NotificationItem) in
                Button { if let chat = item.chatId { app.open(.chat(chat)) } } label: {
                    Row(item.title, "\(item.body)\n\(item.error ?? item.createdAt.relative)") { StatePill(state: item.state) }
                }
                .buttonStyle(.plain).disabled(item.chatId == nil)
            }
        }
    }
}
