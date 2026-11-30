import Foundation

/// QR → host bundle verification → SAS comparison → host approval.
///
/// The phone shows its 4-character Crockford SAS; the user confirms it matches the desktop
/// before the host approves. The controller never auto-confirms and never exposes secrets.
public struct PairingController: Sendable {
    public enum Phase: Sendable, Equatable {
        case idle
        case scanned(PairingInvite)
        case comparing(invite: PairingInvite, sas: String)
        case awaitingHostApproval(invite: PairingInvite, sas: String)
        case paired(hostId: String)
        case failed(code: String, message: String)
    }

    public private(set) var phase: Phase = .idle
    private let bridge: any SaqrBridge

    public init(bridge: any SaqrBridge) {
        self.bridge = bridge
    }

    public mutating func scan(_ uri: String, nowMs: UInt64) {
        do {
            phase = .scanned(try bridge.parsePairingQR(uri, nowMs: nowMs))
        } catch {
            phase = .failed(code: error.code, message: error.message)
        }
    }

    /// Called once the signed host bundle verified against the QR pins (Rust does this in
    /// `SaqrPairingSession`); shows the SAS for comparison.
    public mutating func bundleVerified(transcript: SasTranscript) {
        guard case .scanned(let invite) = phase else { return }
        phase = .comparing(invite: invite, sas: bridge.deriveSAS(transcript))
    }

    /// The user confirms the codes match (optionally typing the desktop's code).
    public mutating func confirmMatch(typed: String? = nil) {
        guard case .comparing(let invite, let sas) = phase else { return }
        if let typed, !bridge.sasMatches(expected: sas, typed: typed) {
            phase = .failed(code: "PAIRING.SAS_MISMATCH", message: "the codes do not match — pairing cancelled")
            return
        }
        phase = .awaitingHostApproval(invite: invite, sas: sas)
    }

    public mutating func rejectMismatch() {
        guard case .comparing = phase else { return }
        phase = .failed(code: "PAIRING.SAS_MISMATCH", message: "the codes do not match — pairing cancelled")
    }

    public mutating func hostApproved() {
        guard case .awaitingHostApproval(let invite, _) = phase else { return }
        phase = .paired(hostId: invite.hostId)
    }

    public mutating func hostRejected() {
        guard case .awaitingHostApproval = phase else { return }
        phase = .failed(code: "PAIRING.REJECTED", message: "the desktop declined this device")
    }

    public mutating func verified(code: String) {
        guard case .scanned(let invite) = phase else { return }
        phase = .comparing(invite: invite, sas: code)
    }

    public mutating func restored(host: String) { phase = .paired(hostId: host) }
    public mutating func fail(_ message: String) { phase = .failed(code: "Connection", message: message) }

    public mutating func reset() { phase = .idle }

    /// Groups the SAS for display / VoiceOver ("2 S G Q").
    public static func spoken(_ sas: String) -> String { sas.map(String.init).joined(separator: " ") }
}
