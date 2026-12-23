import QuickLook
import SwiftUI
import UniformTypeIdentifiers

struct ProfilesView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false
    @State private var isImporting = false
    @State private var warnings: String?

    var body: some View {
        ResourceList("/v1/profiles", empty: Empty("No profiles", "person.crop.rectangle.stack", "A profile has its own personality, tools, and memory.")) {
            (profile: Profile) in
            NavigationLink { ProfileView(id: profile.id).navigationTitle(profile.name) } label: {
                Row(profile.name, profile.description, icon: Feature.profiles.icon)
            }
            .swipeActions(edge: .leading) { Button("Chat", systemImage: "bubble.left") { app.newChat(profile: profile.id) }.tint(.brand) }
        }
        .toolbar {
            Menu("Add", systemImage: "plus") {
                Button("New Profile", systemImage: "plus") { isAdding = true }
                Button("Import…", systemImage: "square.and.arrow.down") { isImporting = true }
            }
        }
        .sheet(isPresented: $isAdding) { ProfileEditor(profile: nil) }
        .fileImporter(isPresented: $isImporting, allowedContentTypes: [.json]) { result in
            app.perform {
                let url = try result.get()
                let isScoped = url.startAccessingSecurityScopedResource()
                defer { if isScoped { url.stopAccessingSecurityScopedResource() } }
                let profile = try JSONDecoder().decode(JSON.self, from: Data(contentsOf: url))
                let imported: ImportedProfile = try await app.api.send("POST", "/v1/profiles/import", ["profile": profile])
                if !imported.warnings.isEmpty { warnings = imported.warnings.joined(separator: "\n") }
            }
        }
        .alert("Imported, but not everything", isPresented: Binding(get: { warnings != nil }, set: { if !$0 { warnings = nil } })) {
            Button("OK") {}
        } message: { Text(warnings ?? "") }
    }
}

private struct ProfileView: View {
    let id: String
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var sheet: Sheet?
    @State private var isDuplicating = false
    @State private var copyName = ""
    @State private var preview: URL?

    private enum Sheet: Identifiable {
        case edit(Profile)
        var id: String { "edit" }
    }

    var body: some View {
        Loading { try await app.api.get("/v1/profiles/\(id)") as Profile } content: { profile in
            Form {
                Section {
                    LabeledContent("Name", value: profile.name)
                    if !profile.description.isEmpty { Text(profile.description) }
                    LabeledContent("Model", value: app.modelName(profile.modelId) ?? "Default")
                    LabeledContent("Global memory", value: profile.usesGlobalMemory ? "Used" : "Not used")
                    LabeledContent("Tools", value: count(profile.tools))
                    LabeledContent("Skills", value: count(profile.skills))
                    LabeledContent("MCP servers", value: count(profile.mcpServers))
                }
                Section {
                    Button("Start a Chat", systemImage: "square.and.pencil") { app.newChat(profile: id) }
                }
                Section {
                    NavigationLink { MemoryView(profileID: id).navigationTitle("Memory") } label: { Label("Memory & Personality", systemImage: "brain") }
                    NavigationLink { SettingsView(profileID: id).navigationTitle("Settings") } label: { Label("Settings", systemImage: "gearshape") }
                    NavigationLink { ToolPermissionsView(profileID: id).navigationTitle("Tool Permissions") } label: { Label("Tool Permissions", systemImage: "hand.raised") }
                }
                Section("Export") {
                    AsyncButton("Without Memories", systemImage: "square.and.arrow.up") { try await export(profile, memories: false) }
                    AsyncButton("With Memories", systemImage: "square.and.arrow.up") { try await export(profile, memories: true) }
                }
                Section {
                    Button("Duplicate…", systemImage: "plus.square.on.square") { copyName = "\(profile.name) copy"; isDuplicating = true }
                    Button("Delete", systemImage: "trash", role: .destructive) { delete(profile) }
                }
            }
            .formStyle(.grouped)
            .toolbar { Button("Edit") { sheet = .edit(profile) } }
        }
        .sheet(item: $sheet) { if case .edit(let profile) = $0 { ProfileEditor(profile: profile) } }
        .quickLookPreview($preview)
        .alert("Duplicate Profile", isPresented: $isDuplicating) {
            TextField("Name", text: $copyName)
            Button("Without Memories") { duplicate(memories: false) }
            Button("With Memories") { duplicate(memories: true) }
            Button("Cancel", role: .cancel) {}
        }
    }

    private func count(_ names: [String]?) -> String { names.map { $0.isEmpty ? "None" : $0.joined(separator: ", ") } ?? "All" }

    private func export(_ profile: Profile, memories: Bool) async throws {
        preview = try await app.api.download("/v1/profiles/\(id)/export", ["include_memories": memories ? "true" : "false"], name: "\(profile.name).json")
    }

    private func duplicate(memories: Bool) {
        app.perform {
            let _: ImportedProfile = try await app.api.send(
                "POST", "/v1/profiles/\(id)/duplicate", ["name": .string(copyName), "include_memories": .bool(memories)])
        }
    }

    private func delete(_ profile: Profile) {
        app.confirm("Delete “\(profile.name)”?", "Its memory, documents, and settings are deleted for good, and so are all of its chats.") {
            try await app.api.call("DELETE", "/v1/profiles/\(id)", query: ["delete_chats": "true"])
            app.chatRevision += 1
            dismiss()
        }
    }
}

private struct ProfileEditor: View {
    let profile: Profile?
    @Environment(AppModel.self) private var app
    @State private var name: String
    @State private var text: String
    @State private var model: String?
    @State private var usesGlobal: Bool
    @State private var tools: Set<String>?
    @State private var skills: Set<String>?
    @State private var servers: Set<String>?
    @State private var allTools: [String] = []
    @State private var allSkills: [String] = []
    @State private var allServers: [String] = []

    init(profile: Profile?) {
        self.profile = profile
        _name = State(initialValue: profile?.name ?? "")
        _text = State(initialValue: profile?.description ?? "")
        _model = State(initialValue: profile?.modelId)
        _usesGlobal = State(initialValue: profile?.usesGlobalMemory ?? true)
        _tools = State(initialValue: profile?.tools.map(Set.init))
        _skills = State(initialValue: profile?.skills.map(Set.init))
        _servers = State(initialValue: profile?.mcpServers.map(Set.init))
    }

    var body: some View {
        EditorSheet(title: profile == nil ? "New Profile" : "Edit Profile", canSave: !name.isEmpty) {
            let body: JSON = [
                "name": .string(name), "description": .string(text), "model_id": .of(model), "uses_global_memory": .bool(usesGlobal),
                "tools": .of(tools?.sorted()), "skills": .of(skills?.sorted()), "mcp_servers": .of(servers?.sorted()),
            ]
            if let profile { try await app.api.call("PATCH", "/v1/profiles/\(profile.id)", body) } else { try await app.api.call("POST", "/v1/profiles", body) }
            return true
        } fields: {
            Section {
                TextField("Name", text: $name)
                TextField("What it is for", text: $text, axis: .vertical)
                ModelPicker(selection: $model)
                Toggle("Use global memory", isOn: $usesGlobal)
            } footer: { Text("The assistant is told what the profile is for.") }
            Limits(title: "Tools", options: allTools, selection: $tools)
            Limits(title: "Skills", options: allSkills, selection: $skills)
            Limits(title: "MCP Servers", options: allServers, selection: $servers)
        }
        .task {
            async let tools: Page<Tool> = app.api.get("/v1/tools")
            async let skills: Page<Skill> = app.api.get("/v1/skills")
            async let servers: Page<MCPServer> = app.api.get("/v1/mcp-servers")
            allTools = ((try? await tools)?.items ?? []).map(\.name)
            allSkills = ((try? await skills)?.items ?? []).map(\.name)
            allServers = ((try? await servers)?.items ?? []).map(\.name)
        }
    }

    /// All of them, or only some.
    private struct Limits: View {
        let title: String
        let options: [String]
        @Binding var selection: Set<String>?

        var body: some View {
            Section(title) {
                Toggle("Allow all", isOn: Binding(get: { selection == nil }, set: { selection = $0 ? nil : [] }))
                if let chosen = selection {
                    // Keep names that no longer exist, so that saving does not drop them unseen.
                    let all = options + chosen.subtracting(options).sorted()
                    if all.isEmpty { Text("There are none yet.").foregroundStyle(.secondary) }
                    CheckList(options: all, selection: Binding(get: { chosen }, set: { selection = $0 }))
                }
            }
        }
    }
}
