import Foundation
import UniformTypeIdentifiers

// What the server returns. Fields keep the server's names, in camel case.
// States and kinds stay strings, because the server may add more.

/// One page of any list.
nonisolated struct Page<Item: Decodable & Sendable>: Decodable, Sendable {
    let items: [Item]
    let nextCursor: String?

    private enum Keys: String, CodingKey { case items, nextCursor }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        items = try c.decode([Item].self, forKey: .items)
        // A number in the audit log, text elsewhere.
        let cursor = try c.decodeIfPresent(JSON.self, forKey: .nextCursor)
        nextCursor = cursor?.string ?? cursor?.int.map(String.init)
    }
}

// MARK: Account

nonisolated struct AuthInfo: Decodable, Sendable { let setupNeeded, signUpsOpen: Bool }
nonisolated struct Challenge: Decodable, Sendable { let ceremonyId: String; let options: JSON }
nonisolated struct SignInResult: Decodable, Sendable { let sessionToken: String; let user: User }
nonisolated struct SignUpResult: Decodable, Sendable { let recoveryCodes: [String]; let sessionToken: String?; let user: User }
nonisolated struct RecoveryCodes: Decodable, Sendable { let recoveryCodes: [String] }
nonisolated struct Me: Codable, Sendable { let credential: String; let permissions: [String]; let user: User }

nonisolated struct User: Codable, Identifiable, Hashable, Sendable {
    let id, handle, displayName, role, status: String
    let permissions: [String]
    let createdAt: Date
}

nonisolated struct Passkey: Decodable, Identifiable, Hashable, Sendable {
    let id, name, domain: String
    let createdAt: Date
    let lastUsedAt: Date?
}

nonisolated struct PasskeyList: Decodable, Sendable { let items: [Passkey]; let recoveryCodesLeft: Int }

nonisolated struct Session: Decodable, Identifiable, Hashable, Sendable {
    let id, client: String
    let createdAt, lastUsedAt: Date
    let current: Bool
}

nonisolated struct APIToken: Decodable, Identifiable, Hashable, Sendable {
    let id, name: String
    let scopes: [String]
    let createdAt: Date
    let expiresAt, lastUsedAt: Date?
}

nonisolated struct APITokenCreated: Decodable, Sendable { let id, token: String }

// MARK: Chats

nonisolated struct Chat: Decodable, Identifiable, Hashable, Sendable {
    let id: String
    var title: String
    var pinned, archived: Bool
    let memory: Bool
    var modelId: String?
    let profileId, branchedFrom: String?
    let createdAt, updatedAt: Date
}

nonisolated struct ChatDetail: Decodable, Sendable {
    let chat: Chat
    let activeRunId: String?
    let messages: [Message]

    private enum Keys: String, CodingKey { case activeRunId, messages }

    init(from decoder: Decoder) throws {
        chat = try Chat(from: decoder)
        let c = try decoder.container(keyedBy: Keys.self)
        activeRunId = try c.decodeIfPresent(String.self, forKey: .activeRunId)
        messages = try c.decode([Message].self, forKey: .messages)
    }
}

nonisolated struct Message: Decodable, Identifiable, Hashable, Sendable {
    let id, role, status: String
    let parts: [Part]
    let versions: [String]
    let createdAt: Date
    let model, endpoint, error, parentId: String?
    let promptTokens, completionTokens, durationMs, firstOutputMs: Int?
    let tokensPerSecond: Double?

    var isUser: Bool { role == "user" }
    var text: String { parts.filter { $0.type == "text" }.compactMap(\.text).joined(separator: "\n\n") }
    var attachments: [Part] { parts.filter { $0.type == "attachment" } }
}

nonisolated struct Part: Decodable, Hashable, Sendable {
    var type: String
    var text: String? = nil
    var id: String? = nil
    var name: String? = nil
    var arguments: String? = nil
    var ok: Bool? = nil
    var mediaType: String? = nil
    /// Of a file. The latest if nil.
    var version: Int? = nil
}

nonisolated extension Part {
    /// The files that a tool says it made or changed. The server only names them in the tool's output.
    var madeFiles: [Part] {
        guard type == "tool_output", ok != false, let text else { return [] }
        if text.hasPrefix("Created ") || text.hasPrefix("Changed ") {
            return text.split(separator: "\n").compactMap { line in
                guard let start = line.firstIndex(of: "{"), let end = line.lastIndex(of: "}"), start < end,
                      let file = JSON.parse(String(line[start...end])),
                      let id = file["id"]?.string, UUID(uuidString: id) != nil,
                      let name = file["name"]?.string, let mediaType = file["type"]?.string
                else { return nil }
                return Part(type: "attachment", id: id, name: name, mediaType: mediaType, version: file["version"]?.int)
            }
        }
        // Pictures of web pages, and files from emails and MCP servers.
        guard text.contains("as artifact ") else { return [] }
        return text.split(separator: "\n").compactMap { line in
            guard let match = line.wholeMatch(of: #/\[?Saved (?:a file )?as artifact ([0-9a-fA-F-]{36}) \((.+)\)\.\]?/#) else { return nil }
            let name = String(match.2)
            let type = UTType(filenameExtension: (name as NSString).pathExtension)?.preferredMIMEType
            return Part(type: "attachment", id: String(match.1), name: name, mediaType: type, version: 1)
        }
    }
}

nonisolated struct Started: Decodable, Sendable { let chatId: String; let messageId, runId, userMessageId: String? }

nonisolated struct SearchHit: Decodable, Identifiable, Hashable, Sendable {
    nonisolated struct Piece: Decodable, Hashable, Sendable { let matched: Bool; let text: String }
    let chatId, title: String
    let messageId: String?
    let excerpt: [Piece]
    var id: String { chatId }
}

nonisolated struct UsedMemory: Decodable, Identifiable, Hashable, Sendable {
    let id, kind, text: String
    let title, chatId: String?
}

nonisolated struct SharedChat: Decodable, Sendable {
    nonisolated struct Line: Decodable, Hashable, Sendable { let role, text: String }
    let title: String
    let messages: [Line]
}

// MARK: Inbox

nonisolated struct Approval: Decodable, Identifiable, Hashable, Sendable {
    let id, callId, chatId, runId, tool, arguments, reason, state: String
    let note: String?
    let createdAt: Date
}

nonisolated struct Question: Decodable, Identifiable, Hashable, Sendable {
    nonisolated struct Asked: Decodable, Hashable, Sendable { let kind, question: String; let options: [String] }
    let id, callId, chatId, runId, state: String
    let questions: [Asked]
    let createdAt: Date
}

nonisolated struct NotificationItem: Decodable, Identifiable, Hashable, Sendable {
    let id, event, title, body, state: String
    let chatId, error: String?
    let createdAt: Date
}

nonisolated struct Device: Decodable, Identifiable, Hashable, Sendable {
    let id, name, environment: String
    let createdAt, updatedAt: Date
}

nonisolated struct PushStatus: Decodable, Sendable { let keySavedAt: Date?; let missing: [String]; let ready: Bool }

// MARK: Assistant

nonisolated struct Profile: Decodable, Identifiable, Hashable, Sendable {
    let id, name, description: String
    let modelId: String?
    let tools, skills, mcpServers: [String]?
    let usesGlobalMemory: Bool
}

nonisolated struct ImportedProfile: Decodable, Sendable { let profile: Profile; let warnings: [String] }

nonisolated struct Memory: Decodable, Identifiable, Hashable, Sendable {
    let id, kind, text, author: String
    let title, profileId, replacedBy, sourceChatId: String?
    let characters: Int
    let createdAt, updatedAt: Date
    let retiredAt, lastUsedAt: Date?
}

nonisolated struct MemoryHit: Decodable, Hashable, Sendable {
    let source, text: String
    let title, chatId, memoryId, messageId: String?
    let createdAt: Date
}

nonisolated struct MemoryIndex: Decodable, Sendable { let indexed, pieces: Int; let modelId, preparingModelId: String? }
nonisolated struct CoreMemory: Decodable, Sendable { let soul, rules: String; let tokens, tokenLimit: Int }

nonisolated struct CoreMemoryVersion: Decodable, Identifiable, Hashable, Sendable {
    let id, kind, text, author: String
    let createdAt: Date
}

nonisolated struct Skill: Decodable, Identifiable, Hashable, Sendable {
    let name, description, author: String
    let enabled: Bool
    let profileId, instructions: String?
    let updatedAt: Date
    var id: String { name }
}

nonisolated struct CustomTool: Decodable, Identifiable, Hashable, Sendable {
    let name, description, code, author: String
    let parameters: JSON
    let enabled: Bool
    let version: Int
    let profileId: String?
    let createdAt: Date
    var id: String { "\(name)@\(version)" }
}

nonisolated struct Tool: Decodable, Identifiable, Hashable, Sendable {
    let name, description: String
    var id: String { name }
}

nonisolated struct ToolPolicy: Decodable, Hashable, Sendable { let tool, policy: String; let profileId, chatId: String? }
nonisolated struct ToolPolicies: Decodable, Sendable { let items: [ToolPolicy]; let tools: [String] }

nonisolated struct Endpoint: Decodable, Identifiable, Hashable, Sendable {
    let id, name: String
    let baseUrl: String?
    let hasApiKey, isLocal, shared: Bool
    let maxConcurrent: Int
}

nonisolated struct Model: Decodable, Identifiable, Hashable, Sendable {
    let id, name, endpointId: String
    let available: Bool
    let capabilities: [String]
    let contextLength: Int?
}

nonisolated struct ModelRole: Decodable, Identifiable, Hashable, Sendable {
    let role: String
    let own, shared: [String]
    var id: String { role }
}

nonisolated struct MCPServer: Decodable, Identifiable, Hashable, Sendable {
    nonisolated struct Tool: Decodable, Hashable, Sendable { let name, tool, description: String }
    let name: String
    let url, command, error, profileId: String?
    let allow, enabled, signedIn: Bool
    let secretNames: [String]
    let tools: [Tool]
    let checkedAt: Date?
    var id: String { name }
}

nonisolated struct MCPPrompt: Decodable, Identifiable, Hashable, Sendable {
    nonisolated struct Argument: Decodable, Hashable, Sendable { let name: String; let description: String?; let required: Bool }
    let name: String
    let description: String?
    let arguments: [Argument]
    var id: String { name }
}

nonisolated struct MCPResource: Decodable, Identifiable, Hashable, Sendable {
    let name, uri: String
    let description, mediaType: String?
    var id: String { uri }
}

nonisolated struct MCPPart: Decodable, Hashable, Sendable { let text, data, mediaType: String? }
nonisolated struct MCPContents: Decodable, Sendable { let parts: [MCPPart] }
nonisolated struct MCPMessages: Decodable, Sendable {
    nonisolated struct Line: Decodable, Sendable { let role: String; let content: MCPPart }
    let messages: [Line]
}

nonisolated struct Integration: Decodable, Identifiable, Hashable, Sendable {
    let name, detail: String
    let available: Bool
    let connected: Bool?
    var id: String { name }
}

nonisolated struct GitHubStatus: Decodable, Sendable { let tools: Int; let error: String? }
nonisolated struct PageLink: Decodable, Sendable { let url: String }

// MARK: Automation

nonisolated struct Schedule: Decodable, Identifiable, Hashable, Sendable {
    let id, name, text, missed, overlap, timeZone: String
    let cron, chatId, modelId, profileId: String?
    let at: Date?
    let answer, enabled: Bool
    let next: [Date]
}

nonisolated struct ScheduleRun: Decodable, Hashable, Sendable {
    let state: String
    let reason, chatId, runId: String?
    let manual: Bool
    let createdAt, dueAt: Date
}

nonisolated struct Webhook: Decodable, Identifiable, Hashable, Sendable {
    let id, name, source, verification: String
    let text, code, header, chatId, modelId, profileId, url: String?
    let enabled: Bool
}

nonisolated struct Delivery: Decodable, Identifiable, Hashable, Sendable {
    let id, state: String
    let output, chatId, body: String?
    let headers: JSON
    let test: Bool
    let receivedAt: Date
    let finishedAt: Date?
}

nonisolated struct Email: Decodable, Identifiable, Hashable, Sendable {
    nonisolated struct Attachment: Decodable, Hashable, Sendable { let number, sizeBytes: Int; let name, mediaType: String }
    let id, from, to, subject: String
    let receivedAt: Date
    let sentAt: Date?
    let sizeBytes, attachmentCount: Int
    let text: String?
    let attachments: [Attachment]?
}

nonisolated struct EmailAddress: Decodable, Sendable { let createdAt: Date? }

// MARK: Files

nonisolated struct Artifact: Decodable, Identifiable, Hashable, Sendable {
    let id, name, mediaType: String
    let sizeBytes, version: Int
    let chatId, profileId: String?
    let createdAt, updatedAt: Date
}

nonisolated struct ArtifactVersion: Decodable, Identifiable, Hashable, Sendable {
    let version, sizeBytes: Int
    let author, sha256: String
    let createdAt: Date
    var id: Int { version }
}

nonisolated struct Storage: Decodable, Sendable { let usedBytes, limitBytes: Int }

nonisolated struct ShareLinkItem: Decodable, Identifiable, Hashable, Sendable {
    let id, name: String
    let url, chatId, artifactId: String?
    let active, hasPassword: Bool
    let uses: Int
    let maxUses, artifactVersion: Int?
    let createdAt: Date
    let expiresAt: Date?
}

// MARK: Machine

nonisolated struct Command: Decodable, Identifiable, Hashable, Sendable {
    let id, command, tool, place, state: String
    let chatId, error: String?
    let background, outputCut: Bool
    let exitCode, signal: Int?
    let outputBytes: Int
    let startedAt: Date
    let finishedAt: Date?
}

nonisolated struct CommandOutput: Decodable, Sendable { let text: String; let nextOffset: Int? }

nonisolated struct Service: Decodable, Identifiable, Hashable, Sendable {
    let id, name, command, state, restart: String
    let directory, healthPath, error, profileId, commandId: String?
    let port: Int?
    let enabled: Bool
    let envNames: [String]
    let restarts: Int
    let updatedAt: Date
}

nonisolated struct ServiceLog: Decodable, Sendable { let text: String }
nonisolated struct Sandbox: Decodable, Sendable { let commands: Int; let running: Bool }

nonisolated struct Queue: Decodable, Sendable {
    nonisolated struct Load: Decodable, Sendable { let cpu, gpu, memory: Double? }
    nonisolated struct Waiting: Decodable, Hashable, Sendable { let chatId, runId: String; let position: Int }
    let load: Load
    let totalRunning, totalWaiting: Int
    let waiting: [Waiting]
}

nonisolated struct ServerStatus: Decodable, Sendable {
    let version, postgresVersion: String
    let uptimeSeconds, pendingMigrations: Int
    let databaseLatencyMs: Double
    let developmentMode: Bool
}

nonisolated struct Setting: Decodable, Identifiable, Hashable, Sendable {
    let key, summary, source: String
    let value, `default`: JSON
    let scopes: [String]
    let needsConfirmation, needsRestart: Bool
    var id: String { key }
}

nonisolated struct SettingChange: Decodable, Identifiable, Hashable, Sendable {
    let id, key, scope: String
    let oldValue, newValue: JSON?
    let undoOf: String?
    let createdAt: Date
}

nonisolated struct WriteResult: Decodable, Sendable { let changeId: String?; let needsRestart: Bool }

nonisolated struct AuditEntry: Decodable, Identifiable, Hashable, Sendable {
    let id, action, target: String
    let actorId: String?
    let detail: JSON
    let createdAt: Date
}

nonisolated struct EndpointTest: Decodable, Sendable { let milliseconds, models: Int }
