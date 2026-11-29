/// The zero-PTY contract: the companion has no terminal. Any `pty.*`, `terminal.*`, `shell.*`
/// or `tty.*` method (or one with a `.pty.` segment) is refused with `REMOTE.PTY_FORBIDDEN`
/// before it is encrypted, queued or routed; everything else must be on the explicit remote
/// allowlist (mirror of `tamma_saqr::allowlist`).
public enum ZeroPtyGuard {
    public static let remoteMethods: [(method: String, delivery: CommandDelivery)] = [
        ("remote.ping", .liveOnly),
        ("orc.prompt", .holdable),
        ("orc.steer", .holdable),
        ("orc.stop", .liveOnly),
        ("thread.list", .liveOnly),
        ("thread.read", .liveOnly),
        ("inbox.list", .liveOnly),
        ("task.respond", .liveOnly),
        ("workflow.list", .liveOnly),
        ("workflow.read", .liveOnly),
        ("diff.read", .liveOnly),
        ("quota.read", .liveOnly),
        ("events.resume", .liveOnly),
        ("command.status", .liveOnly),
    ]

    static let ptyPrefixes = ["pty.", "terminal.", "shell.", "tty."]

    public static func isPtyMethod(_ method: String) -> Bool {
        let m = method.lowercased()
        return ptyPrefixes.contains { m.hasPrefix($0) } || m.contains(".pty.") || m.hasSuffix(".pty")
    }

    public static func check(_ method: String) throws(SaqrError) -> CommandDelivery {
        if isPtyMethod(method) { throw SaqrError.ptyForbidden }
        guard let entry = remoteMethods.first(where: { $0.method == method }) else {
            throw SaqrError(code: "REMOTE.METHOD_FORBIDDEN", message: "this method is not available to remote devices")
        }
        return entry.delivery
    }

    public static func checkOffline(_ method: String) throws(SaqrError) {
        if try check(method) == .liveOnly {
            throw SaqrError(code: "REMOTE.LIVE_REQUIRED", message: "this command needs a live connection and cannot be delivered offline")
        }
    }

    /// Queue kinds are product commands (not RPC methods), but a terminal-shaped kind is refused
    /// all the same.
    public static func assertNotTerminal(_ kind: String) throws(SaqrError) {
        if isPtyMethod(kind) { throw SaqrError.ptyForbidden }
    }
}
