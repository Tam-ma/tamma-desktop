import Foundation
import Observation

public struct DiffSummary: Sendable, Equatable {
    public var files: Int
    public var additions: Int
    public var deletions: Int
}

/// Summary-first paged hunk reader: each page stays within 256 KiB; a single hunk larger than
/// a page is truncated (and flagged) rather than shipped whole.
public enum DiffPager {
    public static let maxPageBytes = 256 * 1024

    public struct Entry: Sendable, Equatable, Identifiable {
        public var id: String { "\(path)#\(hunk.id)" }
        public var path: String
        public var hunk: DiffHunk
        public var truncated: Bool
    }

    public struct Page: Sendable, Equatable, Identifiable {
        public var id: Int { index }
        public var index: Int
        public var entries: [Entry]
        public var byteCount: Int { entries.reduce(0) { $0 + $1.hunk.byteCount } }
    }

    public static func summary(_ diff: TurnDiff) -> DiffSummary {
        let hunks = diff.files.flatMap(\.hunks)
        return DiffSummary(files: diff.files.count, additions: hunks.reduce(0) { $0 + $1.additions }, deletions: hunks.reduce(0) { $0 + $1.deletions })
    }

    public static func pages(_ diff: TurnDiff, maxBytes: Int = maxPageBytes) -> [Page] {
        var pages: [Page] = []
        var current: [Entry] = []
        var size = 0
        func flush() {
            if !current.isEmpty { pages.append(Page(index: pages.count, entries: current)) }
            current = []
            size = 0
        }
        for file in diff.files {
            for hunk in file.hunks {
                var entry = Entry(path: file.path, hunk: hunk, truncated: false)
                if hunk.byteCount > maxBytes {
                    var kept: [String] = []
                    var bytes = hunk.header.utf8.count
                    for line in hunk.lines {
                        let n = line.utf8.count + 1
                        if bytes + n > maxBytes { break }
                        kept.append(line)
                        bytes += n
                    }
                    entry.hunk.lines = kept
                    entry.truncated = true
                }
                if size + entry.hunk.byteCount > maxBytes { flush() }
                current.append(entry)
                size += entry.hunk.byteCount
            }
        }
        flush()
        return pages
    }
}

/// Surface 3 — Workflows & turn diffs.
@MainActor
@Observable
public final class WorkflowsModel {
    public enum WorkflowsError: Error, Equatable { case unknownWorkflow, notLive }

    public private(set) var workflows: [Workflow]
    public private(set) var diffs: [String: TurnDiff] = [:]
    public var selectedWorkflowId: String?
    /// Diff reader position, preserved across size-class changes.
    public var collapsedFiles: Set<String> = []
    public var viewedFiles: Set<String> = []
    public var pageIndex = 0
    public var scrollAnchor: String?
    /// Stop is live-only and always confirmed.
    public private(set) var stopConfirmation: String?
    @ObservationIgnored private let outbox: CommandOutbox

    public init(outbox: CommandOutbox, workflows: [Workflow] = [], diffs: [TurnDiff] = []) {
        self.outbox = outbox
        self.workflows = workflows
        for d in diffs { self.diffs[d.workflowId] = d }
    }

    public var stopThread: ((String, String) throws -> Void)?
    public func replace(_ rows: [Workflow]) { workflows = rows }

    public func upsert(_ workflow: Workflow) {
        if let i = workflows.firstIndex(where: { $0.id == workflow.id }) { workflows[i] = workflow } else { workflows.append(workflow) }
    }

    public func setDiff(_ diff: TurnDiff) { diffs[diff.workflowId] = diff }

    public func pages(for workflowId: String) -> [DiffPager.Page] {
        diffs[workflowId].map { DiffPager.pages($0) } ?? []
    }

    public func requestStop(_ id: String) throws {
        guard let w = workflows.first(where: { $0.id == id }) else { throw WorkflowsError.unknownWorkflow }
        guard w.isLive else { throw WorkflowsError.notLive }
        guard outbox.routeStatus.isLive else {
            throw SaqrError(code: "REMOTE.LIVE_REQUIRED", message: "Stop needs a live connection to your workstation")
        }
        stopConfirmation = id
    }

    public func cancelStop() { stopConfirmation = nil }

    /// Sends `orc.stop` live; never queued.
    @discardableResult
    public func confirmStop() throws -> String? {
        guard stopConfirmation != nil else { return nil }
        defer { stopConfirmation = nil }
        let command = try outbox.sendLive(method: "orc.stop")
        if let workflow = stopConfirmation { try stopThread?(workflow, command) }
        return command
    }
}
