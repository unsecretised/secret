import AuthenticationServices
import SwiftUI

struct MCPServersView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false

    var body: some View {
        ResourceList("/v1/mcp-servers", empty: Empty("No MCP servers", Feature.mcp.icon, "They give the assistant more tools.")) { (server: MCPServer) in
            NavigationLink { MCPServerView(name: server.name).navigationTitle(server.name) } label: {
                Row(server.name, server.error ?? server.url ?? server.command, icon: Feature.mcp.icon, isDimmed: !server.enabled) {
                    if server.error != nil {
                        Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.orange)
                    } else {
                        Text(server.tools.count == 1 ? "1 tool" : "\(server.tools.count) tools").font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
            .deletable(app, "Remove “\(server.name)”?", button: "Remove", path: "/v1/mcp-servers/\(API.escape(server.name))")
        }
        .toolbar { Button("Add", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { MCPServerEditor(server: nil) }
    }
}

private struct MCPServerView: View {
    let name: String
    @Environment(AppModel.self) private var app
    @Environment(\.webAuthenticationSession) private var webSession
    @State private var editing: MCPServer?
    @State private var webSignIn: WebSignIn?
    @State private var isRegistering = false
    @State private var clientID = ""
    @State private var clientSecret = ""

    private var path: String { "/v1/mcp-servers/\(API.escape(name))" }

    var body: some View {
        Loading { try await app.api.get(path) as MCPServer } content: { server in
            Form {
                Section {
                    if let error = server.error { Label(error, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange) }
                    if let url = server.url { LabeledContent("Address", value: url) }
                    if let command = server.command { LabeledContent("Command") { Text(command).font(.callout.monospaced()) } }
                    LabeledContent("Enabled", value: server.enabled ? "Yes" : "No")
                    LabeledContent("Its tools", value: server.allow ? "Used without asking" : "Ask first")
                    LabeledContent("Offered in", value: app.profileName(server.profileId) ?? "Every chat")
                    if !server.secretNames.isEmpty { LabeledContent("Secrets", value: server.secretNames.joined(separator: ", ")) }
                    LabeledContent("Checked", value: server.checkedAt?.relative ?? "Never")
                    AsyncButton("Check Now", systemImage: "arrow.clockwise") {
                        try await app.api.call("POST", path + "/check")
                        app.changed()
                    }
                }
                if server.url != nil {
                    Section("Sign-in") {
                        if server.signedIn {
                            Label("Signed in", systemImage: "checkmark.circle.fill")
                            Button("Forget the Sign-in", role: .destructive) { app.perform { try await app.api.call("DELETE", path + "/sign-in") } }
                        } else {
                            AsyncButton("Sign In…", systemImage: "person.badge.key") { try await signIn() }
                            DisclosureGroup("App registered by hand", isExpanded: $isRegistering) {
                                TextField("Client ID", text: $clientID).verbatimInput()
                                SecureField("Client secret", text: $clientSecret)
                            }
                        }
                    }
                }
                Section {
                    NavigationLink("Prompts") { MCPPromptsView(server: name) { app.newChat(text: $0) }.navigationTitle("Prompts") }
                    NavigationLink("Resources") { MCPResourcesView(server: name).navigationTitle("Resources") }
                }
                Section("Tools") {
                    ForEach(server.tools, id: \.self) { Row($0.tool, $0.description) }
                    if server.tools.isEmpty { Text("None found yet.").foregroundStyle(.secondary) }
                }
            }
            .formStyle(.grouped)
            .toolbar { Button("Edit") { editing = server } }
        }
        .sheet(item: $editing) { MCPServerEditor(server: $0) }
        .sheet(item: $webSignIn) { WebSignInView(request: $0) }
    }

    /// Ends at `/oauth/callback` on the Secret server, whose address the app hands over.
    private func signIn() async throws {
        let page: PageLink = try await app.api.send(
            "POST", path + "/sign-in", ["client_id": .nonEmpty(clientID), "client_secret": .nonEmpty(clientSecret)])
        guard let url = URL(string: page.url) else { throw URLError(.badURL) }
        let api = app.api
        let path = path
        let finish: (URL) async throws -> Void = { try await api.call("POST", path + "/sign-in/finish", ["callback_url": .string($0.absoluteString)]) }

        // The system's browser sheet knows your accounts, but only returns to the app's own domain.
        if app.api.server.host() == AppModel.defaultServer.host(), app.api.server.scheme == "https", let host = app.api.server.host() {
            do {
                let end = try await webSession.authenticate(using: url, callback: .https(host: host, path: "/oauth/callback"), additionalHeaderFields: [:])
                try await finish(end)
                app.changed()
            } catch let error as ASWebAuthenticationSessionError where error.code == .canceledLogin { throw CancellationError() }
        } else {
            webSignIn = WebSignIn(title: name, url: url, isFinished: { $0.path() == "/oauth/callback" }, finish: finish)
        }
    }
}

private struct MCPServerEditor: View {
    let server: MCPServer?
    @Environment(AppModel.self) private var app
    @State private var name: String
    @State private var isRemote: Bool
    @State private var url: String
    @State private var command: String
    @State private var allow: Bool
    @State private var enabled: Bool
    @State private var profileID: String?
    @State private var secrets: [SecretsEditor.Entry] = []
    @State private var replacesSecrets = false

    init(server: MCPServer?) {
        self.server = server
        _name = State(initialValue: server?.name ?? "")
        _isRemote = State(initialValue: server?.command == nil)
        _url = State(initialValue: server?.url ?? "")
        _command = State(initialValue: server?.command ?? "")
        _allow = State(initialValue: server?.allow ?? false)
        _enabled = State(initialValue: server?.enabled ?? true)
        _profileID = State(initialValue: server?.profileId)
    }

    var body: some View {
        EditorSheet(title: server?.name ?? "New MCP Server", canSave: !name.isEmpty && !(isRemote ? url : command).isEmpty) {
            var body: [String: JSON] = [
                "url": isRemote ? .nonEmpty(url) : .null, "command": isRemote ? .null : .nonEmpty(command),
                "allow": .bool(allow), "enabled": .bool(enabled), "profile_id": .of(profileID),
            ]
            if replacesSecrets || !secrets.isEmpty { body["secrets"] = SecretsEditor.json(secrets) }
            let path = "/v1/mcp-servers/\(API.escape(name))"
            try await app.api.call("PUT", path, .object(body))
            // Learns its tools. A failure is recorded on the server and shown there.
            if enabled { try? await app.api.call("POST", path + "/check") }
            return true
        } fields: {
            Section {
                if server == nil { TextField("Name", text: $name, prompt: Text("up to 24 lowercase letters, digits, hyphens")).verbatimInput() }
                Picker("Kind", selection: $isRemote) { Text("Remote").tag(true); Text("Local program").tag(false) }
                if isRemote {
                    TextField("Address", text: $url, prompt: Text("https://mcp.example.com")).urlInput()
                } else {
                    TextField("Command", text: $command, axis: .vertical).font(.callout.monospaced()).verbatimInput()
                }
            }
            Section {
                Toggle("Enabled", isOn: $enabled)
                Toggle("Use its tools without asking", isOn: $allow)
                ProfilePicker(title: "Offer in", selection: $profileID)
            } footer: { Text("Single tools can have their own rule under Tool Permissions.") }
            SecretsEditor(title: isRemote ? "Headers" : "Environment", stored: server?.secretNames ?? [], entries: $secrets, replaces: $replacesSecrets)
        }
    }
}

struct MCPPromptsView: View {
    let server: String
    let use: (String) -> Void
    @State private var chosen: MCPPrompt?

    var body: some View {
        ResourceList("/v1/mcp-servers/\(API.escape(server))/prompts", empty: Empty("No prompts", "text.badge.plus", "This server offers none.")) { (prompt: MCPPrompt) in
            Button { chosen = prompt } label: { Row(prompt.name, prompt.description, icon: "text.badge.plus") }.buttonStyle(.plain)
        }
        .sheet(item: $chosen) { PromptForm(server: server, prompt: $0, use: use) }
    }

    private struct PromptForm: View {
        let server: String
        let prompt: MCPPrompt
        let use: (String) -> Void
        @Environment(AppModel.self) private var app
        @State private var values: [String: String] = [:]

        var body: some View {
            EditorSheet(title: prompt.name, action: "Use", canSave: prompt.arguments.allSatisfy { !$0.required || !(values[$0.name] ?? "").isEmpty }) {
                let arguments = values.filter { !$0.value.isEmpty }.mapValues(JSON.string)
                let filled: MCPMessages = try await app.api.send(
                    "POST", "/v1/mcp-servers/\(API.escape(server))/prompts", ["name": .string(prompt.name), "arguments": .object(arguments)])
                use(filled.messages.compactMap(\.content.text).joined(separator: "\n\n"))
                return true
            } fields: {
                if let text = prompt.description { Section { Text(text) } }
                ForEach(prompt.arguments, id: \.name) { argument in
                    Section {
                        TextField(argument.name, text: Binding(get: { values[argument.name] ?? "" }, set: { values[argument.name] = $0 }),
                                  prompt: Text(argument.required ? "Required" : "Optional"), axis: .vertical)
                    } footer: { if let text = argument.description { Text(text) } }
                }
            }
        }
    }
}

private struct MCPResourcesView: View {
    let server: String
    @Environment(AppModel.self) private var app

    var body: some View {
        let path = "/v1/mcp-servers/\(API.escape(server))"
        ResourceList(path + "/resources", empty: Empty("No resources", "doc", "This server has nothing to read.")) { (resource: MCPResource) in
            NavigationLink {
                Loading { try await app.api.get(path + "/resource", ["uri": resource.uri]) as MCPContents } content: { contents in
                    ScrollView {
                        VStack(alignment: .leading, spacing: 12) {
                            ForEach(Array(contents.parts.enumerated()), id: \.offset) { _, part in
                                if let text = part.text {
                                    Text(text).font(.callout.monospaced()).textSelection(.enabled)
                                } else if let image = part.data.flatMap({ Data(base64Encoded: $0) }).flatMap(PlatformImage.init(data:)) {
                                    Image(platform: image).resizable().scaledToFit()
                                } else {
                                    Label(part.mediaType ?? "A file", systemImage: "doc")
                                }
                            }
                        }
                        .padding().frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                .navigationTitle(resource.name)
            } label: { Row(resource.name, resource.description ?? resource.uri, icon: "doc") }
        }
    }
}

// MARK: Integrations

struct IntegrationsView: View {
    @Environment(AppModel.self) private var app
    @State private var isConnectingGitHub = false
    @State private var isAskingHandle = false
    @State private var handle = ""
    @State private var webSignIn: WebSignIn?

    var body: some View {
        ResourceList("/v1/integrations", empty: Empty("No integrations", Feature.integrations.icon, "")) { (item: Integration) in
            VStack(alignment: .leading, spacing: 10) {
                Row(title(item.name), item.detail, icon: icon(item.name), isDimmed: !item.available) {
                    if item.connected == true { StatePill(state: "connected") } else if item.connected == nil, item.available { StatePill(state: "active") }
                }
                if item.available || item.connected == true, item.name == "github" || item.name == "tangled" {
                    HStack {
                        Button(item.connected == true ? (item.name == "github" ? "Replace Token" : "Use Another Account") : "Connect") {
                            if item.name == "github" { isConnectingGitHub = true } else { isAskingHandle = true }
                        }
                        if item.connected == true {
                            Button("Disconnect", role: .destructive) {
                                app.confirm("Disconnect \(title(item.name))?", item.name == "github" ? "To end the token everywhere, delete it at GitHub too." : "You are signed out of Tangled.", button: "Disconnect") {
                                    try await app.api.call("DELETE", "/v1/integrations/\(item.name)")
                                }
                            }
                        }
                    }
                    .buttonStyle(.bordered).controlSize(.small)
                }
                if item.name == "push" { Button("Notifications") { app.open(.feature(.notifications)) }.buttonStyle(.bordered).controlSize(.small) }
            }
        }
        .sheet(isPresented: $isConnectingGitHub) { GitHubForm() }
        .sheet(item: $webSignIn) { WebSignInView(request: $0) }
        .alert("Tangled", isPresented: $isAskingHandle) {
            TextField("alice.tngl.sh", text: $handle).verbatimInput()
            Button("Continue") { app.perform { try await signInToTangled() } }
            Button("Cancel", role: .cancel) {}
        } message: { Text("Your handle") }
    }

    private func signInToTangled() async throws {
        let page: PageLink = try await app.api.send("POST", "/v1/integrations/tangled/sign-in", ["handle": .nonEmpty(handle)])
        guard let url = URL(string: page.url) else { throw URLError(.badURL) }
        let api = app.api
        // Ends at an address on the server's own machine, which cannot load here.
        webSignIn = WebSignIn(title: "Tangled", url: url, isFinished: { $0.host() == "127.0.0.1" }) {
            try await api.call("POST", "/v1/integrations/tangled/sign-in/finish", ["address": .string($0.absoluteString)])
        }
    }

    private func title(_ name: String) -> String {
        ["github": "GitHub", "tangled": "Tangled", "claude_code": "Claude Code", "calendar": "Calendar", "reminders": "Reminders", "cloudflare_tunnel": "Cloudflare Tunnel", "push": "Push Notifications"][name] ?? name
    }

    private func icon(_ name: String) -> String {
        ["github": "chevron.left.forwardslash.chevron.right", "tangled": "point.topleft.down.to.point.bottomright.curvepath", "claude_code": "terminal",
         "calendar": "calendar", "reminders": "checklist", "cloudflare_tunnel": "cloud", "push": "bell.badge"][name] ?? "puzzlepiece.extension"
    }

    private struct GitHubForm: View {
        @Environment(AppModel.self) private var app
        @State private var token = ""

        var body: some View {
            EditorSheet(title: "GitHub", action: "Connect", canSave: !token.isEmpty) {
                let status: GitHubStatus = try await app.api.send("PUT", "/v1/integrations/github", ["token": .nonEmpty(token)])
                if let error = status.error { throw APIError(status: 0, code: "github", message: error) }
                return true
            } fields: {
                Section { SecureField("Personal access token", text: $token) } footer: {
                    Text("What the token may do is what the assistant can do. Its tools ask before they are used.")
                }
            }
        }
    }
}
