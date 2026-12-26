import AVFoundation

/// What writes down your words.
enum ListeningEngine: String, CaseIterable, Identifiable {
    /// Apple's recognizer. What you say stays on this device.
    case device
    /// The server's model with the `transcription` role.
    case server

    static let key = "voice.listening"
    static var current: ListeningEngine { UserDefaults.standard.string(forKey: key).flatMap(ListeningEngine.init) ?? .device }

    var id: Self { self }
    var title: String {
        switch self {
        case .device: "On This Device"
        case .server: "Server"
        }
    }
}

/// Sends the microphone's sound to the server, which writes it down while you speak.
nonisolated final class ServerTranscriber: @unchecked Sendable {
    enum Event: Sendable {
        /// What is being said. Each replaces the last one.
        case partial(String)
        /// What was said up to a pause. The next `partial` starts after it.
        case final(String)
        /// Everything was written down, after `end()`.
        case done
        case failed(String)
    }

    private let task: URLSessionWebSocketTask
    private let lock = NSLock()
    private var converter: AVAudioConverter?
    private var hasEnded = false

    private static let format = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: true)!

    init(api: API, onEvent: @escaping @MainActor (Event) -> Void) {
        var request = api.request("GET", "/v1/voice/transcribe")
        if let url = request.url, var parts = URLComponents(url: url, resolvingAgainstBaseURL: false) {
            parts.scheme = parts.scheme == "http" ? "ws" : "wss"
            request.url = parts.url
        }
        // Nothing comes back for as long as nobody speaks.
        request.timeoutInterval = 3600
        task = URLSession.shared.webSocketTask(with: request)
        task.resume()
        Task.detached { [task] in await Self.receive(task, onEvent) }
    }

    /// Called on the audio thread.
    func append(_ buffer: AVAudioPCMBuffer) {
        lock.withLock {
            guard !hasEnded, let sound = samples(buffer) else { return }
            // Waits in line until the connection is open.
            task.send(.data(sound)) { _ in }
        }
    }

    /// Nothing more will be said.
    func end() {
        lock.withLock {
            guard !hasEnded else { return }
            hasEnded = true
            task.send(.string(#"{"type":"end"}"#)) { _ in }
        }
    }

    func cancel() {
        lock.withLock { hasEnded = true }
        task.cancel(with: .goingAway, reason: nil)
    }

    private static func receive(_ task: URLSessionWebSocketTask, _ onEvent: @escaping @MainActor (Event) -> Void) async {
        do {
            while true {
                guard case .string(let text) = try await task.receive(), let message = JSON.parse(text) else { continue }
                let said = message["text"]?.string ?? ""
                switch message["type"]?.string {
                case "partial": await onEvent(.partial(said))
                case "final": await onEvent(.final(said))
                case "done":
                    await onEvent(.done)
                    return task.cancel(with: .normalClosure, reason: nil)
                case "error":
                    let reason = message["message"]?.string ?? "It gave no reason."
                    await onEvent(.failed("The server could not write that down: \(reason)"))
                    return task.cancel(with: .normalClosure, reason: nil)
                default: break
                }
            }
        } catch {
            let message = switch (task.response as? HTTPURLResponse)?.statusCode {
            case 409: "The server has no transcription model. Choose one under Models, or listen on this device."
            case 404: "This server cannot listen yet. Update it, or listen on this device."
            case 401: "The server did not accept your session."
            default: "Lost the connection to the server: \(error.localizedDescription)"
            }
            await onEvent(.failed(message))
        }
    }

    /// The first channel, as 16-bit samples, 16,000 a second. With voice processing a
    /// microphone can have several channels, which a converter cannot mix by itself.
    private func samples(_ buffer: AVAudioPCMBuffer) -> Data? {
        guard buffer.frameLength > 0, let source = buffer.floatChannelData?[0],
              let format = AVAudioFormat(standardFormatWithSampleRate: buffer.format.sampleRate, channels: 1),
              let mono = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: buffer.frameLength),
              let target = mono.floatChannelData?[0] else { return nil }
        for i in 0..<Int(buffer.frameLength) { target[i] = source[i * buffer.stride] }
        mono.frameLength = buffer.frameLength

        // Kept between buffers, or there is a click at every seam.
        if converter?.inputFormat != format { converter = AVAudioConverter(from: format, to: Self.format) }
        let capacity = AVAudioFrameCount(Double(buffer.frameLength) * Self.format.sampleRate / format.sampleRate) + 64
        guard let converter, let result = AVAudioPCMBuffer(pcmFormat: Self.format, frameCapacity: capacity) else { return nil }
        nonisolated(unsafe) var next: AVAudioPCMBuffer? = mono
        converter.convert(to: result, error: nil) { _, status in
            defer { next = nil }
            status.pointee = next == nil ? .noDataNow : .haveData
            return next
        }
        guard result.frameLength > 0, let samples = result.int16ChannelData?[0] else { return nil }
        // Apple's processors are little-endian, as the server expects.
        return Data(bytes: samples, count: Int(result.frameLength) * 2)
    }
}

nonisolated extension API {
    /// Text read aloud by the server, as it is made: one channel, 24,000 samples a second.
    func speech(_ text: String) -> AsyncThrowingStream<[Float], Error> {
        AsyncThrowingStream { continuation in
            let task = Task.detached {
                do {
                    var request = request("POST", "/v1/voice/speak", ["format": "pcm"])
                    request.httpBody = try JSONEncoder().encode(["text": .string(text)] as JSON)
                    request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                    let (bytes, response) = try await URLSession.shared.bytes(for: request)
                    if (response as? HTTPURLResponse)?.statusCode != 200 {
                        var body = Data()
                        for try await byte in bytes.prefix(65536) { body.append(byte) }
                        try check(response, body)
                    }
                    var samples: [Float] = []
                    var low: UInt8?
                    for try await byte in bytes {
                        guard let first = low else {
                            low = byte
                            continue
                        }
                        low = nil
                        samples.append(Float(Int16(bitPattern: UInt16(first) | UInt16(byte) << 8)) / 32768)
                        // A tenth of a second.
                        if samples.count == 2400 {
                            continuation.yield(samples)
                            samples.removeAll(keepingCapacity: true)
                        }
                    }
                    if !samples.isEmpty { continuation.yield(samples) }
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}
