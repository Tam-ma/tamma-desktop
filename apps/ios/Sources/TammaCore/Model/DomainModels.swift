import Foundation

// MARK: - Routes

/// Connection routes in preference order (LAN → Tailscale → Cloudflare Tunnel → relay).
public enum RouteKind: String, Sendable, CaseIterable, Codable, Comparable {
    case lan, tailscale, tunnel, relay

    public var label: String {
        switch self {
        case .lan: "LAN"
        case .tailscale: "Tailscale"
        case .tunnel: "Tunnel"
        case .relay: "Relay"
        }
    }

    /// SF Symbol (never emoji).
    public var symbol: String {
        switch self {
        case .lan: "wifi"
        case .tailscale: "point.3.connected.trianglepath.dotted"
        case .tunnel: "network.badge.shield.half.filled"
        case .relay: "antenna.radiowaves.left.and.right"
        }
    }

    private var rank: Int { Self.allCases.firstIndex(of: self) ?? 0 }
    public static func < (a: RouteKind, b: RouteKind) -> Bool { a.rank < b.rank }
}

/// What the route pill shows.
public enum RouteStatus: Sendable, Equatable {
    case connected(RouteKind)
    case offline

    public var label: String {
        switch self {
        case .connected(let k): k.label
        case .offline: "Offline"
        }
    }

    public var isLive: Bool { self != .offline }
}

// MARK: - Decisions (Inbox)

public enum DecisionSource: String, Sendable, Codable { case lawh, taskView }

public enum Verdict: String, Sendable, Codable, CaseIterable { case approve, reject, revise }

public struct DecisionOutcome: Sendable, Equatable, Codable {
    public var verdict: Verdict
    public var decidedBy: String
    public var decidedAt: Date
    public init(verdict: Verdict, decidedBy: String, decidedAt: Date) {
        self.verdict = verdict
        self.decidedBy = decidedBy
        self.decidedAt = decidedAt
    }
}

public enum ComputerOnlyApproval: String, Sendable, Codable {
    case packageInstall
    case changedCommand

    public var label: String {
        switch self {
        case .packageInstall: "Package install"
        case .changedCommand: "Changed command"
        }
    }
}

public struct Decision: Identifiable, Sendable, Equatable, Codable {
    public var id: String
    public var title: String
    public var summary: String
    public var source: DecisionSource
    public var workflowId: String?
    public var diffRevision: String?
    public var projectId: String
    /// CAS revision — rows never move backwards.
    public var revision: Int
    /// Governance floor: never auto-approved, never accepted from the lock screen, never
    /// bulk-approved; requires an explicit acknowledgement first.
    public var alwaysEscalate: Bool
    /// Non-nil when approval must happen in Tamma Desktop on the computer.
    public var computerOnlyKind: ComputerOnlyApproval?
    public var requiredApprovals: Int
    public var approvals: [String]
    public var outcome: DecisionOutcome?
    public var createdAt: Date

    public init(
        id: String, title: String, summary: String, source: DecisionSource, projectId: String,
        revision: Int, alwaysEscalate: Bool = false, computerOnlyKind: ComputerOnlyApproval? = nil,
        requiredApprovals: Int = 1, approvals: [String] = [], outcome: DecisionOutcome? = nil,
        createdAt: Date
    ) {
        self.id = id
        self.title = title
        self.summary = summary
        self.source = source
        self.projectId = projectId
        self.revision = revision
        self.alwaysEscalate = alwaysEscalate
        self.computerOnlyKind = computerOnlyKind
        self.requiredApprovals = requiredApprovals
        self.approvals = approvals
        self.outcome = outcome
        self.createdAt = createdAt
    }

    public var isPending: Bool { outcome == nil }
    public var isMultiDecider: Bool { requiredApprovals > 1 }
}

// MARK: - Threads

public struct ThreadMessage: Identifiable, Sendable, Equatable, Codable {
    public enum Author: String, Sendable, Codable { case user, orc, system }
    public var id: String
    public var issue: CompanionIssue?
    public var durationSeconds: Double?
    public var provider: String?
    public var author: Author
    public var text: String
    public var at: Date
    public init(id: String, author: Author, text: String, at: Date) {
        self.id = id
        self.author = author
        self.text = text
        self.at = at
    }

    /// Maps `thread.read` message metadata (`sender_kind`, `mode`) onto a message author.
    /// System notices (`sender_kind == "system"` or `mode == "notice"`) decode as `.system`
    /// so they are never shown as the person's own message or an assistant reply.
    public static func author(senderKind: String?, mode: String?) -> Author {
        if senderKind == "system" || mode == "notice" { return .system }
        if let kind = senderKind, !kind.isEmpty, !["user", "human", "device"].contains(kind) {
            return .orc
        }
        return .user
    }
}

/// A sub-thread rendered as a collapsed steer card (silent ones never notify).
public struct SteerCard: Identifiable, Sendable, Equatable, Codable {
    public var id: String
    public var title: String
    public var summary: String
    public var isSilent: Bool
    public var isDirectSteer: Bool
    public var isExpanded: Bool
    public init(id: String, title: String, summary: String, isSilent: Bool, isDirectSteer: Bool = false, isExpanded: Bool = false) {
        self.id = id
        self.title = title
        self.summary = summary
        self.isSilent = isSilent
        self.isDirectSteer = isDirectSteer
        self.isExpanded = isExpanded
    }
}

/// The one resident `orc` thread of a project.
public struct OrcThread: Identifiable, Sendable, Equatable, Codable {
    public var id: String
    public var projectId: String
    public var projectName: String
    public var workflowId: String?
    public var branch: String?
    public var workState: String?
    /// The desktop's closed failure code (`last_error_code`): why the thread failed, or why an
    /// idle thread is paused (out of usage, signed out, waiting on new rules...).
    public var lastErrorCode: String?
    public var messages: [ThreadMessage]
    public var steerCards: [SteerCard]
    public init(id: String, projectId: String, projectName: String, messages: [ThreadMessage] = [], steerCards: [SteerCard] = []) {
        self.id = id
        self.projectId = projectId
        self.projectName = projectName
        self.messages = messages
        self.steerCards = steerCards
    }
}

// MARK: - Workflows & diffs

public enum WorkflowState: String, Sendable, Codable { case running, waitingInput, succeeded, failed, stopped }
public enum CheckStatus: String, Sendable, Codable { case pending, passing, failing, none }

public struct WorkflowStage: Identifiable, Sendable, Equatable, Codable {
    public enum Status: String, Sendable, Codable { case pending, active, done, failed }
    public var id: String
    public var name: String
    public var status: Status
    public init(id: String, name: String, status: Status) {
        self.id = id
        self.name = name
        self.status = status
    }
}

public struct Workflow: Identifiable, Sendable, Equatable, Codable {
    public var id: String
    public var title: String
    public var projectId: String?
    public var issueId: String?
    public var state: WorkflowState
    public var stages: [WorkflowStage]
    public var providerChain: [String]
    public var pullRequest: String?
    public var prStatus: CheckStatus
    public var ciStatus: CheckStatus
    public var progressPercent: Int?
    public init(
        id: String, title: String, state: WorkflowState, stages: [WorkflowStage], providerChain: [String],
        pullRequest: String? = nil, prStatus: CheckStatus = .none, ciStatus: CheckStatus = .none, progressPercent: Int? = nil
    ) {
        self.id = id
        self.title = title
        self.state = state
        self.stages = stages
        self.providerChain = providerChain
        self.pullRequest = pullRequest
        self.prStatus = prStatus
        self.ciStatus = ciStatus
        self.progressPercent = progressPercent
    }

    public var isLive: Bool { state == .running || state == .waitingInput }
}

public struct DiffHunk: Identifiable, Sendable, Equatable, Codable {
    public var id: String
    public var oldStart: Int?
    public var newStart: Int?
    public var header: String
    public var lines: [String]
    public init(id: String, header: String, lines: [String]) {
        self.id = id
        self.header = header
        self.lines = lines
    }

    public var byteCount: Int { header.utf8.count + lines.reduce(0) { $0 + $1.utf8.count + 1 } }
    public var additions: Int { lines.filter { $0.hasPrefix("+") }.count }
    public var deletions: Int { lines.filter { $0.hasPrefix("-") }.count }
}

public struct DiffFile: Identifiable, Sendable, Equatable, Codable {
    public var id: String { path }
    public var path: String
    public var hunks: [DiffHunk]
    public init(path: String, hunks: [DiffHunk]) {
        self.path = path
        self.hunks = hunks
    }
}

public struct TurnDiff: Sendable, Equatable, Codable {
    public var workflowId: String
    public var turnId: String
    public var revision: String?
    public var files: [DiffFile]
    public init(workflowId: String, turnId: String, files: [DiffFile]) {
        self.workflowId = workflowId
        self.turnId = turnId
        self.files = files
    }
}

// MARK: - Quotas & cost

public enum LimitWindow: String, Sendable, Codable, CaseIterable {
    case fiveHour, sevenDay, monthly
    public var label: String {
        switch self {
        case .fiveHour: "5h"
        case .sevenDay: "7d"
        case .monthly: "Monthly"
        }
    }
}

public struct AccountLimit: Sendable, Equatable, Codable {
    public var window: LimitWindow
    /// `nil` = the provider did not report it (rendered hatched, never as 0%).
    public var used: Double?
    public var limit: Double?
    /// Capacity that returns at the next refill (hatched preview).
    public var refillAtReset: Double?
    public init(window: LimitWindow, used: Double?, limit: Double?, refillAtReset: Double? = nil) {
        self.window = window
        self.used = used
        self.limit = limit
        self.refillAtReset = refillAtReset
    }
}

public struct ProviderAccount: Identifiable, Sendable, Equatable, Codable {
    public var id: String
    public var displayName: String
    public var provider: String
    public var limits: [AccountLimit]
    public var recoveredAt: Date?
    public init(id: String, displayName: String, provider: String, limits: [AccountLimit], recoveredAt: Date? = nil) {
        self.id = id
        self.displayName = displayName
        self.provider = provider
        self.limits = limits
        self.recoveredAt = recoveredAt
    }
}

public struct ModelUsage: Identifiable, Sendable, Equatable, Codable {
    public var id: String { model }
    public var model: String
    public var tokens: Int
    public var costUSD: Double
    public init(model: String, tokens: Int, costUSD: Double) {
        self.model = model
        self.tokens = tokens
        self.costUSD = costUSD
    }
}

public enum CostBucket: String, Sendable, Codable, CaseIterable {
    /// Billed by the provider.
    case actual
    /// Computed from list prices.
    case estimated
    /// Inferred where the provider reported nothing (subscription seats, missing usage).
    case imputed
}

public struct CostLine: Sendable, Equatable, Codable {
    public var bucket: CostBucket
    public var amountUSD: Double
    public init(bucket: CostBucket, amountUSD: Double) {
        self.bucket = bucket
        self.amountUSD = amountUSD
    }
}

// MARK: - Devices

public struct PairedDevice: Identifiable, Sendable, Equatable, Codable {
    public var id: String
    public var name: String
    public var platform: String
    public var pairedAt: Date
    public var isThisDevice: Bool
    public init(id: String, name: String, platform: String, pairedAt: Date, isThisDevice: Bool = false) {
        self.id = id
        self.name = name
        self.platform = platform
        self.pairedAt = pairedAt
        self.isThisDevice = isThisDevice
    }
}

/// The five canonical companion surfaces. There is deliberately no terminal surface.
public enum CompanionSurface: String, Sendable, CaseIterable, Codable, Hashable {
    case inbox, threads, workflows, quotas, settings

    public var title: String {
        switch self {
        case .inbox: "Inbox"
        case .threads: "Threads"
        case .workflows: "Workflows"
        case .quotas: "Quotas"
        case .settings: "Settings"
        }
    }

    public var symbol: String {
        switch self {
        case .inbox: "tray.full"
        case .threads: "bubble.left.and.text.bubble.right"
        case .workflows: "arrow.triangle.branch"
        case .quotas: "gauge.with.dots.needle.50percent"
        case .settings: "gearshape"
        }
    }

    public var deepLink: String { "tamma://\(rawValue)" }
}
