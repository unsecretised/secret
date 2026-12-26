import SwiftUI

/// What an answer's stream brought, for reading it aloud.
enum SpokenEvent {
    case text(String, thinking: Bool)
    /// The assistant went on to use a tool.
    case stepEnded
    /// It needs an approval or an answer.
    case waiting
    case finished
}

/// Speaking with the assistant: dictates into a chat, reads the answer aloud sentence by
/// sentence, and lets you talk over it. There is one, because there is one microphone.
@Observable final class Voice {
    static let shared = Voice()

    let dictation = Dictation()
    /// The chat that is spoken with.
    private(set) var store: ChatStore?
    /// What you say appears in the message box.
    private(set) var writesToBox = false
    /// Whether dictation is sent once it is written down, if you decided that while speaking.
    @ObservationIgnored private var sendsDictation: Bool?

    @ObservationIgnored private var isReading = false
    @ObservationIgnored private var mode = SpokenReplies.off
    @ObservationIgnored private var answer = ReplyReader()
    @ObservationIgnored private var thinking = ReplyReader()
    /// Sentences that came before the audio was ready; `nil` once it is.
    @ObservationIgnored private var queue: [String]? = []
    @ObservationIgnored private var isOver = false
    @ObservationIgnored private var isPaused = false
    @ObservationIgnored private var saidWaiting = false
    @ObservationIgnored private var lastSaid = Date.now
    @ObservationIgnored private var opening: Task<Void, Never>?
    @ObservationIgnored private var holding: Task<Void, Never>?
    /// A stream that is followed again starts from its beginning.
    @ObservationIgnored private var heard: (run: String, event: Int)?

    private var app: AppModel { .shared }
    private init() {}

    // MARK: Listening

    /// Writes what you say into the chat's message box, and sends it when you pause.
    func dictate(in store: ChatStore) {
        silence()
        self.store = store
        writesToBox = true
        let before = store.text
        let prefix = before.isEmpty || before.last?.isWhitespace == true ? before : before + " "
        let sends = SpokenReplies.sendsAfterPause
        sendsDictation = nil
        Task { await app.refreshWords() }
        Task { [weak self, dictation] in
            await dictation.start(endsOnPause: sends) { store.text = prefix + $0 } onFinish: { text in
                store.text = prefix + text
                guard let self, self.sendsDictation ?? sends else { return }
                Task { if await store.send() { self.read(store) } }
            }
        }
    }

    /// Ends dictation by hand. The server may still be writing down the last words.
    func endDictation(sending: Bool) {
        sendsDictation = sending
        dictation.finish()
    }

    /// Listens without a message box, and sends what you say by itself.
    func listen(in store: ChatStore) {
        silence()
        self.store = store
        writesToBox = false
        Task { await app.refreshWords() }
        if store.isAnswering { Task { await store.stop() } }
        Task { [weak self, dictation] in
            await dictation.start { text in
                guard let self else { return }
                Task { await self.send(text, in: store) }
            }
        }
    }

    /// Stops listening and speaking. What was dictated stays in the message box.
    func silence() {
        detach()
        dictation.cancel()
    }

    /// The chat is no longer on the screen.
    func leave(_ store: ChatStore) {
        guard self.store === store else { return }
        silence()
        self.store = nil
    }

    private func send(_ text: String, in store: ChatStore) async {
        // An answer that was cut off takes a moment to end.
        for _ in 0..<75 where store.isAnswering || store.isSending { try? await Task.sleep(for: .milliseconds(200)) }
        if await store.send(text) {
            read(store)
        } else {
            // Nothing you said should be lost.
            if store.text.isEmpty { store.text = text }
            if store.error == nil { store.error = "The assistant is still busy with the last message." }
        }
    }

    // MARK: Reading aloud

    /// Reads out the answer to the message that was just sent.
    func read(_ store: ChatStore, typed: Bool = false) {
        mode = SpokenReplies.current
        if typed {
            guard SpokenReplies.speaksTyped else { return }
            if mode == .off { mode = .answer }
            // A new message ends the reading of the last answer.
            if dictation.isReplying { silence() }
        }
        guard mode != .off, dictation.phase == .idle, store.isAnswering else { return }
        detach()
        self.store = store
        writesToBox = false
        (answer, thinking) = (ReplyReader(), ReplyReader())
        (isReading, isOver, isPaused, saidWaiting, heard) = (true, false, false, false, nil)
        Task { await app.refreshWords() }
        openAudio()
    }

    /// Called by the chat as its answer comes in.
    func handle(_ event: SpokenEvent, from store: ChatStore, run: String? = nil, id: Int = 0) {
        guard isReading, self.store === store else { return }
        if let run {
            if let heard, heard.run == run, id <= heard.event { return }
            heard = (run, id)
        }
        switch event {
        case .text(let text, thinking: true):
            if mode == .thinking { say(thinking.append(text)) }
        case .text(let text, thinking: false):
            say(thinking.flush() + answer.append(text))
        case .stepEnded:
            say(thinking.flush() + answer.flush())
        case .waiting:
            say(thinking.flush() + answer.flush())
            sayWaiting()
            // Let go of the microphone. When the answer goes on, so does the voice.
            holding?.cancel()
            isPaused = true
            if queue == nil { dictation.replyFinished() }
        case .finished:
            say(thinking.flush() + answer.flush())
            holding?.cancel()
            isOver = true
            if isPaused { detach() } else if queue == nil { endReading() }
        }
    }

    private func endReading() {
        isReading = false
        dictation.replyFinished()
    }

    private func detach() {
        isReading = false
        opening?.cancel()
        holding?.cancel()
        queue = []
    }

    private func openAudio() {
        // Keeps what still waits to be said.
        if queue == nil { queue = [] }
        opening?.cancel()
        opening = Task {
            // It may still be saying why it stopped.
            while dictation.isReplying, !Task.isCancelled { try? await Task.sleep(for: .milliseconds(100)) }
            guard !Task.isCancelled else { return }
            let isReady = await dictation.startReplying(
                onInterrupt: { self.interrupted() },
                onFinish: { text in
                    guard let store = self.store else { return }
                    Task { await self.send(text, in: store) }
                })
            guard !Task.isCancelled else {
                // Nothing will be said, so let go of the microphone.
                if isReady { dictation.cancel() }
                return
            }
            guard isReady else { return detach() }
            let ready = queue ?? []
            queue = nil
            ready.forEach(dictation.speak)
            if isOver { endReading() } else if isPaused { dictation.replyFinished() } else { startHolding() }
        }
    }

    private func say(_ sentences: [String]) {
        guard !sentences.isEmpty else { return }
        lastSaid = .now
        if isPaused {
            (isPaused, saidWaiting) = (false, false)
            openAudio()
        }
        if queue == nil { sentences.forEach(dictation.speak) } else { queue?.append(contentsOf: sentences) }
    }

    private func sayWaiting() {
        guard !saidWaiting else { return }
        say(["I need something from you before I can go on."])
        saidWaiting = true
    }

    private func startHolding() {
        holding?.cancel()
        let settings = HoldingPhrases.current
        lastSaid = .now
        holding = Task { [weak self] in
            var previous: String?
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(500))
                guard let self, !Task.isCancelled, isReading, dictation.isReplying else { return }
                if dictation.speaking {
                    lastSaid = .now
                } else if let chat = store?.id, app.needsYou(in: chat) {
                    sayWaiting()
                } else if let settings, Date.now.timeIntervalSince(lastSaid) >= settings.delay {
                    saidWaiting = false
                    let phrase = settings.phrases.filter { $0 != previous }.randomElement() ?? settings.phrases[0]
                    previous = phrase
                    say([phrase])
                }
            }
        }
    }

    private func interrupted() {
        detach()
        if let store, store.isAnswering { Task { await store.stop() } }
    }
}

/// Shown over the message box while an answer is read aloud, and while you talk over it.
struct SpeakingStatus: View {
    private var voice: Voice { .shared }

    var body: some View {
        Button { voice.silence() } label: {
            HStack(spacing: 8) {
                Image(systemName: "waveform").foregroundStyle(.tint).symbolEffect(.variableColor.iterative, isActive: voice.dictation.speaking)
                Text(voice.dictation.isActive && !voice.dictation.text.isEmpty ? voice.dictation.text
                    : voice.dictation.isReplying && !voice.dictation.hearsYou ? (voice.dictation.speaking ? "Speaking. Tap to stop." : "Waiting for the answer…")
                    : voice.dictation.speaking ? "Speaking. Talk to interrupt." : "Listening…")
                    .lineLimit(1).truncationMode(.head)
                Image(systemName: "xmark.circle.fill")
            }
            .font(.footnote).foregroundStyle(.secondary).contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Stop speaking")
    }
}
