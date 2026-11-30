import Foundation
#if os(iOS)
import ActivityKit

public struct ThreadActivity: ActivityAttributes {
    public struct Row: Codable, Hashable, Sendable {
        public var title: String
        public var status: String
    }
    public struct ContentState: Codable, Hashable, Sendable {
        public var active: Int
        public var attention: Int
        public var rows: [Row]
        public var arabic: Bool
        public init(threads: [OrcThread], arabic: Bool) {
            let current = threads.filter { ["working", "waiting_for_approval", "waiting_for_children", "waiting_for_ci", "failed"].contains($0.workState) }
            active = current.filter { $0.workState != "failed" }.count
            func priority(_ thread: OrcThread) -> Bool { ["waiting_for_approval", "failed"].contains(thread.workState) }
            attention = current.filter(priority).count
            let ordered = current.filter(priority) + current.filter { !priority($0) }
            rows = ordered.prefix(4).map { .init(title: String($0.projectName.prefix(60)), status: $0.workState ?? "") }
            self.arabic = arabic
        }
    }
    public init() {}
}
#endif
