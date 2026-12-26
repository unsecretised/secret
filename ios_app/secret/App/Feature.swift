import SwiftUI

/// Everything besides chats and the inbox.
enum Feature: String, CaseIterable, Identifiable {
    case profiles, memory, dictionary, skills, tools, permissions, models, mcp, integrations
    case files, shares, email, schedules, webhooks
    case commands, services, machine
    case appearance, notifications, settings, account, tokens
    case users, audit, server

    var id: Self { self }

    enum Group: String, CaseIterable, Identifiable {
        case assistant = "Assistant", content = "Content & Automation", machine = "Machine", app = "Settings", admin = "Admin"
        var id: Self { self }
        var features: [Feature] {
            switch self {
            case .assistant: [.profiles, .memory, .dictionary, .skills, .tools, .permissions, .models, .mcp, .integrations]
            case .content: [.files, .shares, .email, .schedules, .webhooks]
            case .machine: [.commands, .services, .machine]
            case .app: [.settings, .appearance, .notifications, .account, .tokens]
            case .admin: [.users, .audit, .server]
            }
        }
    }

    /// Needed to see it at all.
    var permission: String? {
        switch self {
        case .users: "users.manage"
        case .audit, .server: "system.configure"
        default: nil
        }
    }

    var title: String {
        switch self {
        case .profiles: "Profiles"
        case .memory: "Memory"
        case .dictionary: "Speech Dictionary"
        case .skills: "Skills"
        case .tools: "Custom Tools"
        case .permissions: "Tool Permissions"
        case .models: "Models"
        case .mcp: "MCP Servers"
        case .integrations: "Integrations"
        case .files: "Files"
        case .shares: "Shared Links"
        case .email: "Email"
        case .schedules: "Schedules"
        case .webhooks: "Webhooks"
        case .commands: "Commands"
        case .services: "Services"
        case .machine: "Sandbox & Queue"
        case .appearance: "Appearance"
        case .notifications: "Notifications"
        case .settings: "Settings"
        case .account: "Account"
        case .tokens: "API Tokens"
        case .users: "Users"
        case .audit: "Audit Log"
        case .server: "Server"
        }
    }

    var icon: String {
        switch self {
        case .profiles: "person.crop.rectangle.stack"
        case .memory: "brain"
        case .dictionary: "character.book.closed"
        case .skills: "graduationcap"
        case .tools: "wrench.and.screwdriver"
        case .permissions: "hand.raised"
        case .models: "cpu"
        case .mcp: "point.3.connected.trianglepath.dotted"
        case .integrations: "puzzlepiece.extension"
        case .files: "folder"
        case .shares: "link"
        case .email: "envelope"
        case .schedules: "calendar.badge.clock"
        case .webhooks: "arrow.down.to.line.compact"
        case .commands: "terminal"
        case .services: "gearshape.arrow.trianglehead.2.clockwise.rotate.90"
        case .machine: "shippingbox"
        case .appearance: "paintpalette"
        case .notifications: "bell.badge"
        case .settings: "gearshape"
        case .account: "person.crop.circle"
        case .tokens: "key"
        case .users: "person.2"
        case .audit: "list.bullet.rectangle"
        case .server: "server.rack"
        }
    }

    @ViewBuilder var screen: some View {
        switch self {
        case .profiles: ProfilesView()
        case .memory: MemoryView()
        case .dictionary: DictionaryView()
        case .skills: SkillsView()
        case .tools: CustomToolsView()
        case .permissions: ToolPermissionsView()
        case .models: ModelsView()
        case .mcp: MCPServersView()
        case .integrations: IntegrationsView()
        case .files: FilesView()
        case .shares: SharesView()
        case .email: EmailView()
        case .schedules: SchedulesView()
        case .webhooks: WebhooksView()
        case .commands: CommandsView()
        case .services: ServicesView()
        case .machine: MachineView()
        case .appearance: AppearanceView()
        case .notifications: NotificationsView()
        case .settings: SettingsView()
        case .account: AccountView()
        case .tokens: TokensView()
        case .users: UsersView()
        case .audit: AuditView()
        case .server: ServerView()
        }
    }
}
