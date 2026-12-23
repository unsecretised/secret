import AuthenticationServices
import SwiftUI

struct SignInView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.authorizationController) private var controller
    @State private var address = AppModel.shared.api.server.absoluteString
    @State private var info: AuthInfo?
    @State private var problem: String?
    @State private var sheet: Sheet?

    private enum Sheet: String, Identifiable { case signUp, recovery, token; var id: Self { self } }

    private var server: URL? {
        var text = address.trimmingCharacters(in: .whitespaces)
        if !text.contains("://") { text = "https://" + text }
        guard let url = URL(string: text), url.host() != nil, ["http", "https"].contains(url.scheme) else { return nil }
        return url
    }

    var body: some View {
        ScrollView {
            VStack(spacing: 28) {
                VStack(spacing: 14) {
                    Image(systemName: "sparkles").font(.system(size: 56)).foregroundStyle(.tint)
                    Text("Secret").font(.largeTitle.bold())
                    Text("Your own assistant, on your own machine.").foregroundStyle(.secondary)
                }
                .padding(.top, 72)

                VStack(alignment: .leading, spacing: 8) {
                    TextField("Server", text: $address, prompt: Text("https://secret.example.com"))
                        .urlInput().textFieldStyle(.plain).padding(14)
                        .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 14))
                    Group {
                        if let problem {
                            Label(problem, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.red)
                        } else if info != nil {
                            Label("Connected", systemImage: "checkmark.circle.fill").foregroundStyle(.green)
                        } else {
                            Label("Looking for the server…", systemImage: "network").foregroundStyle(.secondary)
                        }
                    }
                    .font(.footnote)
                }

                if let info, let server {
                    VStack(spacing: 14) {
                        if info.setupNeeded {
                            Button { sheet = .signUp } label: { wide("Set Up Your Server") }.buttonStyle(.borderedProminent)
                        } else {
                            AsyncButton { try await signIn(server) } label: { wide("Sign In with a Passkey", icon: "person.badge.key") }
                                .buttonStyle(.borderedProminent)
                            if info.signUpsOpen {
                                Button { sheet = .signUp } label: { wide("Create an Account") }.buttonStyle(.bordered)
                            }
                            HStack(spacing: 24) {
                                Button("Use a Recovery Code") { sheet = .recovery }
                                Button("Use an API Token") { sheet = .token }
                            }
                            .buttonStyle(.borderless).font(.footnote).padding(.top, 6)
                        }
                    }
                    .controlSize(.large)
                }
            }
            .padding(.horizontal, 28)
            .frame(maxWidth: 420)
            .frame(maxWidth: .infinity)
        }
        .scrollDismissesKeyboard(.interactively)
        .backdrop()
        .task(id: address) { await check() }
        .sheet(item: $sheet) { sheet in
            if let server {
                switch sheet {
                case .signUp: SignUpView(server: server, needsCode: info?.setupNeeded ?? false)
                case .recovery: RecoveryView(server: server)
                case .token: TokenSignInView(server: server)
                }
            }
        }
    }

    private func wide(_ title: String, icon: String? = nil) -> some View {
        HStack { if let icon { Image(systemName: icon) }; Text(title) }.frame(maxWidth: .infinity)
    }

    private func check() async {
        info = nil
        problem = nil
        try? await Task.sleep(for: .milliseconds(400))
        guard !Task.isCancelled else { return }
        guard let server else {
            problem = "This is not an address."
            return
        }
        do { info = try await API(server: server).get("/v1/auth/info") } catch {
            if !error.isCancellation { problem = error is DecodingError ? "There is no Secret server at this address." : error.localizedDescription }
        }
    }

    private func signIn(_ server: URL) async throws {
        let api = API(server: server)
        let challenge: Challenge = try await api.send("POST", "/v1/auth/sign-in/start")
        let answer = try await Passkeys(controller: controller).use(challenge)
        let result: SignInResult = try await api.send("POST", "/v1/auth/sign-in/finish", answer)
        try await app.signIn(server: server, token: result.sessionToken)
    }
}

private struct SignUpView: View {
    let server: URL
    let needsCode: Bool
    @Environment(AppModel.self) private var app
    @Environment(\.authorizationController) private var controller
    @State private var handle = ""
    @State private var name = ""
    @State private var code = ""
    @State private var result: SignUpResult?

    var body: some View {
        if let result {
            NavigationStack {
                Form {
                    Section {
                        Text(result.recoveryCodes.joined(separator: "\n")).font(.body.monospaced()).textSelection(.enabled)
                        Button("Copy", systemImage: "doc.on.doc") { Clipboard.copy(result.recoveryCodes.joined(separator: "\n")) }
                    } header: { Text("Recovery codes") } footer: {
                        Text("Each lets you in once if you lose your passkeys. They are shown only now, so keep them somewhere safe.")
                    }
                    if result.sessionToken == nil {
                        Section { Label("An admin must approve your account before you can sign in.", systemImage: "hourglass") }
                    }
                }
                .formStyle(.grouped)
                .navigationTitle("Welcome, \(result.user.displayName)")
                .inlineTitle()
                .toolbar { ToolbarItem(placement: .confirmationAction) { DoneButton(server: server, token: result.sessionToken) } }
            }
            .sheetSize()
            .interactiveDismissDisabled()
        } else {
            EditorSheet(title: needsCode ? "Set Up" : "Create an Account", action: "Continue", canSave: !handle.isEmpty && (!needsCode || !code.isEmpty)) {
                let api = API(server: server)
                let challenge: Challenge = try await api.send("POST", "/v1/auth/sign-up/start", [
                    "handle": .string(handle), "display_name": .nonEmpty(name), "setup_code": .nonEmpty(code),
                ])
                let answer = try await Passkeys(controller: controller).create(challenge)
                result = try await api.send("POST", "/v1/auth/sign-up/finish", answer)
                return false
            } fields: {
                Section {
                    TextField("Handle", text: $handle).verbatimInput()
                    TextField("Name", text: $name, prompt: Text("Optional"))
                } footer: { Text("Letters, digits, dots, dashes, and underscores. Next, you create a passkey.") }
                if needsCode {
                    Section { TextField("Setup code", text: $code).verbatimInput() } footer: { Text("The server showed it when it first started.") }
                }
            }
        }
    }

    private struct DoneButton: View {
        let server: URL
        let token: String?
        @Environment(AppModel.self) private var app
        @Environment(\.dismiss) private var dismiss
        var body: some View {
            AsyncButton("Done") {
                if let token { try await app.signIn(server: server, token: token) }
                dismiss()
            }
        }
    }
}

private struct RecoveryView: View {
    let server: URL
    @Environment(AppModel.self) private var app
    @Environment(\.authorizationController) private var controller
    @State private var handle = ""
    @State private var code = ""

    var body: some View {
        EditorSheet(title: "Recovery", action: "Continue", canSave: !handle.isEmpty && !code.isEmpty) {
            let api = API(server: server)
            let challenge: Challenge = try await api.send(
                "POST", "/v1/auth/recovery/start", ["handle": .string(handle), "recovery_code": .nonEmpty(code)])
            let answer = try await Passkeys(controller: controller).create(challenge)
            let result: SignInResult = try await api.send("POST", "/v1/auth/recovery/finish", answer)
            try await app.signIn(server: server, token: result.sessionToken)
            return true
        } fields: {
            Section {
                TextField("Handle", text: $handle).verbatimInput()
                TextField("Recovery code", text: $code).verbatimInput()
            } footer: { Text("You create a new passkey. The code is used up, and you are signed out everywhere else.") }
        }
    }
}

private struct TokenSignInView: View {
    let server: URL
    @Environment(AppModel.self) private var app
    @State private var token = ""

    var body: some View {
        EditorSheet(title: "API Token", action: "Sign In", canSave: !token.isEmpty) {
            try await app.signIn(server: server, token: token.trimmingCharacters(in: .whitespacesAndNewlines))
            return true
        } fields: {
            Section { SecureField("Token", text: $token) } footer: {
                Text("With a token you cannot approve what the assistant wants to do, change tool permissions, or try custom tools.")
            }
        }
    }
}
