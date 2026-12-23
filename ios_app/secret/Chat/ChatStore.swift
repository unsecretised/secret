import SwiftUI
import UniformTypeIdentifiers

/// An answer while it is being written.
struct LiveAnswer {
    var parts: [Part] = []
    var model: String?
    var status = "queued"
    var note: String?

    mutating func append(_ type: String, _ text: String) {
        if parts.last?.type == type {
            parts[parts.count - 1].text = (parts[parts.count - 1].text ?? "") + text
        } else {
            parts.append(Part(type: type, text: text))
        }
    }

    /// Something the assistant called and that has not come back.
    var openCall: Part? {
        let finished = Set(parts.filter { $0.type == "tool_output" }.compactMap(\.id))
        return parts.last { $0.type == "tool_call" && !finished.contains($0.id ?? "") }
    }
}

struct Attachment: Identifiable {
    let id = UUID()
    let name: String
    var artifact: Artifact?
    var error: String?
}

/// One chat: its messages, the answer being written, and what is typed but not sent.
@Observable final class ChatStore: Hashable {
    private(set) var id: String?
    private(set) var chat: Chat?
    private(set) var messages: [Message] = []
    private(set) var live: LiveAnswer?
    private(set) var runID: String?
    private(set) var isLoaded: Bool
    private(set) var isStale = false
    private(set) var isSending = false
    var error: String?
    /// Says what a command did, until the next message.
    var notice: String?
    /// How many screens show it. Two for a moment, while one replaces the other.
    @ObservationIgnored var viewers = 0

    // The composer
    var text = ""
    var attachments: [Attachment] = []
    /// For the next answer only, or for the whole chat while it is new.
    var nextModel: String?
    var profileID: String?
    var noMemory = false

    @ObservationIgnored private var follower: Task<Void, Never>?
    @ObservationIgnored private var pending = LiveAnswer()
    @ObservationIgnored private var flush: Task<Void, Never>?
    @ObservationIgnored private let activity = LiveAnswerActivity()
    /// Kept when sending fails, so that trying again cannot send twice.
    @ObservationIgnored private var attempt: (body: JSON, key: String)?

    private var app: AppModel { .shared }

    init(id: String? = nil, chat: Chat? = nil) {
        self.id = id
        self.chat = chat
        isLoaded = id == nil
    }

    nonisolated static func == (a: ChatStore, b: ChatStore) -> Bool { a === b }
    nonisolated func hash(into hasher: inout Hasher) { hasher.combine(ObjectIdentifier(self)) }

    var isAnswering: Bool { live != nil }
    var title: String { chat?.title ?? (id == nil ? "New Chat" : "Chat") }
    var canSend: Bool {
        let hasContent = !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !attachments.isEmpty
        return hasContent && !isAnswering && !isSending && attachments.allSatisfy { $0.artifact != nil }
    }

    // MARK: Loading

    func load(follow: Bool = true) async {
        guard let id else { return }
        if !isLoaded, let cached: ChatDetail = Cache.load("chat-\(id)") {
            (chat, messages) = (cached.chat, cached.messages)
            isLoaded = true
            isStale = true
        }
        do {
            let data = try await app.api.data("GET", "/v1/chats/\(id)")
            let detail: ChatDetail = try API.decode(data)
            Cache.save(data, "chat-\(id)")
            chat = detail.chat
            messages = detail.messages
            isLoaded = true
            isStale = false
            error = nil
            if follow, let run = detail.activeRunId { self.follow(run) }
            // It ended while nobody was looking.
            if detail.activeRunId == nil, follower != nil { stopFollowing() }
        } catch {
            guard !error.isCancellation else { return }
            // An old copy with a note is better than an alert.
            if isLoaded, !messages.isEmpty { isStale = true } else { self.error = error.localizedDescription }
        }
    }

    // MARK: Sending

    /// Sends what is in the message box, or these words, which leave the box as it is.
    @discardableResult
    func send(_ words: String? = nil) async -> Bool {
        guard words == nil ? canSend : !isAnswering && !isSending else { return false }
        let files = words == nil ? attachments : []
        var body: [String: JSON] = [
            "text": .string(words ?? text),
            "attachments": .array(files.compactMap { $0.artifact.map { .string($0.id) } }),
        ]
        if let nextModel { body["model_id"] = .string(nextModel) }
        if id == nil {
            body["profile_id"] = .of(profileID)
            body["no_memory"] = .bool(noMemory)
        }
        let path = id.map { "/v1/chats/\($0)/messages" } ?? "/v1/chats"
        guard await start(path, .object(body)) else { return false }
        if words == nil {
            text = ""
            attachments = []
        }
        nextModel = nil
        notice = nil
        return true
    }

    /// Asks for an answer, and follows it. False if the server refused.
    @discardableResult
    private func start(_ path: String, _ body: JSON) async -> Bool {
        isSending = true
        defer { isSending = false }
        if attempt?.body != body { attempt = (body, UUID().uuidString) }
        do {
            let started: Started = try await app.api.send(
                "POST", path, body, headers: ["Idempotency-Key": attempt?.key ?? UUID().uuidString])
            attempt = nil
            if id == nil {
                id = started.chatId
                app.adopt(self, id: started.chatId)
            }
            await load(follow: false)
            if let run = started.runId { follow(run) }
            app.chatRevision += 1
            return true
        } catch {
            if !error.isCancellation { self.error = error.localizedDescription }
            return false
        }
    }

    func edit(_ message: Message, text: String) async {
        await start("/v1/messages/\(message.id)/edit", ["text": .string(text)])
    }

    func regenerate(_ message: Message, model: String? = nil) async {
        await start("/v1/messages/\(message.id)/regenerate", model.map { ["model_id": .string($0)] } ?? [:])
    }

    func show(version: String) async {
        guard let id else { return }
        do {
            try await app.api.call("PUT", "/v1/chats/\(id)/version", ["message_id": .string(version)])
            await load()
        } catch { self.error = error.localizedDescription }
    }

    func branch(from message: Message) async {
        do {
            let started: Started = try await app.api.send(
                "POST", "/v1/messages/\(message.id)/branch", headers: ["Idempotency-Key": UUID().uuidString])
            app.chatRevision += 1
            app.open(.chat(started.chatId))
        } catch { self.error = error.localizedDescription }
    }

    func change(_ changes: JSON) async throws {
        guard let id else { return }
        chat = try await app.api.send("PATCH", "/v1/chats/\(id)", changes) as Chat
        app.chatRevision += 1
    }

    func stop() async {
        guard let runID else { return }
        do { try await app.api.call("POST", "/v1/runs/\(runID)/stop") } catch { self.error = error.localizedDescription }
        // Usually the stream says so itself. If it is gone, look.
        if follower == nil { await finish() }
    }

    // MARK: Following an answer

    func stopFollowing() {
        follower?.cancel()
        follower = nil
        flush?.cancel()
        flush = nil
        live = nil
        runID = nil
        Voice.shared.handle(.finished, from: self)
    }

    /// Continues after an approval or an answered question.
    func resume() async {
        guard live?.status == "waiting", follower == nil else { return }
        await load()
        if follower == nil {
            live = nil
            Voice.shared.handle(.finished, from: self)
        }
    }

    private func follow(_ run: String) {
        guard runID != run || follower == nil else { return }
        follower?.cancel()
        runID = run
        pending = LiveAnswer()
        live = pending
        if let id { activity.start(chat: id, title: title) }

        follower = Task { [weak self, api = app.api] in
            var last = 0
            var failures = 0
            var watcher: Task<Void, Never>?
            defer { watcher?.cancel() }

            while !Task.isCancelled {
                var hasNews = false
                var isDone = false
                do {
                    for try await event in api.events(run: run, after: last) {
                        guard let self, !Task.isCancelled else { return }
                        last = max(last, event.id)
                        failures = 0
                        hasNews = true
                        isDone = event.name == "done"
                        apply(event)
                        // The stream does not say that it waits for an approval; the inbox does.
                        if event.name == "tool_start", watcher == nil {
                            watcher = Task { [weak self] in
                                while !Task.isCancelled {
                                    try? await Task.sleep(for: .seconds(1.5))
                                    guard let self, !Task.isCancelled else { return }
                                    if pending.openCall != nil { await app.refreshInbox() }
                                }
                            }
                        }
                    }
                    // A proxy may close the stream early. Without `done`, there is more to come.
                    if isDone || !hasNews { break }
                } catch let error as APIError where error.status < 500 {
                    break  // Such as 410: it ended a while ago.
                } catch {
                    failures += 1
                    guard let self, !Task.isCancelled else { return }
                    pending.note = "Reconnecting…"
                    showSoon()
                    if failures > 8 { break }
                    try? await Task.sleep(for: .seconds(min(pow(1.7, Double(failures)), 20)))
                }
            }
            guard let self, !Task.isCancelled else { return }
            await finish()
        }
    }

    private func apply(_ event: RunEvent) {
        let data = event.data
        let text = data["text"]?.string ?? ""
        if event.name != "done", event.name != "queue" { pending.status = "running" }
        switch event.name {
        case "queue":
            pending.note = data["position"]?.int.map { $0 > 1 ? "Number \($0) in the queue" : "Next in the queue" } ?? "Waiting for its turn"
        case "start":
            pending.model = data["model"]?.string
            pending.note = nil
        case "summarising":
            pending.note = "Summarising older messages…"
        case "memory":
            let count = data["items"]?.array?.count ?? 0
            if count > 0 { pending.note = "Remembered \(count) \(count == 1 ? "thing" : "things")" }
        case "thinking", "text":
            pending.note = nil
            pending.append(event.name, text)
            Voice.shared.handle(.text(text, thinking: event.name == "thinking"), from: self, run: runID, id: event.id)
        case "tool_start":
            Voice.shared.handle(.stepEnded, from: self, run: runID, id: event.id)
            pending.note = nil
            pending.parts.append(
                Part(type: "tool_call", id: data["id"]?.string, name: data["name"]?.string,
                     arguments: data["arguments"]?.string ?? data["arguments"]?.pretty))
        case "tool_output":
            pending.parts.append(Part(type: "tool_output", text: text, id: data["id"]?.string, ok: data["ok"]?.bool))
        case "retry":
            pending.note = "Trying another model: \(data["error"]?.string ?? "the first one failed")"
        case "done":
            pending.status = data["status"]?.string ?? "complete"
        default: break
        }
        showSoon()
    }

    /// Words arrive faster than they need to be drawn.
    private func showSoon() {
        guard flush == nil else { return }
        flush = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(60))
            guard let self, !Task.isCancelled else { return }
            flush = nil
            guard live != nil else { return }
            live = pending
            let tool = pending.openCall?.name
            activity.update(pending.status, tool.map { "Using \($0)" } ?? pending.note ?? (pending.status == "running" ? "Writing" : ""))
        }
    }

    /// The stream is over: take the server's version of what happened.
    private func finish() async {
        flush?.cancel()
        flush = nil
        await load(follow: false)
        await app.refreshInbox()
        follower = nil
        let status = messages.last { !$0.isUser }?.status ?? pending.status
        if status == "waiting" {
            pending.status = "waiting"
            live = pending
            activity.update("waiting", "Needs you")
            Voice.shared.handle(.waiting, from: self)
            // It may have been allowed already.
            Task {
                try? await Task.sleep(for: .seconds(2))
                if let id, !app.needsYou(in: id) { await resume() }
            }
        } else if ["queued", "running"].contains(status), !isStale {
            // Lost the stream, but it goes on. Look again in a while.
            live?.note = "Still working…"
            Task {
                try? await Task.sleep(for: .seconds(5))
                await load()
                if follower == nil, live?.status != "waiting" {
                    live = nil
                    Voice.shared.handle(.finished, from: self)
                }
            }
        } else {
            live = nil
            runID = nil
            activity.end(status)
            Voice.shared.handle(.finished, from: self)
            Notifier.finished(self, status: status)
        }
        app.chatRevision += 1
        // The title is written after the first answer.
        if messages.count <= 2 {
            Task {
                try? await Task.sleep(for: .seconds(4))
                guard !isAnswering else { return }
                await load()
                app.chatRevision += 1
            }
        }
    }

    // MARK: Attachments

    func attach(_ data: Data, name: String) {
        let attachment = Attachment(name: name)
        attachments.append(attachment)
        let query: Query = ["name": name, "profile_id": chat?.profileId ?? (id == nil ? profileID : nil)]
        Task {
            @MainActor func update(_ change: (inout Attachment) -> Void) {
                if let i = attachments.firstIndex(where: { $0.id == attachment.id }) { change(&attachments[i]) }
            }
            do {
                let artifact = try await app.api.upload(data, query: query)
                update { $0.artifact = artifact }
            } catch {
                update { $0.error = error.localizedDescription }
            }
        }
    }

    func attach(_ url: URL) {
        let isScoped = url.startAccessingSecurityScopedResource()
        defer { if isScoped { url.stopAccessingSecurityScopedResource() } }
        do { attach(try Data(contentsOf: url), name: url.lastPathComponent) } catch { self.error = error.localizedDescription }
    }

    /// Photos arrive without a name.
    func attach(_ data: Data, type: UTType?) {
        let name = "Photo \(Date.now.formatted(.verbatim("\(year: .defaultDigits)-\(month: .twoDigits)-\(day: .twoDigits) \(hour: .twoDigits(clock: .twentyFourHour, hourCycle: .zeroBased)).\(minute: .twoDigits).\(second: .twoDigits)", timeZone: .current, calendar: .current)))"
        attach(data, name: "\(name).\(type?.preferredFilenameExtension ?? "jpg")")
    }
}
