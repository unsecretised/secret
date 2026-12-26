import SwiftUI

struct ModelsView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false
    @State private var editing: Endpoint?
    @State private var model: Model?

    var body: some View {
        Loading {
            async let roles: Page<ModelRole> = app.api.get("/v1/model-roles")
            async let endpoints: Page<Endpoint> = app.api.get("/v1/endpoints")
            async let models: Page<Model> = app.api.get("/v1/models")
            return try await (roles.items, endpoints.items, models.items)
        } content: { roles, endpoints, models in
            Form {
                Section {
                    ForEach(roles) { role in
                        NavigationLink { RoleView(role: role, models: models).navigationTitle(RoleView.title(role.role)) } label: {
                            let ids = role.own.isEmpty ? role.shared : role.own
                            LabeledContent {
                                Text(ids.isEmpty ? "Not set" : ids.map { id in models.first { $0.id == id }?.name ?? "Gone" }.joined(separator: ", ")).lineLimit(1)
                            } label: {
                                Text(RoleView.title(role.role))
                                if role.own.isEmpty, !role.shared.isEmpty { Text("Shared choice") }
                            }
                        }
                    }
                } header: { Text("Jobs") } footer: { Text("Which models do what. If one fails before it says anything, the next is tried.") }

                ForEach(endpoints) { endpoint in
                    Section {
                        ForEach(models.filter { $0.endpointId == endpoint.id }) { item in
                            Button { model = item } label: {
                                Row(item.name, details(item), isDimmed: !item.available)
                            }
                            .buttonStyle(.plain)
                        }
                        HStack {
                            TestButton(endpoint: endpoint)
                            Spacer()
                            Button("Edit") { editing = endpoint }
                            Button("Delete", role: .destructive) {
                                app.confirm("Remove “\(endpoint.name)”?", "Its models and their jobs go with it. Chats keep their messages.", button: "Remove") {
                                    try await app.api.call("DELETE", "/v1/endpoints/\(endpoint.id)")
                                }
                            }
                        }
                        .buttonStyle(.borderless)
                    } header: { Text(endpoint.name) } footer: {
                        Text([endpoint.baseUrl, endpoint.isLocal ? "On the server’s machine" : "Up to \(endpoint.maxConcurrent) at once",
                              endpoint.hasApiKey ? "Has a key" : nil, endpoint.shared ? "For everyone" : nil].compactMap(\.self).joined(separator: " · "))
                    }
                }
                if endpoints.isEmpty { Section { Text("Add an endpoint: any server that follows the OpenAI API.").foregroundStyle(.secondary) } }
            }
            .formStyle(.grouped)
        }
        .toolbar { Button("Add Endpoint", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { EndpointEditor(endpoint: nil) }
        .sheet(item: $editing) { EndpointEditor(endpoint: $0) }
        .sheet(item: $model) { ModelEditor(model: $0) }
    }

    private func details(_ model: Model) -> String {
        ([model.available ? nil : "Unavailable", model.contextLength.map { "\($0.formatted()) tokens" }] + model.capabilities.map(Optional.some))
            .compactMap(\.self).joined(separator: " · ")
    }

    private struct TestButton: View {
        let endpoint: Endpoint
        @Environment(AppModel.self) private var app
        @State private var result: String?

        var body: some View {
            AsyncButton(result ?? "Test & Find Models") {
                let test: EndpointTest = try await app.api.send("POST", "/v1/endpoints/\(endpoint.id)/test")
                result = "\(test.models) models in \(test.milliseconds) ms"
                app.changed()
            }
        }
    }
}

private struct EndpointEditor: View {
    let endpoint: Endpoint?
    @Environment(AppModel.self) private var app
    @State private var name: String
    @State private var address: String
    @State private var key = ""
    @State private var changesKey: Bool
    @State private var isLocal: Bool
    @State private var isShared = false
    @State private var concurrent: Int

    init(endpoint: Endpoint?) {
        self.endpoint = endpoint
        _name = State(initialValue: endpoint?.name ?? "")
        _address = State(initialValue: endpoint?.baseUrl ?? "")
        _changesKey = State(initialValue: endpoint?.hasApiKey != true)
        _isLocal = State(initialValue: endpoint?.isLocal ?? false)
        _concurrent = State(initialValue: endpoint?.maxConcurrent ?? 4)
    }

    var body: some View {
        EditorSheet(title: endpoint?.name ?? "New Endpoint", canSave: !name.isEmpty && (!address.isEmpty || endpoint != nil)) {
            var body: [String: JSON] = ["name": .string(name), "max_concurrent": .int(concurrent)]
            if !address.isEmpty, address != endpoint?.baseUrl { body["base_url"] = .string(address) }
            if app.may("system.configure") { body["is_local"] = .bool(isLocal) }
            if endpoint == nil ? !key.isEmpty : (changesKey && (endpoint?.hasApiKey == true || !key.isEmpty)) { body["api_key"] = .nonEmpty(key) }
            if let endpoint {
                try await app.api.call("PATCH", "/v1/endpoints/\(endpoint.id)", .object(body))
            } else {
                if isShared { body["shared"] = true }
                let made: Endpoint = try await app.api.send("POST", "/v1/endpoints", .object(body))
                // Find its models right away. If that fails, it can be tested again from the list.
                do { let _: EndpointTest = try await app.api.send("POST", "/v1/endpoints/\(made.id)/test") } catch {
                    app.alert = "The endpoint was added, but testing it failed: \(error.localizedDescription)"
                }
            }
            return true
        } fields: {
            Section {
                TextField("Name", text: $name)
                TextField("Address", text: $address, prompt: Text("https://api.example.com/v1")).urlInput()
            } footer: { Text("Up to and including the version.") }
            Section {
                if endpoint?.hasApiKey == true { Toggle("Change the API key", isOn: $changesKey) }
                if changesKey { SecureField("API key", text: $key, prompt: Text("None")) }
            }
            Section {
                if app.may("system.configure") {
                    Toggle("Runs on the server’s machine", isOn: $isLocal)
                    if endpoint == nil { Toggle("Offer it to everyone", isOn: $isShared) }
                }
                if !isLocal { Stepper("Up to \(concurrent) at once", value: $concurrent, in: 1...100) }
            }
        }
    }
}

private struct ModelEditor: View {
    let model: Model
    @Environment(AppModel.self) private var app
    @State private var capabilities: Set<String>
    @State private var context: String

    init(model: Model) {
        self.model = model
        _capabilities = State(initialValue: Set(model.capabilities))
        _context = State(initialValue: model.contextLength.map(String.init) ?? "")
    }

    var body: some View {
        EditorSheet(title: model.name, canSave: context.isEmpty || Int(context) != nil) {
            try await app.api.call("PUT", "/v1/models/\(model.id)", ["capabilities": .of(capabilities.sorted()), "context_length": .of(Int(context))])
            return true
        } fields: {
            Section { TextField("Context length", text: $context, prompt: Text("Unknown")) } footer: { Text("In tokens.") }
            Section {
                CheckList(options: ["tools", "vision", "reasoning", "embeddings", "reranking", "transcription", "speech"], selection: $capabilities)
            } header: { Text("What it can do") } footer: { Text("Servers do not report this, so check it. Later tests will not overwrite it.") }
        }
    }
}

private struct RoleView: View {
    let role: ModelRole
    let models: [Model]
    @Environment(AppModel.self) private var app
    @State private var own: [String]
    @State private var shared: [String]

    static func title(_ role: String) -> String {
        switch role {
        case "utility": "Titles & Summaries"
        case "speech": "Reading Aloud"
        default: role.capitalized
        }
    }

    init(role: ModelRole, models: [Model]) {
        self.role = role
        self.models = models
        _own = State(initialValue: role.own)
        _shared = State(initialValue: role.shared)
    }

    var body: some View {
        List {
            section("Yours", $own, saved: role.own, isShared: false, note: own.isEmpty ? "Empty, so the shared choice applies." : "Best first.")
            if app.may("system.configure") {
                section("For everyone", $shared, saved: role.shared, isShared: true, note: "Applies to everyone who has not chosen for themselves.")
            }
        }
        #if os(iOS)
        .environment(\.editMode, .constant(.active))
        #endif
    }

    private func section(_ title: String, _ ids: Binding<[String]>, saved: [String], isShared: Bool, note: String) -> some View {
        Section {
            ForEach(ids.wrappedValue, id: \.self) { id in
                HStack {
                    Text(models.first { $0.id == id }?.name ?? "Gone")
                    Spacer()
                    #if os(macOS)
                    Button("Remove", systemImage: "minus.circle") { ids.wrappedValue.removeAll { $0 == id } }.labelStyle(.iconOnly).buttonStyle(.borderless)
                    #endif
                }
            }
            .onMove { ids.wrappedValue.move(fromOffsets: $0, toOffset: $1) }
            .onDelete { ids.wrappedValue.remove(atOffsets: $0) }
            Menu("Add a Model", systemImage: "plus") {
                ForEach(models.filter { !ids.wrappedValue.contains($0.id) }) { model in Button(model.name) { ids.wrappedValue.append(model.id) } }
            }
            AsyncButton("Save") {
                try await app.api.call("PUT", "/v1/model-roles/\(API.escape(role.role))", ["models": .of(ids.wrappedValue), "shared": .bool(isShared)])
                app.changed()
            }
            .disabled(ids.wrappedValue == saved)
        } header: { Text(title) } footer: { Text(note) }
    }
}
