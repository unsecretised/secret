import QuickLook
import SwiftUI

// MARK: Schedules

struct SchedulesView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false

    var body: some View {
        ResourceList("/v1/schedules", empty: Empty("No schedules", Feature.schedules.icon, "Have the assistant do something at certain times.")) { (schedule: Schedule) in
            NavigationLink { ScheduleView(id: schedule.id).navigationTitle(schedule.name) } label: {
                Row(schedule.name, schedule.next.first.map { "Next \($0.full)" } ?? (schedule.enabled ? "Over" : "Off"),
                    icon: schedule.answer ? "sparkles" : "bell", isDimmed: !schedule.enabled)
            }
            .deletable(app, "Delete “\(schedule.name)”?", message: "Chats it started stay.", path: "/v1/schedules/\(schedule.id)")
        }
        .toolbar { Button("Add", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { ScheduleEditor(schedule: nil) }
    }
}

private struct ScheduleView: View {
    let id: String
    @Environment(AppModel.self) private var app
    @State private var editing: Schedule?

    var body: some View {
        Loading {
            async let schedule: Schedule = app.api.get("/v1/schedules/\(id)")
            async let runs: Page<ScheduleRun> = app.api.get("/v1/schedules/\(id)/runs")
            return try await (schedule, runs.items)
        } content: { schedule, runs in
            Form {
                Section {
                    Text(schedule.text)
                    if let cron = schedule.cron { LabeledContent("Times") { Text(cron).monospaced() } }
                    if let at = schedule.at { LabeledContent("Once", value: at.full) }
                    LabeledContent("Time zone", value: schedule.timeZone)
                    LabeledContent("The assistant", value: schedule.answer ? "Answers" : "Only reminds you")
                    AsyncButton("Run Now", systemImage: "play") {
                        let started: Started = try await app.api.send("POST", "/v1/schedules/\(id)/run")
                        app.chatRevision += 1
                        app.open(.chat(started.chatId))
                    }
                }
                Section("Coming up") {
                    ForEach(schedule.next, id: \.self) { Text($0.full) }
                    if schedule.next.isEmpty { Text(schedule.enabled ? "It is over." : "It is turned off.").foregroundStyle(.secondary) }
                }
                Section("History") {
                    ForEach(runs, id: \.self) { run in
                        Button { if let chat = run.chatId { app.open(.chat(chat)) } } label: {
                            Row(run.dueAt.full, run.reason ?? (run.manual ? "By hand" : nil)) { StatePill(state: run.state) }
                        }
                        .buttonStyle(.plain).disabled(run.chatId == nil)
                    }
                    if runs.isEmpty { Text("It has not run yet.").foregroundStyle(.secondary) }
                }
            }
            .formStyle(.grouped)
            .toolbar { Button("Edit") { editing = schedule } }
        }
        .sheet(item: $editing) { ScheduleEditor(schedule: $0) }
    }
}

private struct ScheduleEditor: View {
    enum Rhythm: String, CaseIterable { case once = "Once", daily = "Every day", weekdays = "Weekdays", weekly = "Every week", monthly = "Every month", custom = "Custom" }

    let schedule: Schedule?
    @Environment(AppModel.self) private var app
    @State private var name: String
    @State private var text: String
    @State private var answers: Bool
    @State private var enabled: Bool
    @State private var rhythm: Rhythm
    @State private var date: Date
    @State private var cron: String
    @State private var zone: String
    @State private var chatID: String?
    @State private var profileID: String?
    @State private var modelID: String?
    @State private var missed: String
    @State private var overlap: String

    init(schedule: Schedule?) {
        self.schedule = schedule
        _name = State(initialValue: schedule?.name ?? "")
        _text = State(initialValue: schedule?.text ?? "")
        _answers = State(initialValue: schedule?.answer ?? true)
        _enabled = State(initialValue: schedule?.enabled ?? true)
        // What exists is shown exactly as it is, not guessed back into a rhythm.
        _rhythm = State(initialValue: schedule == nil ? .daily : schedule?.cron == nil ? .once : .custom)
        _date = State(initialValue: schedule?.at ?? Calendar.current.date(bySettingHour: 9, minute: 0, second: 0, of: .now.addingTimeInterval(86400)) ?? .now)
        _cron = State(initialValue: schedule?.cron ?? "0 9 * * MON-FRI")
        _zone = State(initialValue: schedule?.timeZone ?? TimeZone.current.identifier)
        _chatID = State(initialValue: schedule?.chatId)
        _profileID = State(initialValue: schedule?.profileId)
        _modelID = State(initialValue: schedule?.modelId)
        _missed = State(initialValue: schedule?.missed ?? "run")
        _overlap = State(initialValue: schedule?.overlap ?? "skip")
    }

    private var expression: String {
        let parts = Calendar.current.dateComponents([.minute, .hour, .day, .weekday], from: date)
        let time = "\(parts.minute ?? 0) \(parts.hour ?? 9)"
        switch rhythm {
        case .once, .custom: return cron
        case .daily: return "\(time) * * *"
        case .weekdays: return "\(time) * * MON-FRI"
        case .weekly: return "\(time) * * \(["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"][(parts.weekday ?? 1) - 1])"
        case .monthly: return "\(time) \(parts.day ?? 1) * *"
        }
    }

    var body: some View {
        EditorSheet(title: schedule?.name ?? "New Schedule", canSave: !name.isEmpty && !text.isEmpty) {
            let body: JSON = [
                "name": .string(name), "text": .string(text), "answer": .bool(answers), "enabled": .bool(enabled),
                "at": rhythm == .once ? .of(date) : .null, "cron": rhythm == .once ? .null : .string(expression), "time_zone": .nonEmpty(zone),
                "chat_id": .of(chatID), "profile_id": chatID == nil ? .of(profileID) : .null, "model_id": .of(modelID),
                "missed": .string(missed), "overlap": .string(overlap),
            ]
            if let schedule { try await app.api.call("PUT", "/v1/schedules/\(schedule.id)", body) } else { try await app.api.call("POST", "/v1/schedules", body) }
            return true
        } fields: {
            Section {
                TextField("Name", text: $name)
                TextField("What to say", text: $text, prompt: Text("Summarise my new mail"), axis: .vertical)
                Toggle("The assistant answers", isOn: $answers)
                Toggle("Enabled", isOn: $enabled)
            } footer: { Text("As if you had written it then. Without an answer, it is only a reminder.") }
            Section("When") {
                Picker("Repeat", selection: $rhythm) { ForEach(Rhythm.allCases, id: \.self) { Text($0.rawValue) } }
                switch rhythm {
                case .once: DatePicker("At", selection: $date)
                case .daily, .weekdays: DatePicker("At", selection: $date, displayedComponents: .hourAndMinute)
                case .weekly, .monthly: DatePicker("From", selection: $date)
                case .custom:
                    TextField("Cron", text: $cron, prompt: Text("0 9 * * MON-FRI")).monospaced().verbatimInput()
                }
                if rhythm != .once { TextField("Time zone", text: $zone).verbatimInput() }
            }
            Section("Where") {
                ChatPicker(selection: $chatID)
                if chatID == nil { ProfilePicker(none: "None", selection: $profileID) }
                ModelPicker(selection: $modelID)
            }
            Section {
                Picker("If the server was off", selection: $missed) { Text("Run it later").tag("run"); Text("Skip it").tag("skip") }
                Picker("If the last one still runs", selection: $overlap) {
                    Text("Skip").tag("skip")
                    Text("Wait").tag("wait")
                    if chatID == nil || overlap == "allow" { Text("Run both").tag("allow") }
                }
            }
        }
    }
}

// MARK: Webhooks

struct WebhooksView: View {
    @Environment(AppModel.self) private var app
    @State private var isAdding = false
    @State private var address: String?

    var body: some View {
        ResourceList("/v1/webhooks", empty: Empty("No webhooks", Feature.webhooks.icon, "Have something happen when others send data, or when mail arrives.")) { (hook: Webhook) in
            NavigationLink { WebhookView(id: hook.id).navigationTitle(hook.name) } label: {
                Row(hook.name, hook.text ?? "Runs code", icon: hook.source == "email" ? "envelope" : Feature.webhooks.icon, isDimmed: !hook.enabled)
            }
            .deletable(app, "Delete “\(hook.name)”?", message: "Its history goes with it. Chats it started stay.", path: "/v1/webhooks/\(hook.id)")
        }
        .toolbar { Button("Add", systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { WebhookEditor(webhook: nil) { address = $0 } }
        .sheet(isPresented: Binding(get: { address != nil && !isAdding }, set: { if !$0 { address = nil } })) {
            OneTimeSecret(title: "Webhook Address", note: "Send things here. The address is shown only now; you can make a new one later.", value: address ?? "")
        }
    }
}

private struct WebhookView: View {
    let id: String
    @Environment(AppModel.self) private var app
    @State private var editing: Webhook?
    @State private var address: String?
    @State private var isTesting = false

    private var path: String { "/v1/webhooks/\(id)" }

    var body: some View {
        Loading {
            async let hook: Webhook = app.api.get(path)
            async let deliveries: Page<Delivery> = app.api.get(path + "/deliveries")
            return try await (hook, deliveries.items)
        } content: { hook, deliveries in
            Form {
                Section {
                    if let text = hook.text { Text(text) }
                    LabeledContent("When", value: hook.source == "email" ? "Mail arrives" : "Someone sends to its address")
                    if hook.source != "email" { LabeledContent("Senders prove themselves by", value: WebhookEditor.verifications[hook.verification] ?? hook.verification) }
                    Button("Test…", systemImage: "play") { isTesting = true }
                    if hook.source != "email" {
                        Button("Make a New Address", systemImage: "arrow.triangle.2.circlepath") {
                            app.confirm("Make a new address?", "The old one stops working.", button: "Make New") {
                                address = (try await app.api.send("POST", path + "/address") as PageLink).url
                            }
                        }
                    }
                }
                if let code = hook.code { Section("Code") { CodeBlock(language: "python", text: code) } }
                Section("Deliveries") {
                    ForEach(deliveries) { delivery in
                        NavigationLink { DeliveryView(id: delivery.id).navigationTitle("Delivery") } label: {
                            Row(delivery.receivedAt.full, delivery.output ?? (delivery.test ? "A test" : nil)) { StatePill(state: delivery.state) }
                        }
                    }
                    if deliveries.isEmpty { Text("Nothing has arrived yet.").foregroundStyle(.secondary) }
                }
            }
            .formStyle(.grouped)
            .toolbar { Button("Edit") { editing = hook } }
        }
        .sheet(item: $editing) { WebhookEditor(webhook: $0) { address = $0 } }
        .sheet(isPresented: $isTesting) { WebhookTest(path: path) }
        .sheet(isPresented: Binding(get: { address != nil && editing == nil }, set: { if !$0 { address = nil } })) {
            OneTimeSecret(title: "Webhook Address", note: "It is shown only now.", value: address ?? "")
        }
    }

    private struct WebhookTest: View {
        let path: String
        @Environment(AppModel.self) private var app
        @State private var text = "{}"

        var body: some View {
            EditorSheet(title: "Test Webhook", action: "Send") {
                try await app.api.call("POST", path + "/test", ["body": .string(text)])
                // Give it a moment, so that the list shows how it went.
                try? await Task.sleep(for: .seconds(1))
                return true
            } fields: {
                Section { TextArea(prompt: "What arrives", text: $text, isCode: true, minHeight: 200) } footer: { Text("As if this had arrived, without checking who sent it.") }
            }
        }
    }
}

private struct DeliveryView: View {
    let id: String
    @Environment(AppModel.self) private var app

    var body: some View {
        Loading { try await app.api.get("/v1/webhook-deliveries/\(id)") as Delivery } content: { delivery in
            Form {
                Section {
                    LabeledContent("State") { StatePill(state: delivery.state) }
                    LabeledContent("Arrived", value: delivery.receivedAt.full)
                    if let end = delivery.finishedAt { LabeledContent("Finished", value: end.full) }
                    if let chat = delivery.chatId { Button("Open Chat") { app.open(.chat(chat)) } }
                }
                if let output = delivery.output { Section("Output") { CodeBox(text: output) } }
                Section("Body") { CodeBox(text: delivery.body.map { JSON.parse($0)?.pretty ?? $0 } ?? "") }
                Section("Headers") { CodeBox(text: delivery.headers.pretty) }
            }
            .formStyle(.grouped)
        }
    }
}

private struct WebhookEditor: View {
    static let verifications = ["none": "Knowing the address", "header": "A secret in a header", "github": "GitHub’s signature", "standard": "Standard Webhooks"]

    let webhook: Webhook?
    let onAddress: (String) -> Void
    @Environment(AppModel.self) private var app
    @State private var name: String
    @State private var source: String
    @State private var verification: String
    @State private var header: String
    @State private var secret = ""
    @State private var text: String
    @State private var code: String
    @State private var enabled: Bool
    @State private var chatID: String?
    @State private var profileID: String?
    @State private var modelID: String?

    init(webhook: Webhook?, onAddress: @escaping (String) -> Void) {
        self.webhook = webhook
        self.onAddress = onAddress
        _name = State(initialValue: webhook?.name ?? "")
        _source = State(initialValue: webhook?.source ?? "address")
        _verification = State(initialValue: webhook?.verification ?? "none")
        _header = State(initialValue: webhook?.header ?? "")
        _text = State(initialValue: webhook?.text ?? "")
        _code = State(initialValue: webhook?.code ?? "")
        _enabled = State(initialValue: webhook?.enabled ?? true)
        _chatID = State(initialValue: webhook?.chatId)
        _profileID = State(initialValue: webhook?.profileId)
        _modelID = State(initialValue: webhook?.modelId)
    }

    var body: some View {
        EditorSheet(title: webhook?.name ?? "New Webhook", canSave: !name.isEmpty && !(text.isEmpty && code.isEmpty)) {
            let isAddress = source == "address"
            var body: [String: JSON] = [
                "name": .string(name), "source": .string(source), "verification": .string(isAddress ? verification : "none"),
                "header": isAddress && verification == "header" ? .nonEmpty(header) : .null, "text": .nonEmpty(text),
                "code": code.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? .null : .string(code), "enabled": .bool(enabled),
                "chat_id": .of(chatID), "profile_id": chatID == nil ? .of(profileID) : .null, "model_id": .of(modelID),
            ]
            if !secret.isEmpty { body["secret"] = .string(secret) }
            let saved: Webhook
            if let webhook {
                saved = try await app.api.send("PUT", "/v1/webhooks/\(webhook.id)", .object(body))
            } else {
                saved = try await app.api.send("POST", "/v1/webhooks", .object(body))
            }
            if let url = saved.url { onAddress(url) }
            return true
        } fields: {
            Section {
                TextField("Name", text: $name)
                Picker("When", selection: $source) { Text("Someone sends to its address").tag("address"); Text("Mail arrives").tag("email") }
                Toggle("Enabled", isOn: $enabled)
            }
            if source == "address" {
                Section {
                    Picker("Senders prove themselves by", selection: $verification) {
                        ForEach(["none", "header", "github", "standard"], id: \.self) { Text(Self.verifications[$0] ?? $0) }
                    }
                    if verification == "header" { TextField("Header", text: $header, prompt: Text("X-Gitlab-Token")).verbatimInput() }
                    if verification != "none" { SecureField("Secret", text: $secret, prompt: Text(webhook == nil ? "8 characters or more" : "Unchanged")) }
                }
            }
            Section {
                TextArea(prompt: "What the assistant should do", text: $text, minHeight: 90)
                ChatPicker(selection: $chatID)
                if chatID == nil { ProfilePicker(none: "None", selection: $profileID) }
                ModelPicker(selection: $modelID)
            } header: { Text("Then") } footer: { Text("The assistant is also given what the code returned, or everything that arrived if there is no code.") }
            Section { TextArea(prompt: "def run(headers, body, data):", text: $code, isCode: true, minHeight: 130) } header: { Text("Code (optional)") } footer: {
                Text("Python that looks at it first. It runs each time without asking. If it returns nothing, no chat is started.")
            }
        }
    }
}

// MARK: Email

struct EmailView: View {
    @Environment(AppModel.self) private var app
    @State private var search = ""
    @State private var query = ""
    @State private var address: String?

    var body: some View {
        ResourceList("/v1/emails", query: ["search": query.isEmpty ? nil : query], empty: Empty("No mail", "envelope", "Mail that you forward to Secret appears here.")) {
            AddressRow { address = $0 }
        } row: { (email: Email) in
            NavigationLink { EmailDetail(id: email.id) } label: {
                Row(email.subject.isEmpty ? "No subject" : email.subject, email.from) {
                    VStack(alignment: .trailing) {
                        Text(email.receivedAt.relative)
                        if email.attachmentCount > 0 { Image(systemName: "paperclip") }
                    }
                    .font(.caption).foregroundStyle(.secondary)
                }
            }
            .deletable(app, "Delete this email?", path: "/v1/emails/\(email.id)")
        }
        .searchable(text: $search, prompt: "Sender, subject, or text")
        .task(id: search) {
            try? await Task.sleep(for: .milliseconds(300))
            if !Task.isCancelled { query = search.trimmingCharacters(in: .whitespaces) }
        }
        .sheet(isPresented: Binding(get: { address != nil }, set: { if !$0 { address = nil } })) {
            OneTimeSecret(title: "Mail Address", note: "Set this as EMAILINPUT_URL of the worker that forwards your mail. Anyone who has it can put mail in your mailbox. It is shown only now.", value: address ?? "")
        }
    }

    private struct AddressRow: View {
        let onCreate: (String) -> Void
        @Environment(AppModel.self) private var app
        @State private var current: EmailAddress?

        var body: some View {
            Row("Forwarding address", current?.createdAt.map { "Made \($0.relative)" } ?? "There is none", icon: "arrow.turn.up.right") {
                Menu("Change", systemImage: "ellipsis.circle") {
                    Button(current?.createdAt == nil ? "Make an Address" : "Make a New Address") {
                        if current?.createdAt == nil { app.perform(make) } else {
                            app.confirm("Make a new address?", "The old one stops working.", button: "Make New", action: make)
                        }
                    }
                    if current?.createdAt != nil {
                        Button("Stop Taking Mail", role: .destructive) {
                            app.confirm("Stop taking mail?", "What has arrived stays.", button: "Stop") { try await app.api.call("DELETE", "/v1/email-address") }
                        }
                    }
                }
                .labelStyle(.iconOnly).menuStyle(.button).buttonStyle(.borderless).fixedSize()
            }
            .task(id: app.revision) { current = try? await app.api.get("/v1/email-address") }
        }

        private func make() async throws { onCreate((try await app.api.send("POST", "/v1/email-address") as PageLink).url) }
    }
}

private struct EmailDetail: View {
    let id: String
    @Environment(AppModel.self) private var app
    @State private var preview: URL?

    var body: some View {
        Loading { try await app.api.get("/v1/emails/\(id)") as Email } content: { email in
            Form {
                Section {
                    LabeledContent("From", value: email.from)
                    LabeledContent("To", value: email.to)
                    LabeledContent("Arrived", value: email.receivedAt.full)
                } footer: { Text("Who it is from can be fake.") }
                Section { Text(email.text ?? "").textSelection(.enabled) }
                if let attachments = email.attachments, !attachments.isEmpty {
                    Section("Attachments") {
                        ForEach(attachments, id: \.number) { file in
                            AsyncButton { preview = try await app.api.download("/v1/emails/\(id)/attachments/\(file.number)", name: file.name) } label: {
                                Row(file.name, file.sizeBytes.bytes, icon: Files.icon(file.mediaType))
                            }
                        }
                    }
                }
                Section {
                    AsyncButton("Original Message", systemImage: "doc.plaintext") { preview = try await app.api.download("/v1/emails/\(id)/raw", name: "Message.eml") }
                }
            }
            .formStyle(.grouped)
            .navigationTitle(email.subject)
        }
        .quickLookPreview($preview)
    }
}
