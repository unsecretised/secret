import AVFoundation
import Speech
import os

/// Live speech for voice chats.
///
/// - Dictation: streams the microphone into the speech recognizer, publishes the running
///   transcript and the input level, and ends by itself once the speaker goes quiet.
/// - Replying: speaks the assistant's answer while still listening. Words the microphone picks up
///   that the assistant itself is saying are ignored (see `ReplySpeaker` for the voices); as soon as the owner says something else, it
///   stops speaking, calls `onInterrupt`, and goes back to dictating what they're saying.
@Observable
final class Dictation {
    enum Phase { case idle, starting, listening, replying }

    private(set) var phase: Phase = .idle
    private(set) var text = ""
    /// The microphone level, 0…1, smoothed for driving animations.
    private(set) var level: Double = 0
    /// Whether the assistant's voice is playing right now (while replying).
    private(set) var speaking = false
    var error: String?

    /// Dictating: the dictation panel is up.
    var isActive: Bool { phase == .starting || phase == .listening }
    var isReplying: Bool { phase == .replying }

    /// How long a pause after speech ends dictation.
    private let pauseAfterSpeech: Duration = .seconds(1.6)
    /// How long to wait for the first word before giving up.
    private let waitForSpeech: Duration = .seconds(8)
    /// Words of your own it takes to cut the assistant off while it's talking (fewer when the
    /// echo is being cancelled); any word will do while it's quiet.
    private var wordsToInterrupt: Int { echoCancelled ? 2 : 3 }
    /// Whether the assistant's own voice is being taken out of the mic signal.
    private var echoCancelled = false

    private static let log = Logger(subsystem: "com.umangsurana.secret", category: "voice")

    private var engine = AVAudioEngine()
    private let speaker = ReplySpeaker()
    private let feed = RequestFeed()
    private var recognizer: SFSpeechRecognizer?
    private var task: SFSpeechRecognitionTask?
    private var timer: Task<Void, Never>?
    private var configObserver: NSObjectProtocol?
    private var onText: ((String) -> Void)?
    private var onFinish: ((String) -> Void)?
    /// Otherwise it listens until told to stop.
    private var endsOnPause = true
    private var onInterrupt: (() -> Void)?
    /// Bumped on every start so callbacks from an earlier session are ignored.
    private var session = 0
    /// Bumped per recognition task, which is restarted while the assistant speaks.
    private var recognition = 0
    private var recognitionStarted = Date.distantPast
    /// Everything the assistant has said this reply, to tell its echo from the owner's voice.
    private var spokenWords: Set<String> = []
    /// Leading words of the transcript that were the assistant's echo, left out after cutting in.
    private var echoWords = 0

    init() {
        speaker.onBusyChange = { [weak self] busy in self?.speaking = busy }
        // Everything has been said: the reply is over.
        speaker.onIdle = { [weak self] in
            guard let self, self.phase == .replying else { return }
            self.stop()
        }
    }

    // MARK: Dictating

    /// Starts listening. `onText` gets the words so far as they change. `onFinish` gets
    /// them all when the speaker pauses or `finish()` is called; it isn't called if nothing
    /// was said or on `cancel()`.
    func start(endsOnPause: Bool = true, onText: ((String) -> Void)? = nil, onFinish: @escaping (String) -> Void) async {
        guard phase == .idle else { return }
        self.endsOnPause = endsOnPause
        self.onText = onText
        self.onFinish = onFinish
        // A reply will likely be read out: get the natural voice loading meanwhile.
        if SpokenReplies.current != .off, VoiceEngine.current == .natural { NaturalVoice.shared.prepare() }
        guard await open(replying: false) else { return }
        phase = .listening
        arm(after: waitForSpeech)
    }

    /// Stops listening and hands over what was said.
    func finish() {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let onFinish = onFinish
        stop()
        if !text.isEmpty { onFinish?(text) }
    }

    /// Stops listening (and speaking) and throws the transcript away.
    func cancel() { stop() }

    // MARK: Replying

    /// Gets ready to speak a reply with `speak(_:)`, listening for the owner to cut in.
    /// When they do, speech stops, `onInterrupt` is called, and what they say goes to
    /// `onFinish` as with dictation. Returns false if the audio couldn't start.
    func startReplying(onInterrupt: @escaping () -> Void, onFinish: @escaping (String) -> Void) async -> Bool {
        guard phase == .idle else { return false }
        endsOnPause = true
        onText = nil
        self.onInterrupt = onInterrupt
        self.onFinish = onFinish
        guard await open(replying: true) else { return false }
        phase = .replying
        speaker.begin()
        return true
    }

    /// Says `text` after whatever is already queued.
    func speak(_ text: String) {
        guard phase == .replying else {
            Self.log.debug("Dropped speech outside a reply")
            return
        }
        spokenWords.formUnion(Self.words(text))
        spokenWords.formUnion(Self.words(ReplySpeaker.spokenForm(text)))
        Self.log.debug("Speaking \(text.count) characters")
        speaker.say(text)
    }

    /// Nothing more will be said: wrap up once the voice falls quiet.
    func replyFinished() {
        guard phase == .replying else { return }
        speaker.finish()
    }

    /// While replying: is this the owner talking, rather than the assistant's own voice coming back?
    private func interruption(in transcript: String) -> Int? {
        let words = transcript.split(whereSeparator: \.isWhitespace).map { Self.normalized($0) }
        let own = words.enumerated().filter { !$0.element.isEmpty && !isEcho($0.element) }
        guard own.count >= (speaking ? wordsToInterrupt : 1), let first = own.first else { return nil }
        return first.offset
    }

    /// Whether a heard word is one the assistant said, allowing for the recognizer hearing it a
    /// little differently ("meetings" for "meeting", "there" for "their").
    private func isEcho(_ word: String) -> Bool {
        if spokenWords.contains(word) { return true }
        guard word.count >= 3 else { return false }
        return spokenWords.contains { spoken in
            abs(spoken.count - word.count) <= 2
                && (spoken.hasPrefix(word.prefix(4)) || Self.distance(spoken, word) <= 1)
        }
    }

    private func interrupt(with transcript: String, from word: Int) {
        Self.log.debug("Interrupted")
        silence()
        phase = .listening
        echoWords = word
        show(transcript)
        arm(after: pauseAfterSpeech)
        onInterrupt?()
        onInterrupt = nil
    }

    /// Cuts the assistant off mid-word.
    private func silence() {
        speaker.stop()
        speaking = false
    }

    // MARK: Audio

    private func open(replying: Bool) async -> Bool {
        phase = .starting
        text = ""
        level = 0
        error = nil
        spokenWords = []
        echoWords = 0
        session += 1
        let session = session

        guard await Self.authorize() else {
            fail("Secret needs microphone and speech recognition access to listen. You can allow it in Settings.")
            return false
        }
        // Cancelled while the permission prompts were up.
        guard phase == .starting, session == self.session else { return false }
        // What you say stays on this device.
        guard let recognizer = SFSpeechRecognizer(), recognizer.isAvailable, recognizer.supportsOnDeviceRecognition else {
            fail("Dictation on this device is not available for your language.")
            return false
        }
        self.recognizer = recognizer

        do {
            // While the assistant speaks, the mic's echo of it has to be cancelled. Recent iPhones
            // do that for anything the speaker plays, at media volume; elsewhere voice
            // processing does it for audio played through this same engine.
            var voiceProcessing = false
            echoCancelled = false
            #if os(iOS)
            let audio = AVAudioSession.sharedInstance()
            if replying {
                // Whether the system can cancel the echo is only known once the session
                // plays and records; asked earlier (still set up for dictation) it says no.
                try audio.setCategory(.playAndRecord, mode: .default, options: [.defaultToSpeaker, .allowBluetoothA2DP, .duckOthers])
                if audio.isEchoCancelledInputAvailable {
                    try audio.setPrefersEchoCancelledInput(true)
                } else {
                    try audio.setCategory(.playAndRecord, mode: .voiceChat, options: [.defaultToSpeaker, .allowBluetoothHFP])
                    voiceProcessing = true
                }
            } else {
                try audio.setCategory(.record, mode: .measurement, options: .duckOthers)
            }
            try audio.setActive(true, options: .notifyOthersOnDeactivation)
            if replying, audio.isEchoCancelledInputEnabled { echoCancelled = true }
            #else
            voiceProcessing = replying
            #endif

            // A fresh engine each time: voice processing doesn't switch off cleanly.
            engine = AVAudioEngine()
            let input = engine.inputNode
            if voiceProcessing {
                do {
                    try input.setVoiceProcessingEnabled(true)
                    // Don't turn down everything else that's playing.
                    input.voiceProcessingOtherAudioDuckingConfiguration = .init(enableAdvancedDucking: false, duckingLevel: .min)
                    echoCancelled = true
                } catch {
                    Self.log.error("No voice processing: \(error.localizedDescription)")
                }
            }
            if replying { speaker.attach(to: engine) }
            if voiceProcessing, input.isVoiceProcessingEnabled {
                // Voice processing won't start unless what's played runs at the mic's
                // sample rate; left to itself the mixer can pick the output device's.
                let output = engine.outputNode.inputFormat(forBus: 0)
                if let format = AVAudioFormat(standardFormatWithSampleRate: input.outputFormat(forBus: 0).sampleRate,
                                              channels: max(output.channelCount, 1)) {
                    engine.connect(engine.mainMixerNode, to: engine.outputNode, format: format)
                }
            }
            Self.log.debug("Listening, echo cancelled: \(self.echoCancelled)")
            installTap(session: session)
            engine.prepare()
            try engine.start()
            observeReconfiguration(session: session)
            startRecognition()
            return true
        } catch {
            Self.log.error("Couldn't start audio: \(error.localizedDescription)")
            fail("Couldn't start listening: \(error.localizedDescription)")
            return false
        }
    }

    private func installTap(session: Int) {
        let input = engine.inputNode
        input.removeTap(onBus: 0)
        input.installTap(onBus: 0, bufferSize: 1024, format: input.outputFormat(forBus: 0),
                         block: Self.tap(feed: feed) { [weak self] level in
                             guard let self, session == self.session else { return }
                             // Rise quickly, fall slowly.
                             self.level = level > self.level ? level : self.level * 0.85 + level * 0.15
                         })
    }

    /// iOS stops the engine whenever it reconfigures the audio hardware (voice processing
    /// settling in, a route change, a call). Start it again, or the mic goes deaf and the
    /// natural voice plays into nothing.
    private func observeReconfiguration(session: Int) {
        if let configObserver { NotificationCenter.default.removeObserver(configObserver) }
        configObserver = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.restartEngine(session: session) }
        }
    }

    private func restartEngine(session: Int) {
        guard session == self.session, phase != .idle, !engine.isRunning else { return }
        Self.log.debug("Audio reconfigured; restarting the engine")
        // The input format may have changed with the hardware.
        installTap(session: session)
        engine.prepare()
        do {
            try engine.start()
            speaker.resume()
        } catch {
            Self.log.error("Couldn't restart audio: \(error.localizedDescription)")
            fail("Lost the microphone: \(error.localizedDescription)")
        }
    }

    private func startRecognition() {
        guard let recognizer else { return }
        task?.cancel()
        let request = SFSpeechAudioBufferRecognitionRequest()
        request.shouldReportPartialResults = true
        request.addsPunctuation = true
        request.requiresOnDeviceRecognition = true
        feed.request = request
        recognition += 1
        recognitionStarted = Date()
        let session = session, recognition = recognition
        task = recognizer.recognitionTask(with: request, resultHandler: Self.results { [weak self] text, isFinal, failed in
            guard let self, session == self.session, recognition == self.recognition else { return }
            self.recognized(text, isFinal: isFinal, failed: failed)
        })
    }

    private func recognized(_ transcript: String?, isFinal: Bool, failed: Bool) {
        switch phase {
        case .listening:
            if let transcript { show(transcript) }
            if isFinal || failed { finish() }
        case .replying:
            if let transcript, let word = interruption(in: transcript) {
                interrupt(with: transcript, from: word)
            } else if isFinal || failed {
                // The recognizer stops now and then; start afresh so the echo heard so far
                // is forgotten, unless it's failing straight away.
                if Date().timeIntervalSince(recognitionStarted) > 2 { startRecognition() }
            }
        case .idle, .starting:
            break
        }
    }

    /// Shows the transcript, minus the assistant's echo from before you cut in.
    private func show(_ transcript: String) {
        let shown = transcript.split(whereSeparator: \.isWhitespace).dropFirst(echoWords).joined(separator: " ")
        guard shown != text else { return }
        text = shown
        onText?(shown)
        arm(after: pauseAfterSpeech)
    }

    private func arm(after delay: Duration) {
        timer?.cancel()
        guard endsOnPause else { return }
        timer = Task { [weak self] in
            try? await Task.sleep(for: delay)
            guard !Task.isCancelled else { return }
            self?.finish()
        }
    }

    private func fail(_ message: String) {
        stop()
        error = message
    }

    private func stop() {
        guard phase != .idle else { return }
        session += 1
        phase = .idle
        timer?.cancel()
        timer = nil
        onText = nil
        onFinish = nil
        onInterrupt = nil
        silence()
        if let configObserver { NotificationCenter.default.removeObserver(configObserver) }
        configObserver = nil
        if engine.isRunning { engine.stop() }
        engine.inputNode.removeTap(onBus: 0)
        speaker.detach()
        // Let go of the microphone entirely: an engine left with voice processing on
        // keeps the input to itself, so dictation elsewhere in the app hears nothing.
        if engine.inputNode.isVoiceProcessingEnabled {
            try? engine.inputNode.setVoiceProcessingEnabled(false)
        }
        engine = AVAudioEngine()
        feed.request?.endAudio()
        feed.request = nil
        task?.cancel()
        task = nil
        level = 0
        #if os(iOS)
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
        #endif
    }

    // MARK: - Words

    nonisolated private static func words(_ text: String) -> [String] {
        text.split(whereSeparator: { $0.isWhitespace || $0 == "-" }).map(normalized).filter { !$0.isEmpty }
    }

    nonisolated private static func normalized(_ word: Substring) -> String {
        word.lowercased().filter { $0.isLetter || $0.isNumber }
    }

    /// Edit distance between two short words.
    private static func distance(_ a: String, _ b: String) -> Int {
        let a = Array(a), b = Array(b)
        var row = Array(0...b.count)
        for i in 1...max(a.count, 1) where !a.isEmpty {
            var previous = row[0]
            row[0] = i
            for j in 1...max(b.count, 1) where !b.isEmpty {
                let current = row[j]
                row[j] = min(row[j] + 1, row[j - 1] + 1, previous + (a[i - 1] == b[j - 1] ? 0 : 1))
                previous = current
            }
        }
        return row[b.count]
    }

    // MARK: - Callbacks
    // These run on the audio and recognizer threads, so they're built outside
    // the main actor and hop back to it to touch state.

    /// The recognition request the microphone tap feeds; swapped when recognition restarts.
    nonisolated private final class RequestFeed: @unchecked Sendable {
        private let lock = NSLock()
        private var _request: SFSpeechAudioBufferRecognitionRequest?
        var request: SFSpeechAudioBufferRecognitionRequest? {
            get { lock.withLock { _request } }
            set { lock.withLock { _request = newValue } }
        }
    }

    nonisolated private static func tap(
        feed: RequestFeed,
        onLevel: @escaping @MainActor (Double) -> Void
    ) -> AVAudioNodeTapBlock {
        { buffer, _ in
            feed.request?.append(buffer)
            let level = rms(buffer)
            Task { @MainActor in onLevel(level) }
        }
    }

    nonisolated private static func results(
        _ handle: @escaping @MainActor (String?, Bool, Bool) -> Void
    ) -> (SFSpeechRecognitionResult?, Error?) -> Void {
        { result, error in
            let text = result?.bestTranscription.formattedString
            let isFinal = result?.isFinal ?? false
            let failed = error != nil
            Task { @MainActor in handle(text, isFinal, failed) }
        }
    }

    /// The buffer's loudness mapped from roughly -50…-10 dBFS onto 0…1.
    nonisolated private static func rms(_ buffer: AVAudioPCMBuffer) -> Double {
        guard let samples = buffer.floatChannelData?[0], buffer.frameLength > 0 else { return 0 }
        let n = Int(buffer.frameLength)
        var sum: Float = 0
        for i in 0..<n { sum += samples[i] * samples[i] }
        let db = 20 * log10(max(sqrt(sum / Float(n)), 1e-7))
        return Double(min(max((db + 50) / 40, 0), 1))
    }

    nonisolated private static func authorize() async -> Bool {
        let speech = await withCheckedContinuation { continuation in
            SFSpeechRecognizer.requestAuthorization { continuation.resume(returning: $0 == .authorized) }
        }
        guard speech else { return false }
        return await AVAudioApplication.requestRecordPermission()
    }
}
