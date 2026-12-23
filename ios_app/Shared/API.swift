import Foundation

nonisolated struct APIError: LocalizedError, Sendable {
    let status: Int
    let code: String
    let message: String
    var errorDescription: String? { message.prefix(1).uppercased() + message.dropFirst() }
}

nonisolated extension Error {
    /// Leaving a screen cancels its requests, which is nothing to tell anyone about.
    var isCancellation: Bool {
        self is CancellationError || (self as? URLError)?.code == .cancelled
    }
}

extension Notification.Name {
    nonisolated static let sessionRejected = Notification.Name("sessionRejected")
}

typealias Query = [String: String?]

/// A connection to one Secret server.
nonisolated struct API: Sendable {
    let server: URL
    let token: String?

    init(server: URL, token: String? = nil) {
        self.server = server
        self.token = token
    }

    init(_ credentials: Credentials) {
        self.init(server: credentials.server, token: credentials.token)
    }

    // MARK: Requests

    static func escape(_ text: String) -> String {
        var allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789")
        allowed.insert(charactersIn: "-._~")
        return text.addingPercentEncoding(withAllowedCharacters: allowed) ?? ""
    }

    func url(_ path: String, _ query: Query = [:]) -> URL {
        var text = server.absoluteString
        while text.hasSuffix("/") { text.removeLast() }
        text += path
        let items = query.compactMap { key, value in value.map { "\(key)=\(Self.escape($0))" } }.sorted()
        if !items.isEmpty { text += "?" + items.joined(separator: "&") }
        return URL(string: text) ?? server
    }

    func request(_ method: String, _ path: String, _ query: Query = [:]) -> URLRequest {
        var request = URLRequest(url: url(path, query))
        request.httpMethod = method
        if let token { request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
        return request
    }

    private func check(_ response: URLResponse, _ body: Data) throws {
        guard let http = response as? HTTPURLResponse, !(200..<300).contains(http.statusCode) else { return }
        if http.statusCode == 401, token != nil {
            NotificationCenter.default.post(name: .sessionRejected, object: nil, userInfo: ["token": token ?? ""])
        }
        struct Body: Decodable { struct Detail: Decodable { let code, message: String }; let error: Detail }
        if let detail = try? JSONDecoder().decode(Body.self, from: body).error {
            throw APIError(status: http.statusCode, code: detail.code, message: detail.message)
        }
        throw APIError(
            status: http.statusCode, code: "http",
            message: HTTPURLResponse.localizedString(forStatusCode: http.statusCode))
    }

    /// The raw body of the answer.
    @concurrent func data(
        _ method: String = "GET", _ path: String, _ query: Query = [:], body: JSON? = nil, headers: [String: String] = [:]
    ) async throws -> Data {
        var request = request(method, path, query)
        for (name, value) in headers { request.setValue(value, forHTTPHeaderField: name) }
        if let body {
            request.httpBody = try JSONEncoder().encode(body)
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        // Testing an endpoint or a tool can take a while.
        request.timeoutInterval = method == "GET" ? 30 : 180
        let (data, response) = try await URLSession.shared.data(for: request)
        try check(response, data)
        return data
    }

    @concurrent func get<T: Decodable & Sendable>(_ path: String, _ query: Query = [:]) async throws -> T {
        try Self.decode(try await data("GET", path, query))
    }

    @concurrent func send<T: Decodable & Sendable>(
        _ method: String, _ path: String, _ body: JSON? = nil, query: Query = [:], headers: [String: String] = [:]
    ) async throws -> T {
        try Self.decode(try await data(method, path, query, body: body, headers: headers))
    }

    @concurrent func call(_ method: String, _ path: String, _ body: JSON? = nil, query: Query = [:]) async throws {
        _ = try await data(method, path, query, body: body)
    }

    // MARK: Files

    @concurrent func upload(
        _ contents: Data, _ method: String = "POST", _ path: String = "/v1/artifacts", query: Query = [:]
    ) async throws -> Artifact {
        var request = request(method, path, query)
        request.setValue("application/octet-stream", forHTTPHeaderField: "Content-Type")
        request.timeoutInterval = 600
        let (data, response) = try await URLSession.shared.upload(for: request, from: contents)
        try check(response, data)
        return try Self.decode(data)
    }

    /// Downloads to a temporary file that keeps its name, for previews and sharing.
    @concurrent func download(_ path: String, _ query: Query = [:], name: String) async throws -> URL {
        var request = request("GET", path, query)
        request.timeoutInterval = 600
        let (file, response) = try await URLSession.shared.download(for: request)
        if let http = response as? HTTPURLResponse, http.statusCode >= 300 {
            try check(response, (try? Data(contentsOf: file)) ?? Data())
        }
        let folder = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let safe = name.replacing("/", with: "-")
        let target = folder.appending(path: safe.isEmpty || safe.hasPrefix(".") ? "file" + safe : safe)
        try FileManager.default.moveItem(at: file, to: target)
        return target
    }

    // MARK: Streaming

    /// Follows an answer. Ends when the server closes the stream; throws if the connection drops.
    func events(run: String, after: Int) -> AsyncThrowingStream<RunEvent, Error> {
        AsyncThrowingStream { continuation in
            let task = Task.detached {
                do {
                    var request = request("GET", "/v1/runs/\(run)/events", ["after": String(after)])
                    request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
                    request.setValue(String(after), forHTTPHeaderField: "Last-Event-ID")
                    request.cachePolicy = .reloadIgnoringLocalCacheData
                    request.timeoutInterval = 600
                    let (bytes, response) = try await URLSession.shared.bytes(for: request)
                    let status = (response as? HTTPURLResponse)?.statusCode ?? 0
                    if status == 204 {
                        continuation.finish()
                        return
                    }
                    if status != 200 {
                        var body = Data()
                        for try await byte in bytes.prefix(65536) { body.append(byte) }
                        try check(response, body)
                    }
                    var parser = SSEParser()
                    for try await byte in bytes {
                        if let event = parser.push(byte) { continuation.yield(event) }
                    }
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    // MARK: Decoding

    static func decode<T: Decodable>(_ data: Data) throws -> T {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        decoder.dateDecodingStrategy = .custom { decoder in
            let container = try decoder.singleValueContainer()
            let text = try container.decode(String.self)
            guard let date = parseDate(text) else {
                throw DecodingError.dataCorruptedError(in: container, debugDescription: "Not a date: \(text)")
            }
            return date
        }
        return try decoder.decode(T.self, from: data)
    }

    /// RFC 3339 with any number of fractional digits.
    static func parseDate(_ text: String) -> Date? {
        guard let dot = text.firstIndex(of: ".") else { return try? Date(text, strategy: .iso8601) }
        let digits = text[text.index(after: dot)...].prefix(while: \.isNumber)
        let whole = text[..<dot] + text[digits.endIndex...]
        guard let date = try? Date(String(whole), strategy: .iso8601) else { return nil }
        return date.addingTimeInterval(Double("0." + digits) ?? 0)
    }
}

// MARK: - Server-sent events

nonisolated struct RunEvent: Sendable {
    let id: Int
    let name: String
    let data: JSON
}

nonisolated struct SSEParser {
    private var line: [UInt8] = []
    private var id = 0
    private var name = ""
    private var data: [String] = []

    /// Returns an event when this byte completes one.
    mutating func push(_ byte: UInt8) -> RunEvent? {
        guard byte == 0x0A else {
            line.append(byte)
            return nil
        }
        if line.last == 0x0D { line.removeLast() }
        defer { line.removeAll(keepingCapacity: true) }
        if line.isEmpty {
            defer { name = ""; data = [] }
            guard !data.isEmpty else { return nil }
            return RunEvent(id: id, name: name, data: JSON.parse(data.joined(separator: "\n")) ?? .null)
        }
        let text = String(decoding: line, as: UTF8.self)
        guard let colon = text.firstIndex(of: ":"), colon != text.startIndex else { return nil }
        var value = text[text.index(after: colon)...]
        if value.first == " " { value.removeFirst() }
        switch text[..<colon] {
        case "id": id = Int(value) ?? id
        case "event": name = String(value)
        case "data": data.append(String(value))
        default: break
        }
        return nil
    }
}
