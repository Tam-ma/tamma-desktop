import CryptoKit
import Foundation
import Testing
@testable import TammaCore

/// Cross-language parity with `packages/saqr-protocol/fixtures/saqr-vectors.v1.json` — the
/// same bytes pinned by `crates/tamma-saqr`, `crates/tamma-saqr-ffi` and the TypeScript
/// protocol. Inputs are re-derived from labels (`SHA-256("tamma-saqr-test-vector/<label>")`).
@Suite("Saqr cross-language vectors")
struct SaqrParityTests {
    static var fixture: [String: Any] {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("packages/saqr-protocol/fixtures/saqr-vectors.v1.json")
        let data = (try? Data(contentsOf: url)) ?? Data()
        return (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
    }

    func section(_ name: String) -> [String: Any] { Self.fixture[name] as? [String: Any] ?? [:] }
    func str(_ sec: String, _ key: String) -> String { section(sec)[key] as? String ?? "" }

    static func seed(_ label: String) -> [UInt8] { Array(SHA256.hash(data: Data("tamma-saqr-test-vector/\(label)".utf8))) }
    static func hex(_ b: [UInt8]) -> String { b.map { String(format: "%02x", $0) }.joined() }
    static func unhex(_ s: String) -> [UInt8] {
        var out: [UInt8] = []
        var i = s.startIndex
        while i < s.endIndex {
            let j = s.index(i, offsetBy: 2)
            out.append(UInt8(s[i..<j], radix: 16)!)
            i = j
        }
        return out
    }

    let bridge = ReferenceSaqrBridge()

    @Test func fixtureIsPresent() {
        #expect(Self.fixture["version"] as? Int == 1)
    }

    @Test func sasMatchesThePinnedCode() {
        let t = SasTranscript(
            hostSigningFingerprint: str("sas", "hostSigningFingerprint"), hostNoiseFingerprint: str("sas", "hostNoiseFingerprint"),
            deviceJkt: str("sas", "deviceJkt"), deviceNoiseFingerprint: str("sas", "deviceNoiseFingerprint"),
            invitation: str("sas", "invitation"), nonce: str("sas", "nonce")
        )
        #expect(t.canonical == str("sas", "canonical"))
        #expect(bridge.deriveSAS(t) == str("sas", "sas"))
        #expect(bridge.deriveSAS(t) == "2SGQ")
        #expect(bridge.sasMatches(expected: "2SGQ", typed: "2-s-g-q"))
        #expect(!bridge.sasMatches(expected: "2SGQ", typed: "2SGR"))
        #expect(ReferenceSaqrBridge.normalizeSAS(" i-l o ") == "110")
    }

    @Test func labelDerivedKeysReproducePublicMaterialAndFingerprints() throws {
        let signing = try Curve25519.Signing.PrivateKey(rawRepresentation: Self.seed("device-signing"))
        let noise = try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: Self.seed("device-noise"))
        let signingPublic = Array(signing.publicKey.rawRepresentation)
        let noisePublic = Array(noise.publicKey.rawRepresentation)
        #expect(ReferenceSaqrBridge.b64url(signingPublic) == str("sas", "deviceSigningPublic"))
        #expect(ReferenceSaqrBridge.b64url(noisePublic) == str("sas", "deviceNoisePublic"))
        #expect(ReferenceSaqrBridge.jwkThumbprint(signingPublic) == str("sas", "deviceJkt"))
        #expect(ReferenceSaqrBridge.jwkThumbprint(signingPublic) == str("dpop", "jkt"))
        #expect(ReferenceSaqrBridge.fingerprint(noisePublic) == str("sas", "deviceNoiseFingerprint"))
        let hostNoise = try #require(ReferenceSaqrBridge.b64urlDecode(str("sas", "hostNoisePublic")))
        #expect(ReferenceSaqrBridge.fingerprint(hostNoise) == str("sas", "hostNoiseFingerprint"))
    }

    @Test func dpopProofVerifiesUnderTheDeviceKey() throws {
        let segments = section("dpop")["proofSegments"] as? [String] ?? []
        #expect(segments.count == 3)
        let publicKey = try Curve25519.Signing.PublicKey(rawRepresentation: try #require(ReferenceSaqrBridge.b64urlDecode(str("dpop", "devicePublic"))))
        let signature = try #require(ReferenceSaqrBridge.b64urlDecode(segments[2]))
        #expect(publicKey.isValidSignature(Data(signature), for: Data("\(segments[0]).\(segments[1])".utf8)))
        #expect(ReferenceSaqrBridge.b64url(SHA256.hash(data: Data("vector-channel-binding".utf8))) == str("dpop", "ath"))
        let header = try JSONSerialization.jsonObject(with: Data(try #require(ReferenceSaqrBridge.b64urlDecode(segments[0])))) as? [String: Any]
        #expect(header?["typ"] as? String == "dpop+jwt")
        #expect(header?["alg"] as? String == "EdDSA")
    }

    func vectorHeader() -> FrameHeader {
        let h = section("envelope")["header"] as? [String: Any] ?? [:]
        return FrameHeader(hostId: h["hostId"] as? String ?? "", deviceId: h["deviceId"] as? String ?? "", frameType: .prompt, holdable: true, commandId: h["commandId"] as? String)
    }

    @Test func relayEnvelopeIsByteIdentical() throws {
        #expect(ReferenceSaqrBridge.headerJSON(vectorHeader()) == str("envelope", "headerJson"))
        let frame = try bridge.encodeRelayEnvelope(vectorHeader(), body: Self.unhex(str("envelope", "bodyHex")))
        #expect(Self.hex(frame) == str("envelope", "frameHex"))
    }

    @Test func sealedEnvelopeKeyScheduleAndLayoutMatch() throws {
        let ikm = Self.seed("envelope-secret")
        #expect(Self.hex(ikm) == str("sealed", "ikmHex"))
        let epoch = UInt32(section("sealed")["epoch"] as? Int ?? 0)
        let expires = UInt64(section("sealed")["expiresAt"] as? Int ?? 0)
        let header = vectorHeader()
        let okm = ReferenceSaqrBridge.envelopeKey(ikm: SymmetricKey(data: ikm), purpose: .phoneToHost, hostId: header.hostId, deviceId: header.deviceId, epoch: epoch)
        #expect(okm.withUnsafeBytes { Self.hex(Array($0)) } == str("sealed", "okmHex"))
        let aad = ReferenceSaqrBridge.sealedAAD(headerBytes: Array(ReferenceSaqrBridge.headerJSON(header).utf8), purpose: .phoneToHost, epoch: epoch, expiresAtMs: expires)
        #expect(Self.hex(aad) == str("sealed", "aadHex"))

        // The sealed frame = envelope(header) ‖ "TS" 1 purpose epoch expiresAt nonce ciphertext.
        let frame = Self.unhex(str("sealed", "frameHex"))
        let headerLen = Int(frame[3]) << 8 | Int(frame[4])
        let body = Array(frame[(5 + headerLen)...])
        #expect(Array(body[0..<4]) == [0x54, 0x53, 0x01, 0x01])
        #expect(Array(body[4..<8]) == epoch.bigEndianBytes)
        #expect(Array(body[8..<16]) == expires.bigEndianBytes)
        #expect(Self.hex(Array(body[16..<40])) == str("sealed", "nonceHex"))
        #expect(body.count - 40 == str("sealed", "plaintext").utf8.count + 16, "ciphertext ‖ 16-byte Poly1305 tag")
    }

    @Test func qrParsingMirrorsRust() throws {
        let now: UInt64 = 1_800_000_000_000
        let hfp = str("sas", "hostSigningFingerprint"), nfp = str("sas", "hostNoiseFingerprint")
        let uri = "tamma://pair?v=1&host=host_vector_0000000001&hfp=\(hfp)&nfp=\(nfp)&inv=\(str("sas", "invitation"))&exp=\(now + 300_000)&r=ts%3Ahost.ts.net%3A7443"
        let invite = try bridge.parsePairingQR(uri, nowMs: now)
        #expect(invite.hostSigningFingerprint == hfp)
        #expect(invite.routes == [RouteHint(kind: .tailscale, address: "host.ts.net:7443")])
        for (bad, code) in [
            (uri + "&v=1", "PAIRING.QR_MALFORMED"),
            (uri.replacingOccurrences(of: "v=1", with: "v=2"), "PAIRING.QR_UNSUPPORTED_VERSION"),
            ("https://example.invalid", "PAIRING.QR_MALFORMED"),
        ] {
            do { _ = try bridge.parsePairingQR(bad, nowMs: now); Issue.record("accepted \(bad)") } catch { #expect(error.code == code) }
        }
        do { _ = try bridge.parsePairingQR(uri, nowMs: now + 300_000); Issue.record("expired accepted") } catch { #expect(error.code == "PAIRING.INVITATION_EXPIRED") }
    }
}
