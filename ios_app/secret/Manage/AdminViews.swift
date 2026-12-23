import SwiftUI
import UniformTypeIdentifiers

struct UsersView: View {
    @Environment(AppModel.self) private var app
    @State private var status: String?

    var body: some View {
        ResourceList("/v1/users", query: ["status": status], empty: Empty("No users", "person.2", "Nobody matches.")) {
            Picker("Show", selection: $status) {
                Text("Everyone").tag(String?.none)
                ForEach(["pending", "active", "suspended", "rejected"], id: \.self) { Text($0.capitalized).tag(Optional($0)) }
            }
        } row: { (user: User) in
            NavigationLink { UserDetail(id: user.id).navigationTitle(user.displayName) } label: {
                Row(user.displayName, "@\(user.handle) · \(user.role)", icon: "person.crop.circle") { StatePill(state: user.status) }
            }
            .swipeActions(edge: .leading) {
                if user.status == "pending" {
                    Button("Approve", systemImage: "checkmark") { app.perform { try await app.api.call("POST", "/v1/users/\(user.id)/approve") } }.tint(.green)
                }
            }
        }
    }
}

private struct UserDetail: View {
    let id: String
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss

    private var path: String { "/v1/users/\(id)" }

    var body: some View {
        Loading { try await app.api.get(path) as User } content: { user in
            let isMe = user.id == app.me?.user.id
            Form {
                Section {
                    LabeledContent("Handle", value: "@\(user.handle)")
                    LabeledContent("State") { StatePill(state: user.status) }
                    LabeledContent("Joined", value: user.createdAt.full)
                }
                if !isMe {
                    Section {
                        switch user.status {
                        case "pending":
                            action("Approve", "approve")
                            action("Reject", "reject", role: .destructive)
                        case "rejected": action("Approve", "approve")
                        case "suspended": action("Let Back In", "reactivate")
                        default:
                            Button("Suspend", role: .destructive) {
                                app.confirm("Suspend \(user.displayName)?", "All their sessions end at once.", button: "Suspend") { try await app.api.call("POST", path + "/suspend") }
                            }
                        }
                    }
                }
                if app.may("permissions.manage") {
                    Section {
                        Picker("Role", selection: Binding(get: { user.role }, set: { role in
                            app.confirm("Make \(user.displayName) \(role == "admin" ? "an administrator" : "a user")?", "Their permissions go back to the role’s defaults.", button: "Change") {
                                try await app.api.call("PUT", path + "/role", ["role": .string(role), "confirm": true])
                            }
                        })) { Text("User").tag("user"); Text("Administrator").tag("admin") }
                    }
                    Section("Permissions") {
                        // An administrator has all there are, so together these are the ones that exist.
                        ForEach(Set(app.me?.user.permissions ?? []).union(user.permissions).sorted(), id: \.self) { permission in
                            let isAllowed = user.permissions.contains(permission)
                            Toggle(permission, isOn: Binding(get: { isAllowed }, set: { allowed in
                                app.confirm("\(allowed ? "Give" : "Take away") “\(permission)”?", user.displayName, button: allowed ? "Give" : "Take Away") {
                                    try await app.api.call("PUT", "\(path)/permissions/\(API.escape(permission))", ["allowed": .bool(allowed), "confirm": true])
                                }
                            }))
                            .contextMenu {
                                Button("Use the Role’s Default") {
                                    app.perform { try await app.api.call("DELETE", "\(path)/permissions/\(API.escape(permission))", query: ["confirm": "true"]) }
                                }
                            }
                        }
                    }
                }
                if !isMe {
                    Section {
                        Button("Delete User", role: .destructive) {
                            app.confirm("Delete \(user.displayName)?", "Everything they own is deleted too. This cannot be undone.") {
                                try await app.api.call("DELETE", path, query: ["confirm": "true"])
                                dismiss()
                            }
                        }
                    }
                }
            }
            .formStyle(.grouped)
        }
    }

    private func action(_ title: String, _ name: String, role: ButtonRole? = nil) -> some View {
        AsyncButton(title, role: role) {
            try await app.api.call("POST", "\(path)/\(name)")
            app.changed()
        }
    }
}

struct AuditView: View {
    @State private var search = ""
    @State private var action = ""

    var body: some View {
        ResourceList("/v1/audit-log", query: ["action": action.isEmpty ? nil : action], empty: Empty("Nothing here", Feature.audit.icon, "No entries match.")) { (entry: AuditEntry) in
            DisclosureGroup {
                CodeBox(text: entry.detail.pretty)
                if let actor = entry.actorId { Text("By \(actor)").font(.caption).foregroundStyle(.secondary).textSelection(.enabled) }
            } label: { Row(entry.action, "\(entry.target)\n\(entry.createdAt.full)\(entry.actorId == nil ? " · by the server" : "")") }
        }
        .searchable(text: $search, prompt: "Action, such as setting.change")
        .verbatimInput()
        .task(id: search) {
            try? await Task.sleep(for: .milliseconds(400))
            if !Task.isCancelled { action = search.trimmingCharacters(in: .whitespaces) }
        }
    }
}

struct ServerView: View {
    @Environment(AppModel.self) private var app
    @State private var isImporting = false
    @State private var editing: Setting?

    var body: some View {
        Loading {
            async let status: ServerStatus = app.api.get("/v1/status")
            async let push: PushStatus = app.api.get("/v1/push")
            async let settings: Page<Setting> = app.api.get("/v1/settings")
            return try await (status, push, settings.items.filter { $0.key.hasPrefix("apns.") })
        } content: { status, push, settings in
            Form {
                Section {
                    LabeledContent("Address", value: app.api.server.absoluteString)
                    LabeledContent("Version", value: status.version)
                    LabeledContent("Running for", value: Duration.seconds(status.uptimeSeconds).formatted(.units(allowed: [.days, .hours, .minutes], maximumUnitCount: 2)))
                    LabeledContent("Postgres", value: status.postgresVersion)
                    LabeledContent("Database answers in", value: "\(status.databaseLatencyMs.formatted(.number.precision(.fractionLength(1)))) ms")
                    if status.pendingMigrations > 0 { Label("\(status.pendingMigrations) migrations to run", systemImage: "exclamationmark.triangle").foregroundStyle(.orange) }
                    if status.developmentMode { Label("Development mode", systemImage: "hammer").foregroundStyle(.orange) }
                }
                Section {
                    LabeledContent("Notifications", value: push.ready ? "Ready" : "Not set up")
                    if !push.missing.isEmpty { LabeledContent("Missing", value: push.missing.joined(separator: ", ")) }
                    LabeledContent("Key", value: push.keySavedAt.map { "Saved \($0.relative)" } ?? "None")
                    Button(push.keySavedAt == nil ? "Add the .p8 Key…" : "Replace the .p8 Key…") { isImporting = true }
                    if push.keySavedAt != nil {
                        Button("Remove the Key", role: .destructive) {
                            app.confirm("Remove the push key?", "No more notifications are sent.", button: "Remove") { try await app.api.call("DELETE", "/v1/push/key") }
                        }
                    }
                    ForEach(settings) { setting in Button { editing = setting } label: { SettingLabel(setting: setting) }.buttonStyle(.plain) }
                } header: { Text("Apple Push") } footer: {
                    Text("Make a key for the Apple Push Notification service in your developer account. For this app, the topic is \(Bundle.main.bundleIdentifier ?? "").")
                }
            }
            .formStyle(.grouped)
        }
        .fileImporter(isPresented: $isImporting, allowedContentTypes: [UTType(filenameExtension: "p8") ?? .data, .data]) { result in
            app.perform {
                let key = String(decoding: try Files.read(try result.get()), as: UTF8.self)
                try await app.api.call("PUT", "/v1/push/key", ["key": .string(key)])
            }
        }
        .sheet(item: $editing) { SettingEditor(setting: $0, rule: nil) }
    }
}
