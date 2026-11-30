import ActivityKit
import SwiftUI
import WidgetKit
import TammaCore

@main
struct ThreadActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: ThreadActivity.self) { context in
            ThreadSummary(state: context.state).padding()
        } dynamicIsland: { context in
            DynamicIsland {
                DynamicIslandExpandedRegion(.center) { ThreadSummary(state: context.state) }
            } compactLeading: { Image(systemName: "bubble.left.and.bubble.right") }
              compactTrailing: { Text(context.state.active, format: .number) }
              minimal: { Text(context.state.attention > 0 ? "!" : String(context.state.active)) }
        }
    }
}

struct ThreadSummary: View {
    let state: ThreadActivity.ContentState
    @Environment(\.colorScheme) private var appearance
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(state.arabic ? "\(state.active) نشط · \(state.attention) بحاجة إلى انتباه" :
                    "\(state.active) active · \(state.attention) need attention").font(.headline)
            ForEach(Array(state.rows.enumerated()), id: \.offset) { _, row in
                let status = label(row.status)
                let c = QuietStudio.color(status.1, appearance == .dark ? .dark : .light)
                HStack {
                    Text(row.title).lineLimit(1); Spacer()
                    Text(status.0).foregroundStyle(Color(red: Double(c.red)/255, green: Double(c.green)/255, blue: Double(c.blue)/255))
                }.font(.caption)
            }
        }.environment(\.layoutDirection, state.arabic ? .rightToLeft : .leftToRight)
    }
    private func label(_ value: String) -> (String, TokenRole) {
        switch value {
        case "working": (state.arabic ? "قيد التنفيذ" : "In progress", .working)
        case "waiting_for_approval": (state.arabic ? "مراجعة" : "Review", .approval)
        case "failed": (state.arabic ? "بحاجة إلى انتباه" : "Needs attention", .approval)
        default: (state.arabic ? "بانتظار" : "Waiting", .input)
        }
    }
}
