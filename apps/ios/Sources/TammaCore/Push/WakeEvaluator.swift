import Foundation

/// Content-free push handling: the data payload is exactly `{ wakeCode }`. A wake only
/// triggers an E2EE sync; notifications are derived locally from the synced cache. A payload
/// carrying anything else is refused and nothing from it is ever displayed.
public struct WakeEvaluator: Sendable {
    public enum Outcome: Sendable, Equatable {
        case refused(code: String)
        case syncFailed
        case rendered(notifications: [LocalNotification], badge: Int)
    }

    private let bridge: any SaqrBridge

    public init(bridge: any SaqrBridge) {
        self.bridge = bridge
    }

    /// Validates an APNs `userInfo`. The only tolerated companion of `wakeCode` is an `aps`
    /// dictionary that is exactly `{"content-available": 1}` (silent background push) — any
    /// alert, title, body, sound or extra key is refused as `PUSH.NOT_CONTENT_FREE`.
    public func validate(userInfo: [String: any Sendable]) throws(SaqrError) -> WakePayload {
        var rest = userInfo
        if let aps = rest.removeValue(forKey: "aps") {
            guard let dict = aps as? [String: any Sendable], dict.count == 1,
                  let flag = dict["content-available"] as? Int, flag == 1 else {
                throw SaqrError(code: "PUSH.NOT_CONTENT_FREE", message: "push payload carries more than a wake code")
            }
        }
        if rest.count != 1 {
            throw rest.keys.contains("wakeCode")
                ? SaqrError(code: "PUSH.NOT_CONTENT_FREE", message: "push payload carries more than a wake code")
                : SaqrError(code: "PUSH.MALFORMED", message: "push payload is not a wake")
        }
        guard let code = rest["wakeCode"] as? String else {
            throw SaqrError(code: "PUSH.MALFORMED", message: "push payload is not a wake")
        }
        return try bridge.validateWakePayload("{\"wakeCode\":\(ReferenceSaqrBridge.jsonString(code))}")
    }

    public func handle(rawJSON: String, sync: () async -> Bool, derive: () -> [LocalNotification]) async -> Outcome {
        do {
            _ = try bridge.validateWakePayload(rawJSON)
        } catch {
            return .refused(code: error.code)
        }
        guard await sync() else { return .syncFailed }
        let n = derive()
        return .rendered(notifications: n, badge: n.count)
    }
}

/// A notification derived locally from the synced cache (never from the push).
public struct LocalNotification: Sendable, Equatable, Identifiable {
    public var id: String
    public var title: String
    public var body: String
    public var deepLink: String
    public var timeSensitive: Bool
    public init(id: String, title: String, body: String, deepLink: String, timeSensitive: Bool) {
        self.id = id
        self.title = title
        self.body = body
        self.deepLink = deepLink
        self.timeSensitive = timeSensitive
    }

    /// The single honest fallback when the E2EE channel cannot sync.
    public static let reconnect = LocalNotification(
        id: "wake:reconnect", title: "Tamma", body: "workstation needs you — reconnect to see details",
        deepLink: "tamma://inbox", timeSensitive: false
    )

    /// Derives notifications for pending decisions, respecting quiet hours (always-escalate
    /// floors still notify, but never time-sensitively during quiet hours).
    public static func derive(decisions: [Decision], quietHours: QuietHours, now: Date, calendar: Calendar = .current) -> [LocalNotification] {
        let quiet = quietHours.contains(now, calendar: calendar)
        return decisions.filter(\.isPending).compactMap { d in
            if quiet && !d.alwaysEscalate { return nil }
            return LocalNotification(
                id: "decision:\(d.id)", title: d.alwaysEscalate ? "Needs your decision" : "Decision waiting",
                body: d.title, deepLink: "tamma://inbox/\(d.id)", timeSensitive: d.alwaysEscalate && !quiet
            )
        }
    }
}
