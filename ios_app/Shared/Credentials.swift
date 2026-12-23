import Foundation
import Security

/// Where and as whom to connect. Kept in a keychain group that the app shares with its extensions.
nonisolated struct Credentials: Codable, Sendable, Equatable {
    var server: URL
    var token: String

    private static let query: [CFString: Any] = [
        kSecClass: kSecClassGenericPassword,
        kSecAttrService: "secret.session",
        kSecAttrAccount: "current",
        kSecUseDataProtectionKeychain: true,
    ]

    static func load() -> Credentials? {
        var query = query
        query[kSecReturnData] = true
        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess, let data = result as? Data else {
            return nil
        }
        return try? JSONDecoder().decode(Credentials.self, from: data)
    }

    func save() throws {
        Self.delete()
        var query = Self.query
        query[kSecValueData] = try JSONEncoder().encode(self)
        query[kSecAttrAccessible] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let status = SecItemAdd(query as CFDictionary, nil)
        guard status == errSecSuccess else {
            let reason = SecCopyErrorMessageString(status, nil) as String? ?? "error \(status)"
            throw APIError(status: 0, code: "keychain", message: "Could not save your sign-in: \(reason)")
        }
    }

    static func delete() {
        SecItemDelete(query as CFDictionary)
    }
}

/// Addresses that open a place in the app, from widgets and Live Activities.
nonisolated enum DeepLink {
    static let scheme = "secretapp"
    static let newChat = URL(string: "secretapp://new")!
    static let inbox = URL(string: "secretapp://inbox")!
    static func chat(_ id: String) -> URL { URL(string: "secretapp://chat/\(id)") ?? newChat }
}
