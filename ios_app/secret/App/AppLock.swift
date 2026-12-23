import LocalAuthentication
import SwiftUI

/// Face ID, Touch ID, or the passcode, in front of the app and in front of approvals.
@Observable final class AppLock {
    static let shared = AppLock()
    static let lockKey = "lock.app"
    static let approveKey = "lock.approve"

    private(set) var isLocked = UserDefaults.standard.bool(forKey: lockKey)
    /// Hides the app in the app switcher too.
    private var isInactive = false
    private var isAsking = false

    var isCovering: Bool { isLocked || (isInactive && !isAsking && UserDefaults.standard.bool(forKey: Self.lockKey)) }

    func sceneChanged(to phase: ScenePhase) {
        isInactive = phase != .active
        #if os(iOS)
        if phase == .background, UserDefaults.standard.bool(forKey: Self.lockKey) { isLocked = true }
        #endif
    }

    func unlock() async {
        guard isLocked, !isAsking else { return }
        if await ask("Unlock Secret") { isLocked = false }
    }

    func ask(_ reason: String) async -> Bool {
        isAsking = true
        defer { isAsking = false }
        return (try? await LAContext().evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason)) ?? false
    }

    /// Throws if approving needs Face ID and it was refused.
    static func confirmApproval(of tool: String) async throws {
        guard UserDefaults.standard.bool(forKey: approveKey) else { return }
        guard await shared.ask("Allow the assistant to use \(tool)") else { throw CancellationError() }
    }
}

struct LockView: View {
    @State private var lock = AppLock.shared
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        ZStack {
            Rectangle().fill(.background)
            VStack(spacing: 20) {
                Image(systemName: "lock.fill").font(.system(size: 44)).foregroundStyle(.tint)
                if lock.isLocked {
                    Button("Unlock") { Task { await lock.unlock() } }.buttonStyle(.borderedProminent)
                }
            }
        }
        .ignoresSafeArea()
        .task(id: scenePhase) { if scenePhase == .active { await lock.unlock() } }
    }
}
