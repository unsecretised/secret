import SwiftUI

/// What is read aloud after you speak to the assistant.
enum SpokenReplies: String, CaseIterable, Identifiable {
    case off, answer, thinking

    static let key = "voice.replies"
    /// Also reads answers to messages that you type.
    static let typedKey = "voice.typed"
    /// Sends what you dictate once you pause.
    static let sendsKey = "voice.sends"
    /// Listens while an answer is read aloud, and stops reading when you speak.
    static let interruptsKey = "voice.interrupts"

    static var current: SpokenReplies { UserDefaults.standard.string(forKey: key).flatMap(SpokenReplies.init) ?? .answer }
    static var speaksTyped: Bool {
        get { UserDefaults.standard.bool(forKey: typedKey) }
        set { UserDefaults.standard.set(newValue, forKey: typedKey) }
    }
    static var sendsAfterPause: Bool { UserDefaults.standard.object(forKey: sendsKey) as? Bool ?? true }
    static var stopsWhenYouSpeak: Bool { UserDefaults.standard.object(forKey: interruptsKey) as? Bool ?? true }

    var id: Self { self }
    var title: String {
        switch self {
        case .off: "Off"
        case .answer: "Answer"
        case .thinking: "Thinking and Answer"
        }
    }
}

/// Said to fill a long silence while an answer is being worked on.
enum HoldingPhrases {
    static let enabledKey = "voice.holding"
    static let delayKey = "voice.holding.delay"
    static let phrasesKey = "voice.holding.phrases"
    static let defaultDelay = 6.0
    static let delays: [Double] = [3, 4, 5, 6, 8, 10, 15, 20, 30]
    static let defaultPhrases = [
        "Hold on a moment.", "This is taking a while.", "Bear with me.", "Just a moment longer.", "Still working on it.",
        "Almost there.", "One moment.", "Thank you for your patience.", "I’m on it.", "Nearly done.",
    ].joined(separator: "\n")

    /// The seconds of quiet before one, and the phrases. Nothing if they are off.
    static var current: (delay: Double, phrases: [String])? {
        let defaults = UserDefaults.standard
        guard defaults.object(forKey: enabledKey) as? Bool ?? true else { return nil }
        let phrases = (defaults.string(forKey: phrasesKey) ?? defaultPhrases)
            .split(whereSeparator: \.isNewline).map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        return phrases.isEmpty ? nil : (max(defaults.object(forKey: delayKey) as? Double ?? defaultDelay, 1), phrases)
    }
}

struct VoiceSettingsView: View {
    @Environment(AppModel.self) private var app
    @AppStorage(ListeningEngine.key) private var listening = ListeningEngine.device
    /// Jobs that no model does on the server.
    @State private var missing: Set<String> = []
    @AppStorage(SpokenReplies.sendsKey) private var sends = true
    @AppStorage(SpokenReplies.key) private var replies = SpokenReplies.answer
    @AppStorage(SpokenReplies.typedKey) private var speaksTyped = false
    @AppStorage(SpokenReplies.interruptsKey) private var interrupts = true
    @AppStorage(VoiceEngine.key) private var engine = VoiceEngine.natural
    @AppStorage(VoiceEngine.voiceKey) private var voice = VoiceEngine.defaultVoice
    @AppStorage(VoiceEngine.speedKey) private var speed = VoiceEngine.defaultSpeed
    @AppStorage(HoldingPhrases.enabledKey) private var holds = true
    @AppStorage(HoldingPhrases.delayKey) private var delay = HoldingPhrases.defaultDelay
    @AppStorage(HoldingPhrases.phrasesKey) private var phrases = HoldingPhrases.defaultPhrases
    private var natural: NaturalVoice { .shared }

    var body: some View {
        Form {
            Section {
                Toggle("Send dictation when I pause", isOn: $sends)
            } footer: { Text("Otherwise, what you say stays in the message box until you send it.") }
            Section {
                Picker("Listening", selection: $listening) { ForEach(ListeningEngine.allCases) { Text($0.title).tag($0) } }
                if listening == .server { warning("transcription", "The server has no transcription model yet.") }
                NavigationLink(Feature.dictionary.title) { DictionaryView().backdrop().navigationTitle(Feature.dictionary.title) }
            } footer: {
                Text(listening == .device ? "What you say is written down on this device, and only the text is sent."
                    : "The microphone’s sound is sent to your server while it listens\(interrupts ? ", also while an answer is read aloud," : "") and its transcription model writes it down.")
            }
            Section {
                Picker("Read aloud", selection: $replies) { ForEach(SpokenReplies.allCases) { Text($0.title).tag($0) } }
                Toggle("Also when I type", isOn: $speaksTyped)
                if replies != .off || speaksTyped { Toggle("Stop when I speak", isOn: $interrupts) }
            } footer: {
                Text(interrupts ? "After you speak, the answer is read to you. Talk over it to interrupt: it stops, listens, and sends what you say."
                    : "After you speak, the answer is read to you. The microphone is off meanwhile, so only a tap stops it.")
            }
            if replies != .off || speaksTyped {
                Section {
                    Picker("Voice", selection: $engine) { ForEach(VoiceEngine.allCases) { Text($0.title).tag($0) } }
                    if engine == .natural {
                        Picker("Speaker", selection: $voice) {
                            ForEach(VoiceEngine.featured, id: \.self) { Text(VoiceEngine.title(forVoice: $0)).tag($0) }
                            ForEach(natural.voices.filter { !VoiceEngine.featured.contains($0) }, id: \.self) {
                                Text(VoiceEngine.title(forVoice: $0)).tag($0)
                            }
                        }
                        status
                    }
                    if engine == .server {
                        warning("speech", "The server has no model for reading aloud yet.")
                    } else {
                        Picker("Speed", selection: $speed) {
                            ForEach(VoiceEngine.speeds, id: \.self) { Text($0.formatted(.number.precision(.fractionLength(0...2))) + "×").tag($0) }
                        }
                    }
                } footer: {
                    Text(engine == .server
                        ? "Answers are read by your server’s speech model. Its speaker and speed are under Voice in Settings. If it fails, the system’s voice is used."
                        : "The natural voice runs on this device. It is downloaded once, about 170 MB, the first time it is needed. Until then, the system’s voice is used.")
                }
                Section {
                    Toggle("Fill long silences", isOn: $holds)
                    if holds {
                        Picker("After", selection: $delay) { ForEach(HoldingPhrases.delays, id: \.self) { Text("\(Int($0)) seconds").tag($0) } }
                        TextArea(prompt: "One phrase on each line", text: $phrases)
                        Button("Reset Phrases") { phrases = HoldingPhrases.defaultPhrases }.disabled(phrases == HoldingPhrases.defaultPhrases)
                    }
                } footer: { Text("Says one of these while the assistant works, so that you know it is still there.") }
            }
        }
        .formStyle(.grouped)
        .task(id: app.revision) {
            guard let page: Page<ModelRole> = try? await app.api.get("/v1/model-roles") else { return }
            missing = Set(page.items.filter { $0.own.isEmpty && $0.shared.isEmpty }.map(\.role))
        }
    }

    @ViewBuilder private func warning(_ role: String, _ text: String) -> some View {
        if missing.contains(role) {
            NavigationLink { ModelsView().backdrop().navigationTitle(Feature.models.title) } label: {
                Label(text, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
        }
    }

    @ViewBuilder private var status: some View {
        switch natural.state {
        case .idle: Button("Download Now") { natural.prepare() }
        case .downloading(let fraction): ProgressView(value: fraction) { Text("Downloading…") }
        case .loading: LabeledContent("Preparing…") { ProgressView().controlSize(.small) }
        case .ready: Label("Ready", systemImage: "checkmark.circle.fill").foregroundStyle(.secondary)
        case .failed(let reason):
            Text(reason).font(.footnote).foregroundStyle(.secondary)
            Button("Try Again") { natural.prepare() }
        }
    }
}
