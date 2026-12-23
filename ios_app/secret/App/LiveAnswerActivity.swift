import Foundation
#if os(iOS)
import ActivityKit
import UIKit
#endif

/// Shows an answer that is being written on the Lock Screen and in the Dynamic Island.
/// iOS stops the app soon after it leaves the screen; from then on the activity is marked
/// out of date, and the server's notification tells how it ended.
final class LiveAnswerActivity {
    #if os(iOS)
    private var activity: Activity<AnswerActivity>?
    private var background = UIBackgroundTaskIdentifier.invalid
    private var state = AnswerActivity.ContentState(status: "queued", detail: "")

    func start(chat: String, title: String) {
        guard activity == nil, ActivityAuthorizationInfo().areActivitiesEnabled,
              UserDefaults.standard.object(forKey: "liveActivities") as? Bool ?? true else { return }
        activity = try? Activity.request(
            attributes: AnswerActivity(chatID: chat, title: title, startedAt: .now),
            content: .init(state: state, staleDate: .now.addingTimeInterval(90)))
        background = UIApplication.shared.beginBackgroundTask { [weak self] in self?.releaseBackground() }
    }

    func update(_ status: String, _ detail: String) {
        let new = AnswerActivity.ContentState(status: status, detail: detail)
        guard new != state, let activity else { return }
        state = new
        Task { await activity.update(.init(state: new, staleDate: .now.addingTimeInterval(90))) }
    }

    func end(_ status: String) {
        guard let activity else { return }
        self.activity = nil
        let isVisible = UIApplication.shared.applicationState == .active
        Task {
            await activity.end(
                .init(state: .init(status: status, detail: ""), staleDate: nil),
                dismissalPolicy: isVisible ? .immediate : .after(.now.addingTimeInterval(600)))
            releaseBackground()
        }
    }

    private func releaseBackground() {
        guard background != .invalid else { return }
        UIApplication.shared.endBackgroundTask(background)
        background = .invalid
    }

    /// Whatever an earlier launch left behind.
    static func endAll() {
        Task { for activity in Activity<AnswerActivity>.activities { await activity.end(nil, dismissalPolicy: .immediate) } }
    }
    #else
    func start(chat: String, title: String) {}
    func update(_ status: String, _ detail: String) {}
    func end(_ status: String) {}
    #endif
}
