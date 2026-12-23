import Foundation
#if os(iOS)
import BackgroundTasks
#endif

/// Answers that are followed after you leave the app. The server works on them either way;
/// this keeps the connection, so that approvals and progress come through.
final class BackgroundRuns {
    static let shared = BackgroundRuns()
    private var running: Set<String> = []

    /// Starts a task in a chat of its own. Says why, if it could not.
    func start(_ task: String, like other: ChatStore) async -> String? {
        let store = ChatStore()
        store.profileID = other.id == nil ? other.profileID : other.chat?.profileId
        store.nextModel = other.nextModel ?? other.chat?.modelId
        store.noMemory = other.id == nil ? other.noMemory : !(other.chat?.memory ?? true)
        guard await store.send(task) else { return store.error ?? "Could not start it." }
        follow(store)
        return nil
    }

    func follow(_ store: ChatStore) {
        guard let id = store.id, running.insert(id).inserted else { return }
        Task {
            #if os(iOS)
            if await submit(store, id) { return }
            #else
            let activity = ProcessInfo.processInfo.beginActivity(options: .userInitiatedAllowingIdleSystemSleep, reason: "Following an answer")
            defer { ProcessInfo.processInfo.endActivity(activity) }
            while store.isAnswering { try? await Task.sleep(for: .seconds(2)) }
            #endif
            running.remove(id)
        }
    }

    #if os(iOS)
    /// iOS shows the progress, and lets the app run until it is over.
    private func submit(_ store: ChatStore, _ id: String) async -> Bool {
        let identifier = "com.umangsurana.secret.bg.\(UUID().uuidString)"
        let isRegistered = BGTaskScheduler.shared.register(forTaskWithIdentifier: identifier, using: .main) { task in
            MainActor.assumeIsolated {
                guard let task = task as? BGContinuedProcessingTask else { return task.setTaskCompleted(success: false) }
                self.run(task, store, id)
            }
        }
        guard isRegistered else { return false }
        let request = BGContinuedProcessingTaskRequest(identifier: identifier, title: store.title, subtitle: "Working…")
        request.strategy = .fail
        do { try BGTaskScheduler.shared.submit(request) } catch { return false }
        return true
    }

    private func run(_ task: BGContinuedProcessingTask, _ store: ChatStore, _ id: String) {
        // How long it takes is not known, so the bar gets ever slower.
        task.progress.totalUnitCount = 1000
        let work = Task {
            while store.isAnswering, !Task.isCancelled {
                let progress = task.progress
                progress.completedUnitCount += max(1, (990 - progress.completedUnitCount) / 40)
                let live = store.live
                task.updateTitle(store.title, subtitle: live?.status == "waiting" ? "Needs you"
                    : live?.openCall?.name.map { "Using \($0)" } ?? live?.note ?? "Working…")
                try? await Task.sleep(for: .seconds(4))
            }
            running.remove(id)
            let isDone = !Task.isCancelled
            if isDone { task.progress.completedUnitCount = 1000 }
            task.setTaskCompleted(success: isDone)
        }
        task.expirationHandler = { work.cancel() }
    }
    #endif
}
