import SwiftUI

/// What can be typed after a slash in the message box.
enum SlashCommand: String, CaseIterable {
    case new, bg, effort, model, speak, snippets, stop

    private var aliases: [String] {
        switch self {
        case .new: ["clear"]
        case .bg: ["background"]
        case .snippets: ["snippet", "sn"]
        default: []
        }
    }
    var summary: String {
        switch self {
        case .new: "Start a new chat, with a first message if you like"
        case .bg: "Give the assistant a task in a chat of its own"
        case .effort: "How hard the assistant thinks in this chat"
        case .model: "Change this chat’s model"
        case .speak: "Read answers to typed messages aloud"
        case .snippets: "Insert a saved text"
        case .stop: "Stop the answer"
        }
    }
    var icon: String {
        switch self {
        case .new: "square.and.pencil"
        case .bg: "moon.zzz"
        case .effort: "gauge.with.dots.needle.50percent"
        case .model: "cpu"
        case .speak: "speaker.wave.2"
        case .snippets: "text.quote"
        case .stop: "stop.circle"
        }
    }
    var argument: String {
        switch self {
        case .new: " [message]"
        case .bg: " <task>"
        case .effort: " [level]"
        case .model, .snippets: " [name]"
        case .speak: " [on|off]"
        case .stop: ""
        }
    }
    var hasOptions: Bool { [.effort, .model, .snippets].contains(self) }
    var runsAtOnce: Bool { [.new, .speak, .stop].contains(self) }

    init?(name: String) {
        let name = name.lowercased()
        guard let command = Self.allCases.first(where: { $0.rawValue == name || $0.aliases.contains(name) }) else { return nil }
        self = command
    }

    func starts(with text: String) -> Bool {
        let text = text.lowercased()
        return ([rawValue] + aliases).contains { $0.hasPrefix(text) }
    }
}

/// The `/word rest` at the end of what is typed.
struct SlashToken {
    let start: String.Index
    let isFirst: Bool
    let name: String
    /// `nil` until there is a space after the name.
    let rest: String?

    init?(in text: String) {
        guard let slash = text.indices.last(where: { i in
            text[i] == "/" && (i == text.startIndex || text[text.index(before: i)].isWhitespace)
        }) else { return nil }
        let tail = text[text.index(after: slash)...]
        guard !tail.contains(where: \.isNewline) else { return nil }
        start = slash
        isFirst = text[..<slash].allSatisfy(\.isWhitespace)
        let space = tail.firstIndex(of: " ")
        name = String(tail[..<(space ?? tail.endIndex)])
        rest = space.map { tail[$0...].trimmingCharacters(in: .whitespaces) }
    }
}

struct SlashOption: Identifiable {
    enum Action {
        case command(SlashCommand)
        case effort(String?)
        case model(String?)
        case snippet(Snippet)
    }
    let id, title: String
    var detail = ""
    let icon: String
    var isChosen = false
    let action: Action
}

struct SlashMenu {
    let options: [SlashOption]
    let token: SlashToken
    var empty = ""
}

/// The chat setting for reasoning effort. Servers name their settings, so it is looked up among them.
@Observable final class EffortSetting {
    static let shared = EffortSetting()
    private(set) var levels: [String] = []
    private(set) var value: String?
    private(set) var isLoading = false
    @ObservationIgnored private var key: String?
    @ObservationIgnored private var chat: String?
    @ObservationIgnored private var loadedAt = Date.distantPast

    func load(chat: String, force: Bool = false) {
        guard force || self.chat != chat || loadedAt.timeIntervalSinceNow < -60 else { return }
        if self.chat != chat { (levels, value, key) = ([], nil, nil) }
        (self.chat, loadedAt, isLoading) = (chat, .now, true)
        Task {
            await refresh(chat)
            if self.chat == chat { isLoading = false }
        }
    }

    private func refresh(_ chat: String) async {
        let api = AppModel.shared.api
        guard let page: Page<Setting> = try? await api.get("/v1/settings", ["chat_id": chat]),
              let setting = page.items.first(where: { $0.key.contains("effort") && $0.scopes.contains("chat") }),
              let rules = try? await SettingRule.load(api), self.chat == chat else { return }
        key = setting.key
        levels = rules[setting.key]?.options ?? []
        value = setting.source == "chat" ? setting.value.string : nil
    }

    func set(_ level: String?, chat: String) async throws {
        guard self.chat == chat, let key else { return }
        let api = AppModel.shared.api
        let query: Query = ["scope": "chat", "chat_id": chat]
        if let level {
            try await api.call("PUT", "/v1/settings/\(key)", ["value": .string(level)], query: query)
        } else {
            try await api.call("DELETE", "/v1/settings/\(key)", query: query)
        }
        value = level
    }
}

/// Offers and runs the commands for one chat.
struct SlashCommands {
    let store: ChatStore
    private var app: AppModel { .shared }

    // MARK: Offering

    var menu: SlashMenu? {
        guard let token = SlashToken(in: store.text) else { return nil }
        guard let rest = token.rest else {
            let commands = SlashCommand.allCases.filter { (token.isFirst || $0 == .snippets) && $0.starts(with: token.name) }
            guard !commands.isEmpty else { return nil }
            return SlashMenu(options: commands.map {
                SlashOption(id: $0.rawValue, title: "/\($0.rawValue)\($0.argument)", detail: $0.summary, icon: $0.icon, action: .command($0))
            }, token: token)
        }
        guard let command = SlashCommand(name: token.name), command.hasOptions, token.isFirst || command == .snippets else { return nil }
        // A snippet’s name in the middle of a sentence is only offered while it matches.
        let options = options(for: command, rest)
        if options.isEmpty, !token.isFirst { return nil }
        return SlashMenu(options: options, token: token, empty: empty(command))
    }

    private func empty(_ command: SlashCommand) -> String {
        switch command {
        case .effort where store.id == nil: "Send a message first. Effort belongs to a chat."
        case .effort where EffortSetting.shared.isLoading: "Loading…"
        case .effort where EffortSetting.shared.levels.isEmpty: "Your server has no effort setting for chats."
        case .snippets where SnippetStore.shared.snippets.isEmpty: "No snippets yet. Add them in Settings."
        default: "Nothing matches"
        }
    }

    private func options(for command: SlashCommand, _ words: String) -> [SlashOption] {
        func matches(_ text: String) -> Bool { words.isEmpty || text.localizedCaseInsensitiveContains(words) }
        switch command {
        case .effort:
            guard let chat = store.id else { return [] }
            let effort = EffortSetting.shared
            // Not while a view is being drawn.
            Task { effort.load(chat: chat) }
            guard !effort.levels.isEmpty else { return [] }
            return [SlashOption(id: "default", title: "Default", icon: command.icon, isChosen: effort.value == nil, action: .effort(nil))]
                .filter { matches($0.title) }
                + effort.levels.filter { words.isEmpty || $0.lowercased().hasPrefix(words.lowercased()) }.map {
                    SlashOption(id: "effort-\($0)", title: $0.capitalized, icon: command.icon, isChosen: effort.value == $0, action: .effort($0))
                }
        case .model:
            let current = store.id == nil ? store.nextModel : store.chat?.modelId
            return [SlashOption(id: "default", title: "Default", icon: command.icon, isChosen: current == nil, action: .model(nil))]
                .filter { matches($0.title) }
                + app.chatModels.filter { matches($0.name) }.map {
                    SlashOption(id: $0.id, title: $0.name, icon: command.icon, isChosen: current == $0.id, action: .model($0.id))
                }
        case .snippets:
            return SnippetStore.shared.matching(words).map {
                SlashOption(id: $0.id.uuidString, title: $0.title, detail: $0.text.oneLine, icon: command.icon, action: .snippet($0))
            }
        default: return []
        }
    }

    // MARK: Running

    func pick(_ option: SlashOption, _ token: SlashToken) {
        guard token.start <= store.text.endIndex else { return }
        let before = String(store.text[..<token.start])
        switch option.action {
        case .command(let command):
            if command.runsAtOnce { run(command, "") } else { store.text = before + "/\(command.rawValue) " }
        case .snippet(let snippet):
            store.text = before + snippet.text
        case .effort(let level):
            store.text = before
            set(effort: level)
        case .model(let model):
            store.text = before
            set(model: model)
        }
    }

    /// True if what is typed was a command. Anything else is a message.
    func submit() -> Bool {
        let text = store.text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard text.hasPrefix("/") else { return false }
        let name = text.dropFirst().prefix { !$0.isWhitespace }
        guard let command = SlashCommand(name: String(name)) else { return false }
        let argument = text.dropFirst(name.count + 1).trimmingCharacters(in: .whitespacesAndNewlines)
        guard command.hasOptions else {
            run(command, argument)
            return true
        }
        let found = options(for: command, argument)
        if !argument.isEmpty, let option = found.first(where: { $0.title.lowercased() == argument.lowercased() }) ?? found.first,
           let token = SlashToken(in: text) {
            store.text = text
            pick(option, token)
        } else {
            store.error = argument.isEmpty ? "Say which one after /\(command.rawValue)." : empty(command)
        }
        return true
    }

    private func run(_ command: SlashCommand, _ argument: String) {
        store.text = ""
        switch command {
        case .new:
            app.newChat()
            if !argument.isEmpty {
                let draft = app.draft
                draft.text = argument
                Task { if await draft.send() { Voice.shared.read(draft, typed: true) } }
            }
        case .stop:
            if store.isAnswering { Task { await store.stop() } }
        case .speak:
            switch argument.lowercased() {
            case "": SpokenReplies.speaksTyped.toggle()
            case "on": SpokenReplies.speaksTyped = true
            case "off": SpokenReplies.speaksTyped = false
            default:
                store.error = "Use /speak, /speak on, or /speak off."
                return
            }
            if !SpokenReplies.speaksTyped, Voice.shared.dictation.isReplying { Voice.shared.silence() }
            store.notice = SpokenReplies.speaksTyped ? "Answers to typed messages are read aloud." : "Answers to typed messages are not read aloud."
        case .bg:
            background(argument)
        default: break
        }
    }

    private func set(model: String?) {
        guard store.id != nil else {
            store.nextModel = model
            return
        }
        Task {
            do { try await store.change(["model_id": .of(model)]) } catch { store.error = error.localizedDescription }
        }
    }

    private func set(effort: String?) {
        guard let chat = store.id else { return }
        Task {
            do {
                try await EffortSetting.shared.set(effort, chat: chat)
                store.notice = "Effort: \(effort?.capitalized ?? "Default")"
            } catch { store.error = error.localizedDescription }
        }
    }

    private func background(_ task: String) {
        if !task.isEmpty {
            Task {
                if let error = await BackgroundRuns.shared.start(task, like: store) {
                    store.text = "/bg \(task)"
                    store.error = error
                } else {
                    store.notice = "Working on it in a chat of its own."
                }
            }
        } else if store.isAnswering {
            BackgroundRuns.shared.follow(store)
            store.notice = "This answer goes on in the background."
        } else {
            store.error = "Type a task after /bg. Without one, it keeps an answer going in the background."
        }
    }
}

struct SlashPicker: View {
    let menu: SlashMenu
    let highlight: Int
    let pick: (SlashOption) -> Void

    var body: some View {
        if menu.options.isEmpty {
            Text(menu.empty).font(.callout).foregroundStyle(.secondary)
        } else {
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(spacing: 0) {
                        ForEach(Array(menu.options.enumerated()), id: \.element.id) { index, option in
                            Button { pick(option) } label: { row(option, index == highlight) }.buttonStyle(.plain)
                        }
                    }
                }
                .scrollBounceBehavior(.basedOnSize)
                .frame(height: CGFloat(min(menu.options.count, 6)) * 40)
                .onChange(of: highlight) { _, new in if menu.options.indices.contains(new) { proxy.scrollTo(menu.options[new].id) } }
            }
        }
    }

    private func row(_ option: SlashOption, _ isHighlighted: Bool) -> some View {
        HStack(spacing: 10) {
            Image(systemName: option.icon).foregroundStyle(.tint).frame(width: 20)
            Text(option.title).font(.callout).layoutPriority(1)
            Text(option.detail).font(.footnote).foregroundStyle(.secondary)
            Spacer(minLength: 0)
            if option.isChosen { Image(systemName: "checkmark").foregroundStyle(.tint) }
        }
        .lineLimit(1)
        .padding(.horizontal, 8)
        .frame(height: 40)
        .background(isHighlighted ? AnyShapeStyle(.quaternary) : AnyShapeStyle(.clear), in: .rect(cornerRadius: 10))
        .contentShape(.rect)
        .accessibilityAddTraits(option.isChosen ? .isSelected : [])
    }
}
