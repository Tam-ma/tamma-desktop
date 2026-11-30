import Foundation

/// A typed Saqr refusal carrying the stable dotted wire code shared with Rust and TypeScript
/// (e.g. `REMOTE.PTY_FORBIDDEN`, `PUSH.NOT_CONTENT_FREE`, `PAIRING.INVITATION_EXPIRED`).
public struct SaqrError: Error, Sendable, Equatable, CustomStringConvertible {
    public let code: String
    public let message: String
    public init(code: String, message: String) {
        self.code = code
        self.message = message
    }
    public var description: String { "\(code): \(message)" }

    public static let ptyForbidden = SaqrError(
        code: "REMOTE.PTY_FORBIDDEN",
        message: "remote devices cannot attach to or write a terminal; the PTY lease is local-only"
    )
}

public struct RouteHint: Sendable, Equatable, Codable {
    public var kind: RouteKind
    public var address: String
    public init(kind: RouteKind, address: String) {
        self.kind = kind
        self.address = address
    }
}

/// A decoded pairing invitation: hints and pins only, never secrets.
public struct PairingInvite: Sendable, Equatable {
    public var hostId: String
    public var hostSigningFingerprint: String
    public var hostNoiseFingerprint: String
    public var invitation: String
    public var expiresAtMs: UInt64
    public var routes: [RouteHint]
    public init(hostId: String, hostSigningFingerprint: String, hostNoiseFingerprint: String, invitation: String, expiresAtMs: UInt64, routes: [RouteHint]) {
        self.hostId = hostId
        self.hostSigningFingerprint = hostSigningFingerprint
        self.hostNoiseFingerprint = hostNoiseFingerprint
        self.invitation = invitation
        self.expiresAtMs = expiresAtMs
        self.routes = routes
    }
}

public struct SasTranscript: Sendable, Equatable {
    public var hostSigningFingerprint: String
    public var hostNoiseFingerprint: String
    public var deviceJkt: String
    public var deviceNoiseFingerprint: String
    public var invitation: String
    public var nonce: String
    public init(hostSigningFingerprint: String, hostNoiseFingerprint: String, deviceJkt: String, deviceNoiseFingerprint: String, invitation: String, nonce: String) {
        self.hostSigningFingerprint = hostSigningFingerprint
        self.hostNoiseFingerprint = hostNoiseFingerprint
        self.deviceJkt = deviceJkt
        self.deviceNoiseFingerprint = deviceNoiseFingerprint
        self.invitation = invitation
        self.nonce = nonce
    }

    public var canonical: String {
        ["tamma-sas/v1", hostSigningFingerprint, hostNoiseFingerprint, deviceJkt, deviceNoiseFingerprint, invitation, nonce]
            .joined(separator: "\n")
    }
}

public struct WakePayload: Sendable, Equatable {
    public let wakeCode: String
    public init(wakeCode: String) { self.wakeCode = wakeCode }
}

public enum CommandDelivery: String, Sendable, Equatable {
    case liveOnly, holdable
}

public enum FrameType: String, Sendable, Codable, CaseIterable {
    case command, prompt, webhook, response, event, stream, pairing
    public var holdable: Bool { self == .command || self == .prompt || self == .webhook }
}

/// Relay envelope v1 routing header (routing metadata only).
public struct FrameHeader: Sendable, Equatable {
    public var hostId: String
    public var deviceId: String
    public var frameType: FrameType
    public var holdable: Bool
    public var commandId: String?
    public var dedupeKey: String?
    public init(hostId: String, deviceId: String, frameType: FrameType, holdable: Bool, commandId: String? = nil, dedupeKey: String? = nil) {
        self.hostId = hostId
        self.deviceId = deviceId
        self.frameType = frameType
        self.holdable = holdable
        self.commandId = commandId
        self.dedupeKey = dedupeKey
    }
}

/// The seam between the Swift app and the Saqr protocol core.
///
/// * `UniFFISaqrBridge` (`apps/ios/Bindings/`) forwards to the Rust `tamma-saqr-ffi` crate —
///   the production adapter, including Noise sessions and XChaCha20-Poly1305 envelopes.
/// * ``ReferenceSaqrBridge`` is a dependency-free Swift implementation of the stateless,
///   non-AEAD parts, pinned to the same cross-language vectors; it backs previews, tests and
///   `swift test` on CI without a Rust toolchain.
public protocol SaqrBridge: Sendable {
    func parsePairingQR(_ uri: String, nowMs: UInt64) throws(SaqrError) -> PairingInvite
    func deriveSAS(_ transcript: SasTranscript) -> String
    func sasMatches(expected: String, typed: String) -> Bool
    func validateWakePayload(_ rawJSON: String) throws(SaqrError) -> WakePayload
    func assertMobileCommandAllowed(_ method: String) throws(SaqrError) -> CommandDelivery
    func encodeRelayEnvelope(_ header: FrameHeader, body: [UInt8]) throws(SaqrError) -> [UInt8]
}
