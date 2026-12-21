import Foundation

public enum WidgetFreshness: String, Codable, Sendable, Equatable {
    case live, stale, offline
}

public enum WidgetAccountState: String, Codable, Sendable, Equatable {
    case active, low, exhausted, unknown
}

public enum WidgetSpendBasis: String, Codable, Sendable, Equatable {
    case apiEquivalent = "api_equivalent"
    case estimated
    case notReported = "not_reported"
}

public struct WidgetAccount: Codable, Identifiable, Sendable, Equatable {
    public let id: String
    public let provider: String
    public let label: String
    public let state: WidgetAccountState
    public let remainingPercent: Int?
    public let usedPercent: Double?
    public let windowLabel: String?
    public let resetsAtMs: Int64?
    public let stale: Bool

    enum CodingKeys: String, CodingKey {
        case id, provider, label, state, stale
        case remainingPercent = "remaining_percent"
        case usedPercent = "used_percent"
        case windowLabel = "window_label"
        case resetsAtMs = "resets_at_ms"
    }

    public init(
        id: String,
        provider: String,
        label: String,
        state: WidgetAccountState,
        remainingPercent: Int?,
        usedPercent: Double?,
        windowLabel: String?,
        resetsAtMs: Int64?,
        stale: Bool
    ) {
        self.id = id
        self.provider = provider
        self.label = label
        self.state = state
        self.remainingPercent = remainingPercent
        self.usedPercent = usedPercent
        self.windowLabel = windowLabel
        self.resetsAtMs = resetsAtMs
        self.stale = stale
    }
}

public struct WidgetSpend: Codable, Sendable, Equatable {
    public let todayUsd: Double
    public let weekUsd: Double
    public let todayTokens: UInt64
    public let weekTokens: UInt64
    public let basis: WidgetSpendBasis
    public let todayShareOfWeek: Double

    enum CodingKeys: String, CodingKey {
        case todayUsd = "today_usd"
        case weekUsd = "week_usd"
        case todayTokens = "today_tokens"
        case weekTokens = "week_tokens"
        case basis
        case todayShareOfWeek = "today_share_of_week"
    }

    public init(
        todayUsd: Double,
        weekUsd: Double,
        todayTokens: UInt64,
        weekTokens: UInt64,
        basis: WidgetSpendBasis,
        todayShareOfWeek: Double
    ) {
        self.todayUsd = todayUsd
        self.weekUsd = weekUsd
        self.todayTokens = todayTokens
        self.weekTokens = weekTokens
        self.basis = basis
        self.todayShareOfWeek = todayShareOfWeek
    }
}

public struct WidgetSnapshotV1: Codable, Sendable, Equatable {
    public let version: Int
    public let generatedAtMs: Int64
    public let freshness: WidgetFreshness
    public let pooledRemainingPercent: Int?
    public let nextResetAtMs: Int64?
    public let accounts: [WidgetAccount]
    public let spend: WidgetSpend

    enum CodingKeys: String, CodingKey {
        case version, freshness, accounts, spend
        case generatedAtMs = "generated_at_ms"
        case pooledRemainingPercent = "pooled_remaining_percent"
        case nextResetAtMs = "next_reset_at_ms"
    }

    public init(
        version: Int = 1,
        generatedAtMs: Int64,
        freshness: WidgetFreshness,
        pooledRemainingPercent: Int?,
        nextResetAtMs: Int64?,
        accounts: [WidgetAccount],
        spend: WidgetSpend
    ) {
        self.version = version
        self.generatedAtMs = generatedAtMs
        self.freshness = freshness
        self.pooledRemainingPercent = pooledRemainingPercent
        self.nextResetAtMs = nextResetAtMs
        self.accounts = accounts
        self.spend = spend
    }
}

public enum UsageWidgetStore {
    public static let appGroupID = "group.app.tamma.usage-widget"
    public static let snapshotFileName = "widget-snapshot.v1.json"

    public static func defaultStateRootURL() -> URL {
        if let custom = ProcessInfo.processInfo.environment["TAMMA_HOME"], !custom.isEmpty {
            return URL(fileURLWithPath: custom, isDirectory: true)
        }
        return FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".tamma", isDirectory: true)
    }

    public static func snapshotURL() -> URL {
        defaultStateRootURL().appendingPathComponent(snapshotFileName)
    }

    public static func appGroupSnapshotURL() -> URL? {
        FileManager.default
            .containerURL(forSecurityApplicationGroupIdentifier: appGroupID)?
            .appendingPathComponent(snapshotFileName)
    }

    public static func loadSnapshot(now: Date = Date()) -> WidgetSnapshotV1? {
        let candidates = [snapshotURL(), appGroupSnapshotURL()].compactMap { $0 }
        let decoder = JSONDecoder()
        for url in candidates {
            guard let data = try? Data(contentsOf: url),
                  let snap = try? decoder.decode(WidgetSnapshotV1.self, from: data),
                  snap.version == 1
            else { continue }
            return withEffectiveFreshness(snap, now: now)
        }
        return nil
    }

    public static func saveAppGroupMirror(_ snapshot: WidgetSnapshotV1) {
        guard let url = appGroupSnapshotURL(),
              let data = try? JSONEncoder().encode(snapshot)
        else { return }
        try? data.write(to: url, options: .atomic)
    }

    public static func withEffectiveFreshness(_ snap: WidgetSnapshotV1, now: Date = Date()) -> WidgetSnapshotV1 {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let ageMs = max(0, nowMs - snap.generatedAtMs)
        let effective: WidgetFreshness
        if snap.freshness == .offline {
            effective = .offline
        } else if snap.freshness == .stale || ageMs > 10 * 60_000 {
            effective = .stale
        } else {
            effective = .live
        }
        guard effective != snap.freshness else { return snap }
        return WidgetSnapshotV1(
            version: snap.version,
            generatedAtMs: snap.generatedAtMs,
            freshness: effective,
            pooledRemainingPercent: snap.pooledRemainingPercent,
            nextResetAtMs: snap.nextResetAtMs,
            accounts: snap.accounts,
            spend: snap.spend
        )
    }

    /// Triggers a quiet authenticated refresh through the local `tamma` CLI (no open HTTP port).
    @discardableResult
    public static func refreshViaCLI() -> WidgetSnapshotV1? {
        let searchPaths = [
            "/Applications/TammaDesktop.app/Contents/MacOS/tamma",
            "/opt/homebrew/bin/tamma",
            "/usr/local/bin/tamma",
            FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".local/bin/tamma").path,
        ]
        guard let executable = searchPaths.first(where: { FileManager.default.isExecutableFile(atPath: $0) }) else {
            return loadSnapshot()
        }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: executable)
        proc.arguments = ["widget", "snapshot", "--refresh", "--json"]
        let pipe = Pipe()
        proc.standardOutput = pipe
        proc.standardError = Pipe()
        do {
            try proc.run()
            proc.waitUntilExit()
            guard proc.terminationStatus == 0 else { return loadSnapshot() }
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            // `tamma --json` wraps outcome as `{ ok, command, data: WidgetSnapshotV1 }`
            if let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let inner = root["data"],
               let innerBytes = try? JSONSerialization.data(withJSONObject: inner),
               let snap = try? JSONDecoder().decode(WidgetSnapshotV1.self, from: innerBytes)
            {
                saveAppGroupMirror(snap)
                return snap
            }
        } catch {
            // Fall through to cached snapshot file.
        }
        return loadSnapshot()
    }
}

public enum UsageWidgetFormatting {
    public static func resetCountdown(_ resetsAtMs: Int64?, now: Date = Date(), arabic: Bool = false) -> String {
        guard let resetsAtMs else { return "" }
        let diffSec = Double(resetsAtMs) / 1000.0 - now.timeIntervalSince1970
        if diffSec <= 0 { return arabic ? "الآن" : "now" }
        let mins = max(1, Int((diffSec / 60.0).rounded()))
        let days = mins / 1440
        let hours = (mins % 1440) / 60
        let remMins = mins % 60
        if days > 0 { return arabic ? "\(days)ي \(hours)س" : "\(days)d \(hours)h" }
        if hours > 0 { return arabic ? "\(hours)س \(remMins)د" : "\(hours)h \(remMins)m" }
        return arabic ? "\(mins)د" : "\(mins)m"
    }

    public static func currency(_ usd: Double) -> String {
        if usd >= 1000 { return String(format: "$%.0f", usd) }
        return String(format: "$%.2f", usd)
    }

    public static func tokens(_ count: UInt64) -> String {
        let d = Double(count)
        if d >= 1_000_000_000 { return String(format: "%.1fB", d / 1_000_000_000) }
        if d >= 1_000_000 { return String(format: "%.1fM", d / 1_000_000) }
        if d >= 1_000 { return String(format: "%.0fk", d / 1_000) }
        return "\(count)"
    }

    public static func staleMinutes(_ generatedAtMs: Int64, now: Date = Date()) -> Int {
        let diffSec = max(60, now.timeIntervalSince1970 - Double(generatedAtMs) / 1000.0)
        return max(1, Int((diffSec / 60.0).rounded()))
    }

    public static func sample(now: Date = Date()) -> WidgetSnapshotV1 {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        return WidgetSnapshotV1(
            generatedAtMs: nowMs,
            freshness: .live,
            pooledRemainingPercent: 78,
            nextResetAtMs: nowMs + 2 * 3_600_000 + 15 * 60_000,
            accounts: [
                WidgetAccount(id: "claude-max", provider: "claude", label: "Claude Max", state: .active, remainingPercent: 78, usedPercent: 22, windowLabel: "5h", resetsAtMs: nowMs + 2 * 3_600_000 + 15 * 60_000, stale: false),
                WidgetAccount(id: "codex-pro", provider: "codex", label: "Codex", state: .active, remainingPercent: 42, usedPercent: 58, windowLabel: "weekly", resetsAtMs: nowMs + 3 * 86_400_000 + 4 * 3_600_000, stale: false),
                WidgetAccount(id: "antigravity", provider: "antigravity", label: "Antigravity", state: .exhausted, remainingPercent: 0, usedPercent: 100, windowLabel: "5h", resetsAtMs: nowMs + 45 * 60_000, stale: false),
                WidgetAccount(id: "kimi", provider: "kimi", label: "Kimi", state: .unknown, remainingPercent: nil, usedPercent: nil, windowLabel: nil, resetsAtMs: nil, stale: false),
                WidgetAccount(id: "opencode", provider: "opencode", label: "OpenCode", state: .active, remainingPercent: 64, usedPercent: 36, windowLabel: "weekly", resetsAtMs: nowMs + 5 * 3_600_000 + 12 * 60_000, stale: false),
                WidgetAccount(id: "zai", provider: "zai", label: "Z.ai", state: .low, remainingPercent: 19, usedPercent: 81, windowLabel: "5h", resetsAtMs: nowMs + 45 * 60_000, stale: false),
            ],
            spend: WidgetSpend(todayUsd: 2.49, weekUsd: 18.40, todayTokens: 412_000, weekTokens: 3_100_000, basis: .apiEquivalent, todayShareOfWeek: 0.135)
        )
    }
}
