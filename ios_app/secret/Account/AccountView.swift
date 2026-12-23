import AuthenticationServices
import SwiftUI

struct AccountView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.authorizationController) private var controller
    @State private var passkeyToRename: Passkey?
    @State private var name = ""
    @State private var codes: String?

    private struct Everything: Sendable { let passkeys: PasskeyList; let sessions: [Session] }

    var body: some View {
        Loading {
            async let passkeys: PasskeyList = app.api.get("/v1/passkeys")
            async let sessions: Page<Session> = app.api.get("/v1/sessions")
            return try await Everything(passkeys: passkeys, sessions: sessions.items)
        } content: { content($0) }
        .alert("Rename Passkey", isPresented: Binding(get: { passkeyToRename != nil }, set: { if !$0 { passkeyToRename = nil } }), presenting: passkeyToRename) { passkey in
            TextField("Name", text: $name)
            Button("Rename") { app.perform { try await app.api.call("PUT", "/v1/passkeys/\(passkey.id)", ["name": .string(name)]) } }
            Button("Cancel", role: .cancel) {}
        }
        .sheet(isPresented: Binding(get: { codes != nil }, set: { if !$0 { codes = nil } })) {
            OneTimeSecret(
                title: "Recovery Codes", note: "Each lets you in once if you lose your passkeys. The old ones no longer work. They are shown only now.",
                value: codes ?? "")
        }
    }

    private func content(_ all: Everything) -> some View {
        Form {
            if let me = app.me {
                Section {
                    LabeledContent("Name", value: me.user.displayName)
                    LabeledContent("Handle", value: "@\(me.user.handle)")
                    LabeledContent("Role", value: me.user.role.capitalized)
                    LabeledContent("Server", value: app.api.server.absoluteString)
                    if me.credential == "api_token" { LabeledContent("Signed in with", value: "API token") }
                }
            }
            Section("Passkeys") {
                ForEach(all.passkeys.items) { passkey in
                    Row(passkey.name, "\(passkey.domain) · \(passkey.lastUsedAt.map { "used \($0.relative)" } ?? "never used")", icon: "person.badge.key") {
                        Button("Rename", systemImage: "pencil") { name = passkey.name; passkeyToRename = passkey }
                            .labelStyle(.iconOnly).buttonStyle(.borderless)
                    }
                    .deletable(app, "Remove “\(passkey.name)”?", message: "You can no longer sign in with it.", button: "Remove", path: "/v1/passkeys/\(passkey.id)")
                }
                AsyncButton("Add a Passkey", systemImage: "plus") {
                    let challenge: Challenge = try await app.api.send("POST", "/v1/passkeys/start")
                    let answer = try await Passkeys(controller: controller).create(challenge)
                    try await app.api.call("POST", "/v1/passkeys/finish", answer)
                    app.changed()
                }
            }
            Section {
                LabeledContent("Recovery codes left", value: all.passkeys.recoveryCodesLeft.formatted())
                Button("Replace Recovery Codes") {
                    app.confirm("Replace your recovery codes?", "The old ones stop working.", button: "Replace") {
                        let new: RecoveryCodes = try await app.api.send("POST", "/v1/recovery-codes")
                        codes = new.recoveryCodes.joined(separator: "\n")
                    }
                }
            }
            Section("Signed in") {
                ForEach(all.sessions) { session in
                    let row = Row(session.client, "Last used \(session.lastUsedAt.relative)", icon: "laptopcomputer.and.iphone") {
                        if session.current { Text("This one").font(.caption).foregroundStyle(.secondary) }
                    }
                    if session.current {
                        row
                    } else {
                        row.deletable(app, "Sign out there?", message: session.client, button: "Sign Out", path: "/v1/sessions/\(session.id)")
                    }
                }
            }
            Section {
                AsyncButton("Sign Out", role: .destructive) { await app.signOut() }
            }
        }
        .formStyle(.grouped)
    }
}

struct TokensView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false
    @State private var token: String?

    var body: some View {
        ResourceList("/v1/api-tokens", empty: Empty("No API tokens", "key", "Tokens let scripts use your account.")) { (token: APIToken) in
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text(token.name)
                    Spacer()
                    if let end = token.expiresAt { Text(end < .now ? "Expired" : "Until \(end.formatted(date: .abbreviated, time: .omitted))").font(.caption).foregroundStyle(.secondary) }
                }
                Text("Made \(token.createdAt.relative) · \(token.lastUsedAt.map { "used \($0.relative)" } ?? "never used")").font(.subheadline).foregroundStyle(.secondary)
                Text(token.scopes.joined(separator: ", ")).font(.caption.monospaced()).foregroundStyle(.secondary)
            }
            .deletable(app, "Delete “\(token.name)”?", message: "It stops working at once.", path: "/v1/api-tokens/\(token.id)")
        }
        .toolbar { Button("Add", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { TokenEditor { token = $0 } }
        .sheet(isPresented: Binding(get: { token != nil && !isAdding }, set: { if !$0 { token = nil } })) {
            OneTimeSecret(title: "New Token", note: "Copy it now. It is not shown again.", value: token ?? "")
        }
    }
}

private struct TokenEditor: View {
    let onCreate: (String) -> Void
    @Environment(AppModel.self) private var app
    @State private var name = ""
    @State private var scopes: Set<String> = []
    @State private var expires = true
    @State private var end = Date.now.addingTimeInterval(90 * 86400)

    var body: some View {
        EditorSheet(title: "New Token", action: "Create", canSave: !name.isEmpty) {
            let created: APITokenCreated = try await app.api.send("POST", "/v1/api-tokens", [
                "name": .string(name), "scopes": .of(scopes.sorted()), "expires_at": .of(expires ? end : nil),
            ])
            onCreate(created.token)
            return true
        } fields: {
            Section {
                TextField("Name", text: $name)
                Toggle("Expires", isOn: $expires)
                if expires { DatePicker("On", selection: $end, in: Date.now..., displayedComponents: .date) }
            }
            Section("Permissions") { CheckList(options: app.me?.permissions ?? [], selection: $scopes) }
        }
    }
}

/// Any number of some names.
struct CheckList: View {
    let options: [String]
    @Binding var selection: Set<String>

    var body: some View {
        ForEach(options, id: \.self) { option in
            Toggle(option, isOn: Binding(
                get: { selection.contains(option) },
                set: { if $0 { selection.insert(option) } else { selection.remove(option) } }))
        }
    }
}
