#if os(iOS)
import ActivityKit
import Foundation

nonisolated struct AnswerActivity: ActivityAttributes {
    nonisolated struct ContentState: Codable, Hashable {
        /// `queued`, `running`, `waiting`, `complete`, `stopped`, or `failed`.
        var status: String
        var detail: String
    }

    var chatID: String
    var title: String
    var startedAt: Date
}
#endif
