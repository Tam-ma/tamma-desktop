import CryptoKit
import Foundation

/// Pure-Swift reference adapter, byte-compatible with `tamma-saqr` for every stateless
/// operation it implements (pinned by `saqr-vectors.v1.json` in `SaqrParityTests`).
public struct ReferenceSaqrBridge: SaqrBridge {
    public init() {}

    public static let qrPrefix = "tamma://pair?"
    public static let pairingTTLms: UInt64 = 5 * 60_000
    public static let sasAlphabet = Array("0123456789ABCDEFGHJKMNPQRSTVWXYZ")

    // MARK: QR

    public func parsePairingQR(_ raw: String, nowMs: UInt64) throws(SaqrError) -> PairingInvite {
        let malformed = SaqrError(code: "PAIRING.QR_MALFORMED", message: "not a valid Tamma pairing code")
        guard raw.hasPrefix(Self.qrPrefix) else { throw malformed }
        let query = raw.dropFirst(Self.qrPrefix.count)
        var params: [(String, String)] = []
        for part in query.split(separator: "&", omittingEmptySubsequences: true) {
            guard let eq = part.firstIndex(of: "="), eq != part.startIndex else { throw malformed }
            guard let key = Self.percentDecode(String(part[..<eq])),
                  let value = Self.percentDecode(String(part[part.index(after: eq)...])) else { throw malformed }
            if params.contains(where: { $0.0 == key }) { throw malformed }
            params.append((key, value))
        }
        func get(_ k: String) -> String? { params.first { $0.0 == k }?.1 }
        guard get("v") == "1" else {
            throw SaqrError(code: "PAIRING.QR_UNSUPPORTED_VERSION", message: "this pairing code needs a newer version")
        }
        let host = get("host") ?? "", hfp = get("hfp") ?? "", nfp = get("nfp") ?? "", inv = get("inv") ?? ""
        guard Self.isHandle(host, 16, 128), Self.isHandle(hfp, 43, 43), Self.isHandle(nfp, 43, 43), Self.isHandle(inv, 22, 128),
              let exp = get("exp").flatMap(UInt64.init) else { throw malformed }
        if exp > nowMs &+ Self.pairingTTLms &+ 60_000 { throw malformed }
        if exp <= nowMs { throw SaqrError(code: "PAIRING.INVITATION_EXPIRED", message: "the pairing code expired") }
        var routes: [RouteHint] = []
        for entry in (get("r") ?? "").split(separator: ",", omittingEmptySubsequences: true) {
            guard let colon = entry.firstIndex(of: ":") else { throw malformed }
            let code = String(entry[..<colon])
            let address = String(entry[entry.index(after: colon)...])
            guard let kind = Self.routeKind(hintCode: code), !address.isEmpty, address.utf8.count <= 256 else { throw malformed }
            routes.append(RouteHint(kind: kind, address: address))
        }
        return PairingInvite(hostId: host, hostSigningFingerprint: hfp, hostNoiseFingerprint: nfp, invitation: inv, expiresAtMs: exp, routes: routes)
    }

    public static func routeKind(hintCode: String) -> RouteKind? {
        switch hintCode {
        case "lan": .lan
        case "ts": .tailscale
        case "cf": .tunnel
        case "relay": .relay
        default: nil
        }
    }

    static func isHandle(_ s: String, _ min: Int, _ max: Int) -> Bool {
        let n = s.utf8.count
        return n >= min && n <= max && s.utf8.allSatisfy { b in
            (b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x5A) || (b >= 0x61 && b <= 0x7A) || b == 0x2D || b == 0x5F
        }
    }

    static func percentDecode(_ s: String) -> String? {
        var out: [UInt8] = []
        let bytes = Array(s.utf8)
        var i = 0
        while i < bytes.count {
            if bytes[i] == 0x25 {
                guard i + 2 < bytes.count, let v = UInt8(String(decoding: bytes[(i + 1)...(i + 2)], as: UTF8.self), radix: 16) else { return nil }
                out.append(v)
                i += 3
            } else {
                out.append(bytes[i])
                i += 1
            }
        }
        return String(bytes: out, encoding: .utf8)
    }

    // MARK: SAS

    public func deriveSAS(_ transcript: SasTranscript) -> String {
        let d = Array(SHA256.hash(data: Data(transcript.canonical.utf8)))
        let bits = ((UInt32(d[0]) << 16) | (UInt32(d[1]) << 8) | UInt32(d[2])) >> 4
        return String((0..<4).reversed().map { i in Self.sasAlphabet[Int((bits >> (UInt32(i) * 5)) & 31)] })
    }

    public static func normalizeSAS(_ input: String) -> String {
        String(input.compactMap { c -> Character? in
            if c.isWhitespace || c == "-" { return nil }
            switch Character(c.uppercased()) {
            case "O": return "0"
            case "I", "L": return "1"
            case let u: return u
            }
        })
    }

    public func sasMatches(expected: String, typed: String) -> Bool {
        let a = Array(Self.normalizeSAS(expected).utf8), b = Array(Self.normalizeSAS(typed).utf8)
        guard a.count == 4, b.count == 4 else { return false }
        // Constant-time over the fixed length.
        return zip(a, b).reduce(UInt8(0)) { $0 | ($1.0 ^ $1.1) } == 0
    }

    // MARK: Push

    public static let wakePayloadMaxBytes = 1024

    public func validateWakePayload(_ rawJSON: String) throws(SaqrError) -> WakePayload {
        let malformed = SaqrError(code: "PUSH.MALFORMED", message: "push payload is not a wake")
        guard rawJSON.utf8.count <= Self.wakePayloadMaxBytes,
              let keys = JSONKeyScanner.topLevelKeys(rawJSON) else { throw malformed }
        if keys.count != 1 {
            throw keys.contains("wakeCode")
                ? SaqrError(code: "PUSH.NOT_CONTENT_FREE", message: "push payload carries more than a wake code")
                : malformed
        }
        guard keys == ["wakeCode"],
              let obj = try? JSONSerialization.jsonObject(with: Data(rawJSON.utf8)) as? [String: Any],
              let code = obj["wakeCode"] as? String, Self.isWakeCode(code) else { throw malformed }
        return WakePayload(wakeCode: code)
    }

    public static func isWakeCode(_ s: String) -> Bool { isHandle(s, 8, 64) }

    // MARK: Zero-PTY guard

    public func assertMobileCommandAllowed(_ method: String) throws(SaqrError) -> CommandDelivery {
        try ZeroPtyGuard.check(method)
    }

    // MARK: Relay envelope v1

    public func encodeRelayEnvelope(_ header: FrameHeader, body: [UInt8]) throws(SaqrError) -> [UInt8] {
        let malformed = SaqrError(code: "ENVELOPE.MALFORMED", message: "frame envelope or routing header is malformed")
        guard Self.isHandle(header.hostId, 16, 128), Self.isHandle(header.deviceId, 8, 128),
              header.commandId.map({ Self.isHandle($0, 8, 64) }) ?? true else { throw malformed }
        if header.holdable && (!header.frameType.holdable || (header.commandId == nil && header.dedupeKey == nil)) { throw malformed }
        let h = Array(Self.headerJSON(header).utf8)
        guard !h.isEmpty, h.count <= 2048, 5 + h.count + body.count <= 1024 * 1024 else { throw malformed }
        return [0x54, 0x52, 0x01, UInt8(h.count >> 8), UInt8(h.count & 0xFF)] + h + body
    }

    /// Header JSON in the TypeScript `JSON.stringify` key order.
    public static func headerJSON(_ h: FrameHeader) -> String {
        var parts = [
            "\"v\":1",
            "\"hostId\":\(jsonString(h.hostId))",
            "\"deviceId\":\(jsonString(h.deviceId))",
            "\"frameType\":\"\(h.frameType.rawValue)\"",
            "\"holdable\":\(h.holdable)",
        ]
        if let c = h.commandId { parts.append("\"commandId\":\(jsonString(c))") }
        if let d = h.dedupeKey { parts.append("\"dedupeKey\":\(jsonString(d))") }
        return "{" + parts.joined(separator: ",") + "}"
    }

    static func jsonString(_ s: String) -> String {
        var out = "\""
        for scalar in s.unicodeScalars {
            switch scalar {
            case "\"": out += "\\\""
            case "\\": out += "\\\\"
            case "\n": out += "\\n"
            case "\r": out += "\\r"
            case "\t": out += "\\t"
            case _ where scalar.value < 0x20: out += String(format: "\\u%04x", scalar.value)
            default: out.unicodeScalars.append(scalar)
            }
        }
        return out + "\""
    }

    // MARK: Sealed-envelope key schedule (AEAD itself runs in Rust: XChaCha20 is not in CryptoKit)

    public enum Purpose: UInt8, Sendable {
        case phoneToHost = 1, hostToPhone = 2, localStorage = 3
        public var label: String {
            switch self {
            case .phoneToHost: "phone-to-host"
            case .hostToPhone: "host-to-phone"
            case .localStorage: "local-storage"
            }
        }
    }

    /// `HKDF-SHA256(ikm, salt "tamma-saqr/envelope/v1", info "tamma-saqr/v1/<purpose>\0host\0device\0" ‖ epoch_be32)`.
    public static func envelopeKey(ikm: SymmetricKey, purpose: Purpose, hostId: String, deviceId: String, epoch: UInt32) -> SymmetricKey {
        var info = Data("tamma-saqr/v1/\(purpose.label)".utf8)
        info.append(0)
        info.append(contentsOf: Array(hostId.utf8))
        info.append(0)
        info.append(contentsOf: Array(deviceId.utf8))
        info.append(0)
        info.append(contentsOf: epoch.bigEndianBytes)
        return HKDF<SHA256>.deriveKey(inputKeyMaterial: ikm, salt: Data("tamma-saqr/envelope/v1".utf8), info: info, outputByteCount: 32)
    }

    /// The sealed-envelope AAD binding header, purpose, epoch and expiry.
    public static func sealedAAD(headerBytes: [UInt8], purpose: Purpose, epoch: UInt32, expiresAtMs: UInt64) -> [UInt8] {
        Array("tamma-saqr/sealed/v1".utf8) + [0, purpose.rawValue] + epoch.bigEndianBytes + expiresAtMs.bigEndianBytes
            + [UInt8(headerBytes.count >> 8), UInt8(headerBytes.count & 0xFF)] + headerBytes
    }

    // MARK: Fingerprints

    public static func b64url(_ bytes: some Sequence<UInt8>) -> String {
        Data(bytes).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    public static func b64urlDecode(_ s: String) -> [UInt8]? {
        var t = s.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        while t.count % 4 != 0 { t += "=" }
        return Data(base64Encoded: t).map(Array.init)
    }

    public static func fingerprint(_ publicKey: [UInt8]) -> String { b64url(SHA256.hash(data: Data(publicKey))) }

    /// RFC 7638 thumbprint of an Ed25519 key.
    public static func jwkThumbprint(_ publicKey: [UInt8]) -> String {
        b64url(SHA256.hash(data: Data("{\"crv\":\"Ed25519\",\"kty\":\"OKP\",\"x\":\"\(b64url(publicKey))\"}".utf8)))
    }
}

extension FixedWidthInteger {
    var bigEndianBytes: [UInt8] { withUnsafeBytes(of: bigEndian, Array.init) }
}

/// Lists the top-level keys of a JSON object in document order, duplicates preserved, so a
/// payload smuggling a second `wakeCode` (which `JSONSerialization` would silently collapse)
/// is detected. Returns `nil` when the text is not a single JSON object.
enum JSONKeyScanner {
    static func topLevelKeys(_ json: String) -> [String]? {
        guard (try? JSONSerialization.jsonObject(with: Data(json.utf8))) is [String: Any] else { return nil }
        var keys: [String] = []
        var depth = 0
        var inString = false
        var escaped = false
        var current = ""
        var expectingKey = false
        for ch in json {
            if inString {
                if escaped { escaped = false; current.append(ch); continue }
                if ch == "\\" { escaped = true; current.append(ch); continue }
                if ch == "\"" {
                    inString = false
                    if depth == 1 && expectingKey { keys.append(current); expectingKey = false }
                    continue
                }
                current.append(ch)
                continue
            }
            switch ch {
            case "\"":
                inString = true
                current = ""
            case "{", "[":
                depth += 1
                if depth == 1 && ch == "{" { expectingKey = true }
            case "}", "]":
                depth -= 1
            case ",":
                if depth == 1 { expectingKey = true }
            case ":":
                if depth == 1 { expectingKey = false }
            default:
                break
            }
        }
        return keys
    }
}
