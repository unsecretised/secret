import AVFoundation
import FluidAudio
import os

/// Which voice reads replies aloud.
enum VoiceEngine: String, CaseIterable, Identifiable {
    /// Phonon 31m: a small neural voice that runs on device.
    case natural
    /// The best Apple voice installed.
    case system
    /// The server's model with the `speech` role.
    case server

    static let key = "voiceEngine"
    static let voiceKey = "naturalVoice"
    static let defaultVoice = "en_gb_Toby"
    static let speedKey = "voiceSpeed"
    static let defaultSpeed = 1.1
    static let speeds: [Double] = [1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.75]

    /// How fast replies are read, 1 being the voice's own pace.
    static var speed: Double {
        let stored = UserDefaults.standard.double(forKey: speedKey)
        return stored > 0 ? stored : defaultSpeed
    }

    static var current: VoiceEngine {
        UserDefaults.standard.string(forKey: key).flatMap(VoiceEngine.init) ?? .natural
    }

    static var currentVoice: String {
        UserDefaults.standard.string(forKey: voiceKey) ?? defaultVoice
    }

    var id: Self { self }

    var title: String {
        switch self {
        case .natural: "Natural"
        case .system: "System"
        case .server: "Server"
        }
    }

    /// Voices worth putting first in the picker.
    static let featured = ["en_gb_Toby", "en_us_Zoey", "en_us_Easton", "en_us_Juniper", "en_us_Miles", "en_gb_Maeve", "en_gb_Hugh", "default"]

    /// "en_us_Zoey" → "Zoey (US)".
    static func title(forVoice id: String) -> String {
        if id == "default" { return "Default" }
        for (prefix, region) in [("en_us_", "US"), ("en_gb_", "UK")] where id.hasPrefix(prefix) {
            return "\(id.dropFirst(prefix.count)) (\(region))"
        }
        if id.hasPrefix("characters_") { return String(id.dropFirst("characters_".count)) }
        return id
    }
}

/// The on-device neural voice (Gradium's Phonon 31m through FluidAudio). The model,
/// about 170 MB, downloads on first use and compiles for the Neural Engine once;
/// until it's ready, replies use the system voice.
@Observable
final class NaturalVoice {
    static let shared = NaturalVoice()

    enum State: Equatable {
        case idle
        case downloading(Double)
        case loading
        case ready
        case failed(String)
    }

    private(set) var state = State.idle
    private(set) var voices: [String] = []

    @ObservationIgnored private var manager: PocketTtsSmallManager?
    @ObservationIgnored private var preparing: Task<Void, Never>?
    private static let log = Logger(subsystem: "com.umangsurana.secret", category: "voice")

    private static let usedKey = "naturalVoiceUsed"

    private init() {}

    /// The loaded model, or `nil` while it isn't ready.
    var ready: PocketTtsSmallManager? { state == .ready ? manager : nil }

    /// The model once it's ready, waiting up to `timeout` while it downloads or loads.
    /// `nil` if it failed, isn't being prepared, or took too long.
    func waitUntilReady(timeout: Duration) async -> PocketTtsSmallManager? {
        let deadline = ContinuousClock.now + timeout
        while ContinuousClock.now < deadline {
            switch state {
            case .ready: return manager
            case .idle, .failed: return nil
            case .downloading, .loading: try? await Task.sleep(for: .milliseconds(100))
            }
        }
        return ready
    }

    /// Loads the model ahead of time if replies will use it, so the first answer after
    /// launch doesn't fall back to the system voice.
    func prepareIfUsed() {
        // The first download waits until you speak to the assistant.
        guard UserDefaults.standard.bool(forKey: Self.usedKey) else { return }
        if SpokenReplies.current != .off, VoiceEngine.current == .natural { prepare() }
    }

    /// Downloads and loads the model if that hasn't happened yet.
    func prepare() {
        switch state {
        case .idle, .failed: break
        case .downloading, .loading, .ready: return
        }
        state = .downloading(0)
        preparing = Task { [weak self] in
            guard let self else { return }
            let manager = PocketTtsSmallManager(model: .phonon31m)
            do {
                try await manager.initialize(progressHandler: Self.progress { fraction in
                    guard case .downloading = self.state else { return }
                    self.state = fraction >= 1 ? .loading : .downloading(fraction)
                })
                let voices = (try? await manager.availableVoices()) ?? []
                self.manager = manager
                self.voices = voices.filter { $0.hasPrefix("en_") || $0.hasPrefix("characters_") || $0 == "default" }
                state = .ready
                UserDefaults.standard.set(true, forKey: Self.usedKey)
                Self.log.debug("Natural voice ready with \(voices.count) voices")
            } catch {
                Self.log.error("Natural voice failed: \(error.localizedDescription)")
                state = .failed(error.localizedDescription)
            }
        }
    }

    nonisolated private static func progress(_ update: @escaping @MainActor (Double) -> Void) -> ProgressHandler {
        { progress in
            let fraction = progress.fractionCompleted
            Task { @MainActor in update(fraction) }
        }
    }
}

private struct NaturalVoiceUnavailable: LocalizedError {
    var errorDescription: String? { "The natural voice isn't ready" }
}

/// Plays one reply: through the natural voice when it's ready or the server's, otherwise the
/// best Apple voice. Text arrives a sentence at a time; `onIdle` fires once everything handed over
/// after `finish()` has been heard.
final class ReplySpeaker {
    /// Whether anything is playing or still being generated.
    private(set) var busy = false {
        didSet { if busy != oldValue { onBusyChange?(busy) } }
    }
    var onBusyChange: ((Bool) -> Void)?
    var onIdle: (() -> Void)?

    private static let log = Logger(subsystem: "com.umangsurana.secret", category: "voice")

    // System voice.
    private let synthesizer = AVSpeechSynthesizer()
    private let systemEvents = SystemVoiceEvents()
    private var utterances: Set<ObjectIdentifier> = []

    // Natural voice. It plays through the microphone's engine, so the echo canceller
    // there knows what to take back out of what the mic hears.
    private weak var engine: AVAudioEngine?
    private let player = AVAudioPlayerNode()
    /// Speeds the voice up without raising its pitch.
    private let tempo = AVAudioUnitTimePitch()
    private let format = AVAudioFormat(standardFormatWithSampleRate: 24_000, channels: 1)!
    private var session: PocketTtsSmallSession?
    /// Text that arrived while the session was opening, or that the server has not said yet.
    private var pending: [String] = []
    /// Plays through `player`, be it the natural voice or the server's.
    private var natural = false
    private var fromServer = false
    private var fetching: Task<Void, Never>?
    private var opening = false
    private var generating = false
    private var scheduled = 0
    private var played = 0

    private var finished = false
    /// Bumped per reply, so callbacks from a cut-off one are ignored.
    private var generation = 0

    init() {
        synthesizer.delegate = systemEvents
        systemEvents.onDone = { [weak self] id in
            guard let self, self.utterances.remove(id) != nil else { return }
            self.update()
        }
    }

    /// Plays the natural voice through `engine`. Call before the engine starts.
    func attach(to engine: AVAudioEngine) {
        detach()
        engine.attach(player)
        engine.attach(tempo)
        tempo.rate = Float(VoiceEngine.speed)
        engine.connect(player, to: tempo, format: format)
        engine.connect(tempo, to: engine.mainMixerNode, format: format)
        self.engine = engine
    }

    func detach() {
        stop()
        if let engine, player.engine === engine { engine.detach(player) }
        if let engine, tempo.engine === engine { engine.detach(tempo) }
        engine = nil
    }

    /// The assistant's words as the natural voice will actually say them (numbers, symbols and
    /// so on written out), for telling its echo apart.
    static func spokenForm(_ text: String) -> String {
        VoiceEngine.current == .system ? text : PhononTextNormalizer.normalize(text)
    }

    /// Starts a new reply, cutting off any previous one.
    func begin() {
        stop()
        finished = false
        // The server's voice has its pace from the server's settings.
        tempo.rate = VoiceEngine.current == .server ? 1 : Float(VoiceEngine.speed)
        if VoiceEngine.current == .server, let engine {
            natural = true
            fromServer = true
            if engine.isRunning { player.play() }
            return
        }
        // The engine may be mid-restart (see `resume()`); it only has to exist.
        guard VoiceEngine.current == .natural, engine != nil else { return }
        let voice = NaturalVoice.shared
        voice.prepare()
        // Still loading (just after launch): wait for it rather than reading the reply in
        // the system voice. Text that arrives meanwhile is held until it's ready.
        if case .failed = voice.state { return }
        natural = true
        opening = true
        generating = true
        // Not busy yet: nothing is said until text arrives (`say` marks it busy then).
        // Being busy while the reply is still being thought up would hide that silence.
        let generation = generation
        Task {
            do {
                guard let manager = await voice.waitUntilReady(timeout: .seconds(20)) else {
                    throw NaturalVoiceUnavailable()
                }
                guard generation == self.generation else { return }
                // Playing on a stopped engine raises; `resume()` starts it once it's back.
                if engine?.isRunning == true { player.play() }
                let session = try await manager.makeSession(voice: VoiceEngine.currentVoice)
                guard generation == self.generation else {
                    await session.cancel()
                    return
                }
                self.session = session
                opening = false
                pending.forEach(session.enqueue)
                pending = []
                if finished { session.finish() }
                consume(session, generation: generation)
            } catch {
                guard generation == self.generation else { return }
                Self.log.error("Natural voice session failed: \(error.localizedDescription)")
                // Fall back to the system voice for this reply.
                natural = false
                opening = false
                generating = false
                let texts = pending
                pending = []
                texts.forEach(say)
                update()
            }
        }
    }

    func say(_ text: String) {
        if fromServer {
            pending.append(text)
            fetchNext()
        } else if natural {
            if opening { pending.append(text) } else { session?.enqueue(text) }
        } else {
            let utterance = AVSpeechUtterance(string: text)
            utterance.voice = Self.systemVoice
            // The system voice's own scale isn't linear; this lands close to the same pace.
            let rate = AVSpeechUtteranceDefaultSpeechRate * Float(pow(VoiceEngine.speed, 0.8))
            utterance.rate = min(max(rate, AVSpeechUtteranceMinimumSpeechRate), AVSpeechUtteranceMaximumSpeechRate)
            utterances.insert(ObjectIdentifier(utterance))
            synthesizer.speak(utterance)
        }
        busy = true
    }

    /// Has the server say what is next in line, while the last sentence still plays.
    private func fetchNext() {
        guard fromServer, !generating, let text = pending.first else { return }
        generating = true
        let generation = generation
        fetching = Task {
            do {
                for try await samples in AppModel.shared.api.speech(text) {
                    guard generation == self.generation else { return }
                    schedule(samples, generation: generation)
                }
                guard generation == self.generation else { return }
                pending.removeFirst()
                generating = false
                if pending.isEmpty { update() } else { fetchNext() }
            } catch {
                guard generation == self.generation else { return }
                Self.log.error("The server's voice failed: \(error.localizedDescription)")
                // Let what came so far be heard, then go on in the system voice.
                while played < scheduled {
                    try? await Task.sleep(for: .milliseconds(50))
                    guard generation == self.generation else { return }
                }
                (natural, fromServer, generating) = (false, false, false)
                let words = AppModel.shared.words
                let texts = pending
                pending = []
                texts.forEach { say(words.asSaid($0)) }
                update()
            }
        }
    }

    /// The engine was restarted after iOS stopped it: carry on playing what's queued.
    func resume() {
        guard natural, engine?.isRunning == true, !player.isPlaying else { return }
        player.play()
    }

    /// No more text is coming.
    func finish() {
        finished = true
        if natural, !opening { session?.finish() }
        update()
    }

    /// Cuts off whatever is playing.
    func stop() {
        generation += 1
        if let session { Task { await session.cancel() } }
        session = nil
        fetching?.cancel()
        fetching = nil
        pending = []
        natural = false
        fromServer = false
        opening = false
        generating = false
        scheduled = 0
        played = 0
        if player.isPlaying { player.stop() }
        utterances = []
        synthesizer.stopSpeaking(at: .immediate)
        busy = false
    }

    private func consume(_ session: PocketTtsSmallSession, generation: Int) {
        Task {
            do {
                for try await frame in session.frames {
                    guard generation == self.generation else { return }
                    schedule(frame.samples, generation: generation)
                }
            } catch {
                Self.log.error("Natural voice stopped: \(error.localizedDescription)")
            }
            guard generation == self.generation else { return }
            generating = false
            update()
        }
    }

    private func schedule(_ samples: [Float], generation: Int) {
        guard !samples.isEmpty,
              let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(samples.count)),
              let channel = buffer.floatChannelData?[0] else { return }
        buffer.frameLength = AVAudioFrameCount(samples.count)
        samples.withUnsafeBufferPointer { channel.update(from: $0.baseAddress!, count: samples.count) }
        scheduled += 1
        player.scheduleBuffer(buffer, at: nil, options: [], completionCallbackType: .dataPlayedBack,
                              completionHandler: Self.played { [weak self] in
                                  guard let self, generation == self.generation else { return }
                                  self.played += 1
                                  self.update()
                              })
    }

    private func update() {
        let quiet = natural ? (!opening && !generating && played >= scheduled) : utterances.isEmpty
        // Between sentences the generator may simply be waiting for more text.
        let waitingForText = natural && !finished && played >= scheduled && !(fromServer && generating)
        busy = !quiet && !waitingForText
        if quiet, finished { onIdle?() }
    }

    nonisolated private static func played(_ handler: @escaping @MainActor () -> Void) -> @Sendable (AVAudioPlayerNodeCompletionCallbackType) -> Void {
        { _ in DispatchQueue.main.async { MainActor.assumeIsolated(handler) } }
    }

    /// The best installed Apple voice for the current language: premium, then enhanced.
    private static var systemVoice: AVSpeechSynthesisVoice? {
        let language = AVSpeechSynthesisVoice.currentLanguageCode()
        let candidates = AVSpeechSynthesisVoice.speechVoices().filter { $0.language == language }
        return candidates.max { $0.quality.rawValue < $1.quality.rawValue }
            ?? AVSpeechSynthesisVoice(language: language)
    }

    private final class SystemVoiceEvents: NSObject, AVSpeechSynthesizerDelegate, @unchecked Sendable {
        var onDone: ((ObjectIdentifier) -> Void)?

        nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance) {
            done(utterance)
        }

        nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance) {
            done(utterance)
        }

        nonisolated private func done(_ utterance: AVSpeechUtterance) {
            let id = ObjectIdentifier(utterance)
            DispatchQueue.main.async { MainActor.assumeIsolated { self.onDone?(id) } }
        }
    }
}
