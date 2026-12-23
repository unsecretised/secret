import SwiftUI
import WidgetKit

@main
struct SecretWidgets: WidgetBundle {
    var body: some Widget {
        ChatsWidget()
        #if os(iOS)
        AnswerActivityWidget()
        #endif
    }
}

struct ChatsEntry: TimelineEntry {
    enum State { case signedOut, unreachable, ready }
    let date: Date
    var state = State.ready
    var chats: [Chat] = []
    var waiting = 0
}

struct ChatsProvider: TimelineProvider {
    func placeholder(in context: Context) -> ChatsEntry { ChatsEntry(date: .now) }

    func getSnapshot(in context: Context, completion: @escaping @Sendable (ChatsEntry) -> Void) {
        Task { completion(await Self.load()) }
    }

    func getTimeline(in context: Context, completion: @escaping @Sendable (Timeline<ChatsEntry>) -> Void) {
        Task {
            let entry = await Self.load()
            // The app also asks for a new one whenever something changes.
            completion(Timeline(entries: [entry], policy: .after(.now.addingTimeInterval(entry.state == .unreachable ? 300 : 1200))))
        }
    }

    private static func load() async -> ChatsEntry {
        guard let credentials = Credentials.load() else { return ChatsEntry(date: .now, state: .signedOut) }
        let api = API(credentials)
        do {
            async let chats: Page<Chat> = api.get("/v1/chats", ["limit": "8"])
            async let approvals: Page<Approval> = api.get("/v1/approvals")
            async let questions: Page<Question> = api.get("/v1/questions")
            return try await ChatsEntry(date: .now, chats: chats.items, waiting: approvals.items.count + questions.items.count)
        } catch let error as APIError where error.status == 401 {
            return ChatsEntry(date: .now, state: .signedOut)
        } catch {
            return ChatsEntry(date: .now, state: .unreachable)
        }
    }
}

struct ChatsWidget: Widget {
    private var families: [WidgetFamily] {
        #if os(iOS)
        [.systemSmall, .systemMedium, .systemLarge, .accessoryCircular, .accessoryRectangular, .accessoryInline]
        #else
        [.systemSmall, .systemMedium, .systemLarge]
        #endif
    }

    var body: some WidgetConfiguration {
        StaticConfiguration(kind: "chats", provider: ChatsProvider()) { entry in
            ChatsWidgetView(entry: entry).containerBackground(.background, for: .widget).tint(Color("AccentColor"))
        }
        .configurationDisplayName("Secret")
        .description("Your recent chats, and what waits for you.")
        .supportedFamilies(families)
    }
}

struct ChatsWidgetView: View {
    let entry: ChatsEntry
    @Environment(\.widgetFamily) private var family

    private var inboxText: String { entry.waiting == 0 ? "Nothing waits" : entry.waiting == 1 ? "1 waits for you" : "\(entry.waiting) wait for you" }

    var body: some View {
        switch family {
        #if os(iOS)
        case .accessoryInline:
            Label(inboxText, systemImage: "sparkles").widgetURL(DeepLink.inbox)
        case .accessoryCircular:
            ZStack {
                AccessoryWidgetBackground()
                if entry.waiting > 0 {
                    VStack(spacing: 0) { Image(systemName: "hand.raised.fill").font(.caption); Text("\(entry.waiting)").font(.headline) }
                } else { Image(systemName: "square.and.pencil").font(.title3) }
            }
            .widgetURL(entry.waiting > 0 ? DeepLink.inbox : DeepLink.newChat)
        case .accessoryRectangular:
            VStack(alignment: .leading) {
                Label("Secret", systemImage: "sparkles").font(.headline)
                Text(entry.waiting > 0 ? inboxText : entry.chats.first?.title ?? "New chat").lineLimit(2)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .widgetURL(entry.waiting > 0 ? DeepLink.inbox : entry.chats.first.map { DeepLink.chat($0.id) } ?? DeepLink.newChat)
        #endif
        case .systemSmall:
            VStack(alignment: .leading) {
                Image(systemName: "sparkles").font(.title2).foregroundStyle(.tint)
                Spacer()
                if entry.state != .ready { problem } else if entry.waiting > 0 {
                    Text("\(entry.waiting)").font(.largeTitle.bold())
                    Text(entry.waiting == 1 ? "waits for you" : "wait for you").foregroundStyle(.secondary)
                } else {
                    Text("New Chat").font(.headline)
                    Text("Nothing waits for you").font(.caption).foregroundStyle(.secondary)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .widgetURL(entry.waiting > 0 ? DeepLink.inbox : DeepLink.newChat)
        default:
            VStack(alignment: .leading, spacing: 9) {
                HStack {
                    Link(destination: DeepLink.inbox) {
                        Label(inboxText, systemImage: entry.waiting > 0 ? "hand.raised.fill" : "sparkles")
                            .font(.headline).foregroundStyle(entry.waiting > 0 ? AnyShapeStyle(.orange) : AnyShapeStyle(.tint))
                    }
                    Spacer()
                    Link(destination: DeepLink.newChat) { Image(systemName: "square.and.pencil").font(.title3).foregroundStyle(.tint) }
                }
                if entry.state != .ready { problem }
                ForEach(entry.chats.prefix(family == .systemLarge ? 8 : 3)) { chat in
                    Link(destination: DeepLink.chat(chat.id)) {
                        HStack {
                            Text(chat.title).lineLimit(1)
                            Spacer()
                            Text(chat.updatedAt, format: .relative(presentation: .numeric, unitsStyle: .narrow)).foregroundStyle(.secondary)
                        }
                        .font(.subheadline)
                    }
                }
                Spacer(minLength: 0)
            }
        }
    }

    private var problem: some View {
        Text(entry.state == .signedOut ? "Open Secret to sign in" : "Your server can’t be reached").font(.caption).foregroundStyle(.secondary)
    }
}
