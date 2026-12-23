import SwiftUI

/// What the assistant waits for.
struct InboxView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        ScrollView {
            LazyVStack(spacing: 16) {
                ForEach(app.approvals) { approval in
                    ApprovalCard(approval: approval, showsChat: true)
                }
                ForEach(app.questions) { question in
                    QuestionCard(question: question, showsChat: true)
                }
            }
            .padding()
            .frame(maxWidth: 700)
            .frame(maxWidth: .infinity)
        }
        .overlay {
            if app.inboxCount == 0 {
                ContentUnavailableView("Nothing waits for you", systemImage: "tray", description: Text("When the assistant needs your permission or has a question, it appears here."))
            }
        }
        .backdrop()
        .navigationTitle("Inbox")
        .refreshable { await app.refreshInbox() }
        .task { await app.refreshInbox() }
    }
}

private struct Card<Content: View>: View {
    let title: String
    let icon: String
    let chatID: String?
    @ViewBuilder let content: Content
    @Environment(AppModel.self) private var app

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Label(title, systemImage: icon).font(.headline)
                Spacer()
                if let chatID { Button("Open Chat") { app.open(.chat(chatID)) }.font(.subheadline).buttonStyle(.borderless) }
            }
            content
        }
        .padding(14)
        .background(.orange.opacity(0.08), in: .rect(cornerRadius: 16))
        .overlay { RoundedRectangle(cornerRadius: 16).strokeBorder(.orange.opacity(0.35)) }
    }
}

struct ApprovalCard: View {
    let approval: Approval
    var showsChat = false
    @Environment(AppModel.self) private var app
    @State private var isDenying = false
    @State private var note = ""

    var body: some View {
        Card(title: "Allow \(approval.tool)?", icon: "hand.raised.fill", chatID: showsChat ? approval.chatId : nil) {
            Text(approval.reason).font(.subheadline).foregroundStyle(.secondary)
            CodeBox(text: ToolArguments.pretty(approval.arguments))
            if app.me?.credential == "api_token" {
                Label("You signed in with an API token, which can’t approve anything. Sign in with a passkey.", systemImage: "key.slash").font(.footnote)
            } else {
                HStack {
                    AsyncButton("Allow") { try await approve(always: false) }.buttonStyle(.borderedProminent)
                    AsyncButton("Always in This Chat") { try await approve(always: true) }.buttonStyle(.bordered)
                    Spacer()
                    Button("Deny", role: .destructive) { isDenying = true }.buttonStyle(.bordered)
                }
                .font(.subheadline).lineLimit(1)
            }
        }
        .alert("Deny \(approval.tool)?", isPresented: $isDenying) {
            TextField("What to do instead (optional)", text: $note)
            Button("Deny", role: .destructive) {
                app.perform {
                    try await app.api.call("POST", "/v1/approvals/\(approval.id)/deny", ["note": .nonEmpty(note)])
                    await app.refreshInbox()
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: { Text("The assistant is told, and goes on without it.") }
    }

    private func approve(always: Bool) async throws {
        try await AppLock.confirmApproval(of: approval.tool)
        try await app.api.call("POST", "/v1/approvals/\(approval.id)/approve", ["always": .bool(always)])
        await app.refreshInbox()
    }
}

struct QuestionCard: View {
    let question: Question
    var showsChat = false
    @Environment(AppModel.self) private var app
    @State private var choices: [Int: Set<String>] = [:]
    @State private var texts: [Int: String] = [:]

    private var isComplete: Bool {
        question.questions.indices.allSatisfy { !(choices[$0] ?? []).isEmpty || !(texts[$0] ?? "").trimmingCharacters(in: .whitespaces).isEmpty }
    }

    var body: some View {
        Card(title: question.questions.count == 1 ? "A question" : "\(question.questions.count) questions", icon: "questionmark.bubble.fill", chatID: showsChat ? question.chatId : nil) {
            ForEach(Array(question.questions.enumerated()), id: \.offset) { index, asked in
                VStack(alignment: .leading, spacing: 8) {
                    Text(asked.question).fontWeight(.medium)
                    ForEach(asked.options, id: \.self) { option in
                        let isChosen = choices[index]?.contains(option) ?? false
                        Button { choose(option, index, single: asked.kind == "single") } label: {
                            HStack {
                                Image(systemName: asked.kind == "multiple" ? (isChosen ? "checkmark.square.fill" : "square") : (isChosen ? "largecircle.fill.circle" : "circle"))
                                    .foregroundStyle(.tint)
                                Text(option).multilineTextAlignment(.leading)
                                Spacer()
                            }
                            .padding(10).background(.background.opacity(0.6), in: .rect(cornerRadius: 10)).contentShape(.rect)
                        }
                        .buttonStyle(.plain)
                        .accessibilityAddTraits(isChosen ? .isSelected : [])
                    }
                    TextField(asked.kind == "open" ? "Your answer" : "Something else", text: Binding(get: { texts[index] ?? "" }, set: { text in
                        texts[index] = text
                        if asked.kind == "single", !text.isEmpty { choices[index] = [] }
                    }), axis: .vertical)
                    .textFieldStyle(.plain).padding(10).background(.background.opacity(0.6), in: .rect(cornerRadius: 10))
                }
            }
            HStack {
                AsyncButton("Answer") { try await answer() }.buttonStyle(.borderedProminent).disabled(!isComplete)
                Spacer()
                AsyncButton("Dismiss") {
                    try await app.api.call("POST", "/v1/questions/\(question.id)/dismiss")
                    await app.refreshInbox()
                }
                .buttonStyle(.bordered)
            }
            .font(.subheadline)
        }
    }

    private func choose(_ option: String, _ index: Int, single: Bool) {
        var chosen = choices[index] ?? []
        if chosen.contains(option) { chosen.remove(option) } else { chosen = single ? [option] : chosen.union([option]) }
        choices[index] = chosen
        if single { texts[index] = "" }
    }

    private func answer() async throws {
        let answers = question.questions.enumerated().map { index, asked -> JSON in
            // In the order they were offered.
            ["choices": .of(asked.options.filter { choices[index]?.contains($0) ?? false }), "text": .nonEmpty(texts[index] ?? "")]
        }
        try await app.api.call("POST", "/v1/questions/\(question.id)/answer", ["answers": .array(answers)])
        await app.refreshInbox()
    }
}
