import SwiftUI

// MARK: Skills

struct SkillsView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false
    @State private var editing: Skill?

    var body: some View {
        ResourceList("/v1/skills", empty: Empty("No skills", "graduationcap", "A skill is a set of instructions that the assistant loads when it needs them.")) {
            (skill: Skill) in
            Button { editing = skill } label: {
                Row(skill.name, [skill.description, app.profileName(skill.profileId).map { "Only in \($0)" }].compactMap(\.self).joined(separator: "\n"),
                    icon: Feature.skills.icon, isDimmed: !skill.enabled) {
                    if skill.author == "agent" { Text("By the assistant").font(.caption).foregroundStyle(.secondary) }
                }
            }
            .buttonStyle(.plain)
            .deletable(app, "Delete “\(skill.name)”?", path: "/v1/skills/\(API.escape(skill.name))")
        }
        .toolbar { Button("Add", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { SkillEditor(skill: nil) }
        .sheet(item: $editing) { SkillEditor(skill: $0) }
    }
}

private struct SkillEditor: View {
    let skill: Skill?
    @Environment(AppModel.self) private var app
    @State private var name: String
    @State private var summary: String
    @State private var instructions = ""
    @State private var enabled: Bool
    @State private var profileID: String?
    /// Saving before the instructions have arrived would erase them.
    @State private var isLoaded: Bool

    init(skill: Skill?) {
        self.skill = skill
        _name = State(initialValue: skill?.name ?? "")
        _summary = State(initialValue: skill?.description ?? "")
        _enabled = State(initialValue: skill?.enabled ?? true)
        _profileID = State(initialValue: skill?.profileId)
        _isLoaded = State(initialValue: skill == nil)
    }

    var body: some View {
        EditorSheet(title: skill?.name ?? "New Skill", canSave: isLoaded && !name.isEmpty && !summary.isEmpty && !instructions.isEmpty) {
            try await app.api.call("PUT", "/v1/skills/\(API.escape(name))", [
                "description": .string(summary), "instructions": .string(instructions), "enabled": .bool(enabled), "profile_id": .of(profileID),
            ])
            return true
        } fields: {
            Section {
                if skill == nil { TextField("Name", text: $name, prompt: Text("lowercase-with-hyphens")).verbatimInput() }
                TextField("When to use it", text: $summary, axis: .vertical)
                Toggle("Enabled", isOn: $enabled)
                ProfilePicker(title: "Offer in", selection: $profileID)
            } footer: { Text("When to use it is all that the assistant sees before it loads the skill.") }
            Section("Instructions") { TextArea(prompt: "Markdown", text: $instructions, isCode: true, minHeight: 260).disabled(!isLoaded) }
        }
        .task {
            guard let skill, !isLoaded else { return }
            do {
                instructions = (try await app.api.get("/v1/skills/\(API.escape(skill.name))") as Skill).instructions ?? ""
                isLoaded = true
            } catch { app.alert = error.localizedDescription }
        }
    }
}

// MARK: Custom tools

struct CustomToolsView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false

    var body: some View {
        ResourceList("/v1/custom-tools", empty: Empty("No custom tools", "wrench.and.screwdriver", "Python functions that the assistant can call.")) {
            (tool: CustomTool) in
            NavigationLink { CustomToolView(name: tool.name).navigationTitle(tool.name) } label: {
                Row(tool.name, tool.description, icon: Feature.tools.icon, isDimmed: !tool.enabled) {
                    Text("v\(tool.version)").font(.caption).foregroundStyle(.secondary)
                }
            }
            .deletable(app, "Delete “\(tool.name)”?", message: "All its versions are deleted.", path: "/v1/custom-tools/\(API.escape(tool.name))")
        }
        .toolbar { Button("Add", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { CustomToolEditor(tool: nil) }
    }
}

private struct CustomToolView: View {
    let name: String
    @Environment(AppModel.self) private var app
    @State private var editing: CustomTool?
    @State private var arguments = "{}"
    @State private var result: String?

    private var path: String { "/v1/custom-tools/\(API.escape(name))" }

    var body: some View {
        Loading { try await app.api.get(path) as CustomTool } content: { tool in
            Form {
                Section {
                    Text(tool.description)
                    Toggle("Enabled", isOn: Binding(get: { tool.enabled }, set: { on in
                        app.perform { try await app.api.call("PATCH", path, ["enabled": .bool(on)]) }
                    }))
                    LabeledContent("Offered in", value: app.profileName(tool.profileId) ?? "Every chat")
                    LabeledContent("Version", value: "\(tool.version), by \(tool.author == "agent" ? "the assistant" : "you")")
                    NavigationLink("All Versions") { Versions(path: path, current: tool.version).navigationTitle("Versions") }
                }
                Section("Code") { CodeBlock(language: "python", text: tool.code) }
                Section("Arguments") { CodeBlock(language: "json schema", text: tool.parameters.pretty) }
                Section {
                    TextArea(prompt: "Arguments as JSON", text: $arguments, isCode: true, minHeight: 80)
                    AsyncButton("Run", systemImage: "play") {
                        guard let value = JSON.parse(arguments), value.object != nil else {
                            throw APIError(status: 0, code: "json", message: "The arguments must be a JSON object.")
                        }
                        // What comes back depends on the tool, so show it as it is.
                        let data = try await app.api.data("POST", path + "/test", body: ["arguments": value])
                        result = (try? JSONDecoder().decode(JSON.self, from: data))?.pretty ?? String(decoding: data, as: UTF8.self)
                    }
                    if let result { CodeBox(text: result) }
                } header: { Text("Try it") } footer: { Text("Runs where your chats would run it, also while it is turned off.") }
            }
            .formStyle(.grouped)
            .toolbar { Button("Edit") { editing = tool } }
        }
        .sheet(item: $editing) { CustomToolEditor(tool: $0) }
    }

    private struct Versions: View {
        let path: String
        let current: Int
        @Environment(AppModel.self) private var app

        var body: some View {
            ResourceList(path + "/versions", empty: Empty("No versions", "clock", "")) { (tool: CustomTool) in
                DisclosureGroup {
                    CodeBlock(language: "python", text: tool.code)
                    if tool.version != current {
                        AsyncButton("Use This Version") {
                            try await app.api.call("PATCH", path, ["version": .int(tool.version)])
                            app.changed()
                        }
                    }
                } label: {
                    Row("Version \(tool.version)", "\(tool.createdAt.full), by \(tool.author == "agent" ? "the assistant" : "you")") {
                        if tool.version == current { Text("In use").font(.caption).foregroundStyle(.secondary) }
                    }
                }
            }
        }
    }
}

private struct CustomToolEditor: View {
    let tool: CustomTool?
    @Environment(AppModel.self) private var app
    @State private var name: String
    @State private var summary: String
    @State private var code: String
    @State private var parameters: String
    @State private var profileID: String?

    init(tool: CustomTool?) {
        self.tool = tool
        _name = State(initialValue: tool?.name ?? "")
        _summary = State(initialValue: tool?.description ?? "")
        _code = State(initialValue: tool?.code ?? "def run(text):\n    return text.upper()\n")
        _parameters = State(initialValue: tool?.parameters.pretty ?? """
            {
              "type": "object",
              "properties": {
                "text": { "type": "string" }
              },
              "required": ["text"]
            }
            """)
        _profileID = State(initialValue: tool?.profileId)
    }

    var body: some View {
        EditorSheet(title: tool?.name ?? "New Tool", canSave: !name.isEmpty && !summary.isEmpty && !code.isEmpty) {
            guard let schema = JSON.parse(parameters), schema.object != nil else {
                throw APIError(status: 0, code: "json", message: "The arguments must be a JSON Schema object.")
            }
            try await app.api.call("PUT", "/v1/custom-tools/\(API.escape(name))", [
                "description": .string(summary), "code": .string(code), "parameters": schema, "profile_id": .of(profileID),
            ])
            return true
        } fields: {
            Section {
                if tool == nil { TextField("Name", text: $name).verbatimInput() }
                TextField("What it does", text: $summary, axis: .vertical)
                if tool == nil { ProfilePicker(title: "Offer in", selection: $profileID) }
            } footer: {
                Text(tool == nil ? "The profile cannot be changed later." : "Saving adds a version and uses it. Rules that allowed the old one are dropped.")
            }
            Section { TextArea(prompt: "Python", text: $code, isCode: true, minHeight: 220) } header: { Text("Code") } footer: {
                Text("Define “run”. It gets the arguments by name.")
            }
            Section("Arguments (JSON Schema)") { TextArea(prompt: "JSON Schema", text: $parameters, isCode: true, minHeight: 160) }
        }
    }
}

// MARK: Permissions

/// Which tools may be used: always, after asking, or never.
struct ToolPermissionsView: View {
    var profileID: String?
    var chatID: String?
    @Environment(AppModel.self) private var app
    @State private var search = ""

    private struct Everything: Sendable { let policies: ToolPolicies; let custom: [String]; let mcp: [MCPServer] }
    private var query: Query { ["profile_id": profileID, "chat_id": chatID] }

    var body: some View {
        Loading {
            async let policies: ToolPolicies = app.api.get("/v1/tool-policies", query)
            async let custom: Page<CustomTool> = app.api.get("/v1/custom-tools")
            async let servers: Page<MCPServer> = app.api.get("/v1/mcp-servers")
            return try await Everything(policies: policies, custom: custom.items.map(\.name), mcp: servers.items)
        } content: { all in
            let mcpNames = Set(all.mcp.flatMap { $0.tools.map(\.name) })
            Form {
                Section {} footer: {
                    Text("Without a rule, the assistant asks before it runs code outside the sandbox or changes anything that affects security or everyone. The rest is allowed. "
                        + (chatID != nil ? "A rule for this chat can lift “ask”, but not “deny”." : "The stricter of your rule and the profile’s wins."))
                }
                section("Built in", all.policies.tools.filter { !mcpNames.contains($0) && !all.custom.contains($0) }, all)
                section("Custom", all.custom, all)
                ForEach(all.mcp) { section($0.name, $0.tools.map(\.name), all) }
                // Rules for tools that are gone.
                let known = Set(all.policies.tools).union(all.custom).union(mcpNames)
                section("No longer there", Set(all.policies.items.filter(isHere).map(\.tool)).subtracting(known).sorted(), all)
            }
            .formStyle(.grouped)
        }
        .searchable(text: $search, prompt: "Search tools")
        .disabled(app.me?.credential == "api_token")
    }

    private func isHere(_ policy: ToolPolicy) -> Bool { policy.profileId == profileID && policy.chatId == chatID }

    @ViewBuilder private func section(_ title: String, _ tools: [String], _ all: Everything) -> some View {
        let shown = tools.filter { search.isEmpty || $0.localizedCaseInsensitiveContains(search) }
        if !shown.isEmpty {
            Section(title) {
                ForEach(shown, id: \.self) { tool in
                    let policy = all.policies.items.first { $0.tool == tool && isHere($0) }?.policy
                    let general = all.policies.items.first { $0.tool == tool && $0.profileId == nil && $0.chatId == nil }?.policy
                    Picker(selection: Binding(get: { policy }, set: { set(tool, $0) })) {
                        Text("No rule").tag(String?.none)
                        Text("Allow").tag(Optional("allow"))
                        Text("Ask").tag(Optional("ask"))
                        Text("Deny").tag(Optional("deny"))
                    } label: {
                        Text(tool).font(.callout.monospaced())
                        if let general, profileID != nil || chatID != nil { Text("In general: \(general)") }
                    }
                }
            }
        }
    }

    private func set(_ tool: String, _ policy: String?) {
        let path = "/v1/tool-policies/\(API.escape(tool))"
        guard let policy else {
            app.perform { try await app.api.call("DELETE", path, query: query) }
            return
        }
        let save = { try await app.api.call("PUT", path, ["policy": .string(policy), "confirm": true], query: query) }
        if policy == "allow" {
            app.confirm("Always allow \(tool)?", "The assistant uses it without asking you.", button: "Allow", action: save)
        } else {
            app.perform(save)
        }
    }
}
