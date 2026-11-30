import Foundation

/// Cursor advances only after the caller has applied the corresponding host data.
public struct ResumeState: Sendable {
    public private(set) var cursor: SyncCursor?
    public init() {}
    public func requiresRefresh(storeID: String, snapshot: Bool, hasEvents: Bool) -> Bool {
        snapshot || cursor?.storeId != storeID || hasEvents
    }
    public mutating func applied(storeID: String, sequence: UInt64, snapshot: Bool) throws {
        if let cursor, cursor.storeId == storeID, !snapshot, sequence < cursor.seq {
            throw URLError(.cannotParseResponse)
        }
        cursor = SyncCursor(storeId: storeID, seq: sequence)
    }
}

public enum MobileTransport {
    public static func nowMs() -> UInt64 { UInt64(Date().timeIntervalSince1970 * 1000) }

    public static func commandID() -> String {
        var bytes = UUID().uuid
        let time = nowMs()
        bytes.0 = UInt8(truncatingIfNeeded: time >> 40)
        bytes.1 = UInt8(truncatingIfNeeded: time >> 32)
        bytes.2 = UInt8(truncatingIfNeeded: time >> 24)
        bytes.3 = UInt8(truncatingIfNeeded: time >> 16)
        bytes.4 = UInt8(truncatingIfNeeded: time >> 8)
        bytes.5 = UInt8(truncatingIfNeeded: time)
        bytes.6 = bytes.6 & 0x0f | 0x70
        return UUID(uuid: bytes).uuidString.lowercased()
    }

    public static func exchange(_ op: UInt8, _ payload: Data,
                                send: (Data) async throws -> Data) async throws -> Data {
        let reply = try await send(Data([op]) + payload)
        if reply.first == 0xff {
            let code = String(decoding: reply.dropFirst().prefix(128), as: UTF8.self)
            throw SaqrError(code: code, message: code)
        }
        guard reply.first == op else { throw URLError(.cannotParseResponse) }
        return Data(reply.dropFirst())
    }

    @MainActor
    public static func firstAvailable<T>(_ routes: [RouteHint], connect: (RouteHint) async throws -> T) async throws -> T {
        var last: Error = URLError(.cannotFindHost)
        for route in routes.sorted(by: { $0.kind < $1.kind }) {
            try Task.checkCancellation()
            do { return try await connect(route) } catch { last = error }
        }
        throw last
    }
}
