/// LAN → Tailscale → Cloudflare Tunnel → relay selection with an optional user pin. A route
/// only counts once paired authentication succeeded over it (`report(…, healthy: true)`).
public struct RouteManager: Sendable, Equatable {
    public private(set) var configured: [RouteKind: String] = [:]
    public private(set) var healthy: Set<RouteKind> = []
    public private(set) var pinned: RouteKind?
    public private(set) var generation: UInt64 = 0

    public init() {}

    public mutating func configure(_ kind: RouteKind, address: String) {
        configured[kind] = address
    }

    public mutating func report(_ kind: RouteKind, healthy isHealthy: Bool) {
        let before = status
        if isHealthy, configured[kind] != nil { healthy.insert(kind) } else { healthy.remove(kind) }
        if status != before { generation &+= 1 }
    }

    public mutating func pin(_ kind: RouteKind?) {
        pinned = kind
        generation &+= 1
    }

    /// All routes lost (airplane mode, host asleep).
    public mutating func markAllDown() {
        guard !healthy.isEmpty else { return }
        healthy.removeAll()
        generation &+= 1
    }

    public var status: RouteStatus {
        if let p = pinned { return healthy.contains(p) ? .connected(p) : .offline }
        return RouteKind.allCases.first(where: healthy.contains).map(RouteStatus.connected) ?? .offline
    }
}
