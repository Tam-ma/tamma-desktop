/// `after_seq` delta reconciliation (mirror of `reconcile_sync_deltas` in Rust).
public struct SyncCursor: Sendable, Equatable, Codable {
    public var storeId: String
    public var seq: UInt64
    public init(storeId: String, seq: UInt64) {
        self.storeId = storeId
        self.seq = seq
    }
}

public struct SyncDelta<Payload: Sendable & Equatable>: Sendable, Equatable {
    public var seq: UInt64
    public var payload: Payload
    public init(seq: UInt64, payload: Payload) {
        self.seq = seq
        self.payload = payload
    }
}

public enum SyncReconciler {
    public struct Outcome<Payload: Sendable & Equatable>: Sendable, Equatable {
        public var snapshotRequired: Bool
        public var applied: [SyncDelta<Payload>]
        public var cursor: SyncCursor?
    }

    public static func reconcile<P>(cursor: SyncCursor?, storeId: String, highWater: UInt64, deltas: [SyncDelta<P>]) -> Outcome<P> {
        guard let cursor, cursor.storeId == storeId else {
            return Outcome(snapshotRequired: true, applied: [], cursor: cursor)
        }
        var seen = Set<UInt64>()
        let applied = deltas.filter { $0.seq > cursor.seq }.sorted { $0.seq < $1.seq }.filter { seen.insert($0.seq).inserted }
        let top = max(cursor.seq, highWater, applied.last?.seq ?? 0)
        return Outcome(snapshotRequired: false, applied: applied, cursor: SyncCursor(storeId: storeId, seq: top))
    }

    /// CAS truth: a decision row never moves backwards in revision.
    public static func accept(local: Decision?, incoming: Decision) -> Bool {
        guard let local else { return true }
        return incoming.revision >= local.revision
    }
}
