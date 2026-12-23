#if os(iOS)
import ActivityKit
import SwiftUI
import WidgetKit

struct AnswerActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: AnswerActivity.self) { context in
            HStack(spacing: 14) {
                StatusIcon(context: context).font(.title2)
                VStack(alignment: .leading, spacing: 2) {
                    Text(context.attributes.title).font(.headline).lineLimit(1)
                    Text(status(context)).font(.subheadline).foregroundStyle(.secondary).lineLimit(1)
                }
                Spacer()
                Elapsed(context: context)
            }
            .padding()
            .widgetURL(DeepLink.chat(context.attributes.chatID))
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.leading) { StatusIcon(context: context).font(.title2).padding(.leading, 4) }
                DynamicIslandExpandedRegion(.trailing) { Elapsed(context: context) }
                DynamicIslandExpandedRegion(.center) { Text(context.attributes.title).font(.headline).lineLimit(1) }
                DynamicIslandExpandedRegion(.bottom) { Text(status(context)).font(.subheadline).foregroundStyle(.secondary).lineLimit(1) }
            } compactLeading: {
                StatusIcon(context: context)
            } compactTrailing: {
                Elapsed(context: context)
            } minimal: {
                StatusIcon(context: context)
            }
            .widgetURL(DeepLink.chat(context.attributes.chatID))
            .keylineTint(Color("AccentColor"))
        }
    }

    private func status(_ context: ActivityViewContext<AnswerActivity>) -> String {
        if context.isStale, isActive(context) { return "Open to see how it is going" }
        switch context.state.status {
        case "waiting": return "Waits for you"
        case "complete": return "Finished"
        case "failed", "interrupted": return "It failed"
        case "stopped": return "Stopped"
        default: return context.state.detail.isEmpty ? "Working…" : context.state.detail
        }
    }
}

private func isActive(_ context: ActivityViewContext<AnswerActivity>) -> Bool { ["queued", "running"].contains(context.state.status) }

private struct StatusIcon: View {
    let context: ActivityViewContext<AnswerActivity>

    var body: some View {
        switch context.state.status {
        case "waiting": Image(systemName: "hand.raised.fill").foregroundStyle(.orange)
        case "complete": Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
        case "failed", "interrupted": Image(systemName: "xmark.circle.fill").foregroundStyle(.red)
        default: Image(systemName: "sparkles").foregroundStyle(Color("AccentColor"))
        }
    }
}

private struct Elapsed: View {
    let context: ActivityViewContext<AnswerActivity>

    var body: some View {
        if isActive(context), !context.isStale {
            Text(context.attributes.startedAt, style: .timer).monospacedDigit().font(.caption).frame(maxWidth: 48).multilineTextAlignment(.trailing)
        }
    }
}
#endif
