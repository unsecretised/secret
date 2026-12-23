import Foundation

/// The last answers for chats, so that they can be read offline.
enum Cache {
    private static let keptChats = 50
    private static let folder = URL.applicationSupportDirectory.appending(path: "com.umangsurana.secret/Offline")

    private static func file(_ key: String) -> URL { folder.appending(path: key + ".json") }

    static func save(_ data: Data, _ key: String) {
        let files = FileManager.default
        try? files.createDirectory(at: folder, withIntermediateDirectories: true)
        #if os(iOS)
        try? data.write(to: file(key), options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        #else
        try? data.write(to: file(key), options: .atomic)
        #endif
        if key.hasPrefix("chat-") { trim() }
    }

    static func load<T: Decodable>(_ key: String) -> T? {
        (try? Data(contentsOf: file(key))).flatMap { try? API.decode($0) }
    }

    static func remove(_ key: String) { try? FileManager.default.removeItem(at: file(key)) }
    static func clear() { try? FileManager.default.removeItem(at: folder) }

    private static func trim() {
        let key = URLResourceKey.contentModificationDateKey
        guard let files = try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: [key]) else { return }
        let chats = files.filter { $0.lastPathComponent.hasPrefix("chat-") }
        guard chats.count > keptChats else { return }
        func date(_ url: URL) -> Date { (try? url.resourceValues(forKeys: [key]).contentModificationDate) ?? .distantPast }
        for old in chats.sorted(by: { date($0) > date($1) }).dropFirst(keptChats) {
            try? FileManager.default.removeItem(at: old)
        }
    }
}
