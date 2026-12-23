import SwiftUI

// MARK: Commands

struct CommandsView: View {
    var chatID: String?
    @State private var onlyRunning = false

    var body: some View {
        ResourceList(
            "/v1/commands", query: ["chat_id": chatID, "running": onlyRunning ? "true" : nil],
            empty: Empty("No commands", "terminal", "Commands and code that the assistant runs for you appear here.")
        ) { (command: Command) in
            NavigationLink { CommandView(id: command.id).navigationTitle("Command") } label: {
                VStack(alignment: .leading, spacing: 6) {
                    Text(command.command).font(.callout.monospaced()).lineLimit(3)
                    HStack {
                        StatePill(state: command.state)
                        Text([command.place == "host" ? "On the machine" : "In the sandbox", command.startedAt.relative].joined(separator: " · "))
                            .font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
        }
        .toolbar { Toggle("Only Running", systemImage: "play.circle", isOn: $onlyRunning) }
    }
}

struct CommandView: View {
    let id: String
    @Environment(AppModel.self) private var app
    @State private var command: Command?
    @State private var output = ""
    @State private var error: String?

    /// More than this is slow to show, and nobody reads it on a phone.
    private static let shown = 200_000

    var body: some View {
        Form {
            if let error { Section { Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.red) } }
            if let command {
                Section { Text(command.command).font(.callout.monospaced()).textSelection(.enabled) }
                Section {
                    LabeledContent("State") { StatePill(state: command.state) }
                    LabeledContent("Tool", value: command.tool)
                    LabeledContent("Where", value: command.place == "host" ? "On the machine" : "In the sandbox")
                    if let code = command.exitCode { LabeledContent("Exit code", value: String(code)) }
                    if let signal = command.signal { LabeledContent("Signal", value: String(signal)) }
                    LabeledContent("Started", value: command.startedAt.full)
                    if let end = command.finishedAt { LabeledContent("Took", value: Duration.seconds(end.timeIntervalSince(command.startedAt)).formatted(.units(maximumUnitCount: 2))) }
                    if let error = command.error { Text(error).foregroundStyle(.red) }
                    if let chat = command.chatId { Button("Open Chat") { app.open(.chat(chat)) } }
                    if command.state == "running" {
                        AsyncButton("Stop", systemImage: "stop.circle", role: .destructive) { self.command = try await app.api.send("POST", "/v1/commands/\(id)/stop") }
                    }
                }
                Section {
                    CodeBox(text: output.isEmpty ? "Nothing yet" : output)
                } header: { Text("Output") } footer: { if command.outputCut { Text("There was more output than was saved.") } }
            } else if error == nil { ProgressView() }
        }
        .formStyle(.grouped)
        .task { await follow() }
    }

    /// Reads the output as it grows.
    private func follow() async {
        var offset = 0
        output = ""
        do {
            while !Task.isCancelled {
                let current: Command = try await app.api.get("/v1/commands/\(id)")
                command = current
                while output.utf8.count < Self.shown {
                    let part: CommandOutput = try await app.api.get("/v1/commands/\(id)/output", ["offset": String(offset)])
                    output += part.text
                    guard let next = part.nextOffset else {
                        // At the end so far. What was sent is as long as its bytes, unless some were not text.
                        offset += part.text.utf8.count
                        break
                    }
                    offset = next
                }
                if current.state != "running" { break }
                try await Task.sleep(for: .seconds(1.5))
            }
        } catch { if !error.isCancellation { self.error = error.localizedDescription } }
    }
}

// MARK: Services

struct ServicesView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false

    var body: some View {
        ResourceList("/v1/services", empty: Empty("No services", Feature.services.icon, "Programs that keep running, such as a website or a bot.")) { (service: Service) in
            NavigationLink { ServiceView(id: service.id).navigationTitle(service.name) } label: {
                Row(service.name, service.error ?? service.command, icon: Feature.services.icon, isDimmed: !service.enabled) { StatePill(state: service.state) }
            }
            .deletable(app, "Delete “\(service.name)”?", message: "It is stopped. Files it wrote stay.", path: "/v1/services/\(service.id)")
        }
        .toolbar { Button("Add", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { ServiceEditor(service: nil) }
    }
}

private struct ServiceView: View {
    let id: String
    @Environment(AppModel.self) private var app
    @State private var editing: Service?
    @State private var log = ""

    private var path: String { "/v1/services/\(id)" }

    var body: some View {
        Loading { try await app.api.get(path) as Service } content: { service in
            Form {
                Section {
                    LabeledContent("State") { StatePill(state: service.state) }
                    if let error = service.error { Label(error, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange) }
                    Text(service.command).font(.callout.monospaced()).textSelection(.enabled)
                    if let folder = service.directory { LabeledContent("Folder", value: folder) }
                    if let port = service.port { LabeledContent("Port", value: "127.0.0.1:\(port)") }
                    if let health = service.healthPath { LabeledContent("Health check", value: health) }
                    LabeledContent("Restarted by itself", value: "\(service.restarts) times")
                    if !service.envNames.isEmpty { LabeledContent("Environment", value: service.envNames.joined(separator: ", ")) }
                }
                Section {
                    AsyncButton(service.state == "running" ? "Restart" : "Start", systemImage: "play") { try await change("start") }
                    if service.state == "running" || service.state == "waiting" { AsyncButton("Stop", systemImage: "stop", role: .destructive) { try await change("stop") } }
                }
                Section("Log") { CodeBox(text: log.isEmpty ? "Nothing yet" : log) }
            }
            .formStyle(.grouped)
            .toolbar { Button("Edit") { editing = service } }
        }
        .task {
            while !Task.isCancelled {
                if let new: ServiceLog = try? await app.api.get(path + "/log"), new.text != log { log = new.text }
                try? await Task.sleep(for: .seconds(2))
            }
        }
        .sheet(item: $editing) { ServiceEditor(service: $0) }
    }

    private func change(_ action: String) async throws {
        try await app.api.call("POST", "\(path)/\(action)")
        app.changed()
    }
}

private struct ServiceEditor: View {
    let service: Service?
    @Environment(AppModel.self) private var app
    @State private var name: String
    @State private var command: String
    @State private var folder: String
    @State private var health: String
    @State private var needsPort: Bool
    @State private var restart: String
    @State private var enabled: Bool
    @State private var profileID: String?
    @State private var environment: [SecretsEditor.Entry] = []
    @State private var replacesEnvironment = false

    init(service: Service?) {
        self.service = service
        _name = State(initialValue: service?.name ?? "")
        _command = State(initialValue: service?.command ?? "")
        _folder = State(initialValue: service?.directory ?? "")
        _health = State(initialValue: service?.healthPath ?? "")
        _needsPort = State(initialValue: service?.port != nil)
        _restart = State(initialValue: service?.restart ?? "on_failure")
        _enabled = State(initialValue: service?.enabled ?? true)
        _profileID = State(initialValue: service?.profileId)
    }

    var body: some View {
        EditorSheet(title: service?.name ?? "New Service", canSave: !name.isEmpty && !command.isEmpty) {
            var body: [String: JSON] = [
                "name": .string(name), "command": .string(command), "directory": .nonEmpty(folder), "health_path": needsPort ? .nonEmpty(health) : .null,
                "needs_port": .bool(needsPort), "restart": .string(restart), "enabled": .bool(enabled), "profile_id": .of(profileID),
            ]
            if replacesEnvironment || !environment.isEmpty { body["env"] = SecretsEditor.json(environment) }
            if let service { try await app.api.call("PUT", "/v1/services/\(service.id)", .object(body)) } else { try await app.api.call("POST", "/v1/services", .object(body)) }
            return true
        } fields: {
            Section {
                TextField("Name", text: $name, prompt: Text("lowercase-with-hyphens")).verbatimInput()
                TextField("Command", text: $command, axis: .vertical).font(.callout.monospaced()).verbatimInput()
                TextField("Folder", text: $folder, prompt: Text("Default")).verbatimInput()
            } footer: { Text(app.may("host.execute") ? "It runs on the server’s machine, and must stay in the foreground." : "It runs in your sandbox, and must stay in the foreground.") }
            Section {
                Toggle("Enabled", isOn: $enabled)
                Picker("When it ends, start again", selection: $restart) { Text("Always").tag("always"); Text("If it failed").tag("on_failure"); Text("Never").tag("never") }
                Toggle("Needs a port", isOn: $needsPort)
                if needsPort { TextField("Health check path", text: $health, prompt: Text("/health")).verbatimInput() }
                ProfilePicker(none: "None", selection: $profileID)
            } footer: { if needsPort { Text("The port is given to it as PORT. After three bad answers at the path, it is started again.") } }
            SecretsEditor(title: "Environment", stored: service?.envNames ?? [], entries: $environment, replaces: $replacesEnvironment)
        }
    }
}

// MARK: Sandbox and queue

struct MachineView: View {
    @Environment(AppModel.self) private var app
    @State private var queue: Queue?
    @State private var sandbox: Sandbox?
    @State private var error: String?

    var body: some View {
        Form {
            if let error { Section { Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.red) } }
            if let queue {
                Section("Load") {
                    gauge("Processor", queue.load.cpu)
                    gauge("Graphics", queue.load.gpu)
                    gauge("Memory", queue.load.memory)
                }
                Section("Queue") {
                    LabeledContent("Answers being written", value: queue.totalRunning.formatted())
                    LabeledContent("Waiting", value: queue.totalWaiting.formatted())
                    ForEach(queue.waiting, id: \.self) { run in
                        HStack {
                            Button("Yours, number \(run.position)") { app.open(.chat(run.chatId)) }
                            Spacer()
                            AsyncButton("Cancel", role: .destructive) {
                                try await app.api.call("POST", "/v1/runs/\(run.runId)/stop")
                                await load()
                            }
                        }
                        .buttonStyle(.borderless)
                    }
                }
            }
            if let sandbox {
                Section {
                    LabeledContent("State", value: sandbox.running ? "Running" : "Resting")
                    LabeledContent("Commands in it", value: sandbox.commands.formatted())
                    Button("Stop", systemImage: "stop") {
                        app.confirm("Stop the sandbox?", "Everything that runs in it stops. It starts again when needed.", button: "Stop") { try await app.api.call("DELETE", "/v1/sandbox") }
                    }
                    Button("Erase", systemImage: "trash", role: .destructive) {
                        app.confirm("Erase the sandbox?", "Every file in it is deleted, including installed packages.", button: "Erase") {
                            try await app.api.call("DELETE", "/v1/sandbox", query: ["erase": "true", "confirm": "true"])
                        }
                    }
                } header: { Text("Sandbox") } footer: { Text("Where the assistant runs code, away from the rest of the machine.") }
            }
            Section {
                Button("Close and Clear", systemImage: "trash", role: .destructive) {
                    app.confirm("Clear the browser?", "Its cookies and history are deleted, and the assistant is signed out of every site.", button: "Clear") { try await app.api.call("DELETE", "/v1/browser") }
                }
            } header: { Text("The assistant’s browser") }
        }
        .formStyle(.grouped)
        .task(id: app.revision) {
            while !Task.isCancelled {
                await load()
                try? await Task.sleep(for: .seconds(3))
            }
        }
    }

    private func load() async {
        do {
            async let queue: Queue = app.api.get("/v1/queue")
            async let sandbox: Sandbox = app.api.get("/v1/sandbox")
            (self.queue, self.sandbox) = try await (queue, sandbox)
            error = nil
        } catch { if !error.isCancellation { self.error = error.localizedDescription } }
    }

    @ViewBuilder private func gauge(_ title: String, _ percent: Double?) -> some View {
        if let percent {
            LabeledContent(title) {
                HStack {
                    ProgressView(value: min(max(percent, 0), 100), total: 100).tint(percent > 85 ? .orange : .brand).frame(width: 110)
                    Text("\(Int(percent)) %").monospacedDigit().frame(width: 48, alignment: .trailing)
                }
            }
        }
    }
}
