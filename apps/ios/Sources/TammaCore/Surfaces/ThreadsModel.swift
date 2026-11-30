import Foundation
import Observation

/// The Autonomy Dial (70–100). Requests are never applied optimistically: the confirmed value
/// changes only when the host's `policy.changed` arrives.
public struct AutonomyDial: Sendable, Equatable {
    public static let range = 70...100
    public private(set) var confirmed: Int
    public private(set) var requested: Int?
    /// Positions at which always-escalate floors stay in force (rendered as ticks).
    public var escalateTicks: [Int]

    public init(confirmed: Int, escalateTicks: [Int] = [80, 90, 100]) {
        self.confirmed = Self.clamp(confirmed)
        self.escalateTicks = escalateTicks
    }

    public static func clamp(_ v: Int) -> Int { min(max(v, range.lowerBound), range.upperBound) }

    public mutating func request(_ value: Int) { requested = Self.clamp(value) }

    public mutating func hostConfirmed(_ value: Int) {
        confirmed = Self.clamp(value)
        requested = nil
    }

    public var isPending: Bool { requested != nil && requested != confirmed }
}

/// Editable push-to-talk voice prompt: dictation lands in the draft for review and is never
/// sent automatically.
public enum VoicePromptState: Sendable, Equatable {
    case idle
    case listening
    case review(String)
}

/// Surface 2 — `orc` threads: one resident thread per project.
@MainActor
@Observable
public final class ThreadsModel {
    public enum ThreadsError: Error, Equatable { case unknownThread, emptyPrompt }

    public private(set) var threads: [OrcThread] = []
    public var selectedThreadId: String?
    public private(set) var drafts: [String: String] = [:]
    public var desktopControlsPolicy = false
    public var reportedAutonomy: [String: Int] = [:]
    public private(set) var autonomy: AutonomyDial
    public private(set) var voice: VoicePromptState = .idle
    @ObservationIgnored private let outbox: CommandOutbox

    public init(outbox: CommandOutbox, threads: [OrcThread] = [], autonomy: AutonomyDial = AutonomyDial(confirmed: 85)) {
        self.outbox = outbox
        self.autonomy = autonomy
        threads.forEach(upsert)
    }

    /// Upserts by project — a project has exactly one resident thread.
    public func upsert(_ thread: OrcThread) {
        if let i = threads.firstIndex(where: { $0.id == thread.id }) ?? threads.firstIndex(where: { $0.projectId == thread.projectId }) {
            let expanded = Set(threads[i].steerCards.filter(\.isExpanded).map(\.id))
            var t = thread
            for j in t.steerCards.indices { t.steerCards[j].isExpanded = expanded.contains(t.steerCards[j].id) }
            threads[i] = t
        } else {
            var t = thread
            for j in t.steerCards.indices where t.steerCards[j].isSilent { t.steerCards[j].isExpanded = false }
            threads.append(t)
        }
    }

    public func replace(_ rows: [OrcThread]) { threads = rows }

    public func residentThread(projectId: String) -> OrcThread? { threads.first { $0.projectId == projectId } }

    public func draft(_ threadId: String) -> String { drafts[threadId] ?? "" }

    public func setDraft(_ threadId: String, _ text: String) { drafts[threadId] = text }

    public func toggleSteerCard(threadId: String, cardId: String) {
        guard let t = threads.firstIndex(where: { $0.id == threadId }),
              let c = threads[t].steerCards.firstIndex(where: { $0.id == cardId }) else { return }
        threads[t].steerCards[c].isExpanded.toggle()
    }

    /// Sends the draft as `orc.prompt` (latest-wins per thread while still on the phone).
    @discardableResult
    public func send(threadId: String) throws -> QueueItem {
        guard threads.contains(where: { $0.id == threadId }) else { throw ThreadsError.unknownThread }
        let text = draft(threadId).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { throw ThreadsError.emptyPrompt }
        let item = try outbox.enqueue(
            kind: "orc.prompt", targetKey: "thread:\(threadId)",
            payload: "{\"threadId\":\(ReferenceSaqrBridge.jsonString(threadId)),\"text\":\(ReferenceSaqrBridge.jsonString(text))}",
            supersede: .latestWins
        )
        drafts[threadId] = ""
        if case .review = voice { voice = .idle }
        return item
    }

    // MARK: Voice

    public func startListening() { voice = .listening }

    public func finishDictation(_ transcript: String, into threadId: String) {
        let existing = draft(threadId)
        let merged = existing.isEmpty ? transcript : existing + " " + transcript
        drafts[threadId] = merged
        voice = .review(merged)
    }

    public func cancelVoice() { voice = .idle }

    // MARK: Autonomy

    public func requestAutonomy(_ value: Int) throws(SaqrError) {
        guard outbox.routeStatus.isLive else {
            throw SaqrError(code: "REMOTE.LIVE_REQUIRED", message: "changing autonomy needs a live connection")
        }
        autonomy.request(value)
    }

    public func applyPolicyChanged(_ value: Int) { autonomy.hostConfirmed(value) }
}
