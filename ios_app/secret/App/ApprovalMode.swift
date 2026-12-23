import SwiftUI

/// Who answers when the assistant asks for permission. Kept on this device.
enum ApprovalMode: String, CaseIterable, Identifiable {
    case ask, everything
    static let key = "approvals.mode"
    static var stored: ApprovalMode { UserDefaults.standard.string(forKey: key).flatMap(ApprovalMode.init) ?? .ask }

    var id: Self { self }
    var title: String {
        switch self {
        case .ask: "Ask Every Time"
        case .everything: "SuperApprove"
        }
    }
}

struct ApprovalModePicker: View {
    @Environment(AppModel.self) private var app
    @AppStorage(AppLock.approveKey) private var asksToApprove = false

    var body: some View {
        Section {
            Picker("Approvals", selection: Binding(get: { app.approvalMode }, set: { choose($0) })) {
                ForEach(ApprovalMode.allCases) { Text($0.title).tag($0) }
            }
            .disabled(asksToApprove || app.me?.credential == "api_token")
        } footer: {
            Text(asksToApprove ? "Not available while approvals are confirmed one by one."
                : "SuperApprove allows whatever the assistant asks for, as long as this app is running. Tools you have denied stay denied.")
        }
    }

    private func choose(_ mode: ApprovalMode) {
        guard mode == .everything else {
            app.approvalMode = mode
            return
        }
        app.confirm(
            "Turn on SuperApprove?",
            "Every tool the assistant asks for is allowed without you seeing it, even if a web page, an email, or a file told it to.", button: "Turn On"
        ) {
            guard await AppLock.shared.ask("Allow the assistant everything it asks for") else { throw CancellationError() }
            app.approvalMode = .everything
        }
    }
}
