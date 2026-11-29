import Foundation
import TammaCore

/// Production `SaqrBridge`: forwards to the Rust `tamma-saqr-ffi` core through the UniFFI
/// bindings generated next to this file (`tamma_saqr_ffi.swift`). Compiled into the
/// `TammaSaqrFFI` framework target of `project.yml`; type-checked on CI by
/// `scripts/check-uniffi-adapter.sh`.
public struct UniFFISaqrBridge: SaqrBridge {
    public init() {}

    static func map(_ error: any Error) -> SaqrError {
        if case let SaqrFfiError.Refused(code, message) = error { return SaqrError(code: code, message: message) }
        return SaqrError(code: "SAQR.INTERNAL", message: "unexpected bridge error")
    }

    public func parsePairingQR(_ uri: String, nowMs: UInt64) throws(SaqrError) -> PairingInvite {
        do {
            let i = try parsePairingQr(uri: uri, nowMs: nowMs)
            return PairingInvite(
                hostId: i.hostId, hostSigningFingerprint: i.hostSigningFingerprint, hostNoiseFingerprint: i.hostNoiseFingerprint,
                invitation: i.invitation, expiresAtMs: i.expiresAtMs,
                routes: i.routes.map { RouteHint(kind: Self.route($0.kind), address: $0.address) }
            )
        } catch { throw Self.map(error) }
    }

    static func route(_ k: SaqrRouteKind) -> RouteKind {
        switch k {
        case .lan: .lan
        case .tailscale: .tailscale
        case .tunnel: .tunnel
        case .relay: .relay
        }
    }

    public func deriveSAS(_ t: SasTranscript) -> String {
        deriveSas(transcript: SaqrSasTranscript(
            hostSigningFingerprint: t.hostSigningFingerprint, hostNoiseFingerprint: t.hostNoiseFingerprint,
            deviceJkt: t.deviceJkt, deviceNoiseFingerprint: t.deviceNoiseFingerprint, invitation: t.invitation, nonce: t.nonce
        ))
    }

    public func sasMatches(expected: String, typed: String) -> Bool {
        TammaSaqrFFI.sasMatches(expected: expected, typed: typed)
    }

    public func validateWakePayload(_ rawJSON: String) throws(SaqrError) -> WakePayload {
        do { return WakePayload(wakeCode: try TammaSaqrFFI.validateWakePayload(rawJson: rawJSON).wakeCode) } catch { throw Self.map(error) }
    }

    public func assertMobileCommandAllowed(_ method: String) throws(SaqrError) -> CommandDelivery {
        do {
            switch try TammaSaqrFFI.assertMobileCommandAllowed(method: method) {
            case .liveOnly: return .liveOnly
            case .holdable: return .holdable
            }
        } catch { throw Self.map(error) }
    }

    public func encodeRelayEnvelope(_ header: FrameHeader, body: [UInt8]) throws(SaqrError) -> [UInt8] {
        let h = SaqrFrameHeader(
            v: 1, hostId: header.hostId, deviceId: header.deviceId, frameType: Self.frameType(header.frameType),
            holdable: header.holdable, commandId: header.commandId, dedupeKey: header.dedupeKey
        )
        do { return Array(try TammaSaqrFFI.encodeRelayEnvelope(header: h, body: Data(body))) } catch { throw Self.map(error) }
    }

    static func frameType(_ t: FrameType) -> SaqrFrameType {
        switch t {
        case .command: .command
        case .prompt: .prompt
        case .webhook: .webhook
        case .response: .response
        case .event: .event
        case .stream: .stream
        case .pairing: .pairing
        }
    }
}
