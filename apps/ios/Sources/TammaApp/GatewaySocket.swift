#if canImport(TammaSaqrFFI)
import CryptoKit
import Foundation
import TammaCore
import TammaSaqrFFI

final class GatewaySocket: Sendable {
    let task: URLSessionWebSocketTask
    let header: SaqrFrameHeader?

    init(route: RouteHint, device: SaqrDeviceKeys, invitation: String? = nil) throws {
        guard var url = URLComponents(string: route.address), ["ws", "wss"].contains(url.scheme),
              url.host != nil, url.user == nil, url.password == nil else { throw URLError(.badURL) }
        var proof: String?
        if route.kind == .relay {
            let path = url.path.split(separator: "/")
            guard url.scheme == "wss", path.count == 4, path[0] == "v1", path[1] == "hosts",
                  path[3] == "connect" else { throw URLError(.badURL) }
            url.query = nil
            url.scheme = "https"
            guard let target = url.string else { throw URLError(.badURL) }
            proof = buildDpopProof(device: device, claims: .init(htm: "GET", htu: target,
                nowMs: MobileTransport.nowMs(), jti: UUID().uuidString, nonce: nil, ath: nil))
            url.scheme = "wss"
            let identifier: String
            if let invitation {
                let digest = Data(SHA256.hash(data: Data(invitation.utf8))).base64EncodedString()
                    .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
                    .replacingOccurrences(of: "=", with: "")
                url.queryItems = [.init(name: "role", value: "pairing"), .init(name: "pairingHandle", value: digest)]
                identifier = device.jkt()
            } else {
                identifier = device.deviceId()
                url.queryItems = [.init(name: "role", value: "device"), .init(name: "deviceId", value: identifier)]
            }
            header = .init(v: 1, hostId: String(path[2]), deviceId: identifier,
                           frameType: invitation == nil ? .command : .pairing, holdable: false, commandId: nil, dedupeKey: nil)
        } else { header = nil }
        guard let endpoint = url.url else { throw URLError(.badURL) }
        var request = URLRequest(url: endpoint, timeoutInterval: 8)
        request.setValue(proof, forHTTPHeaderField: "DPoP")
        task = URLSession.shared.webSocketTask(with: request)
        task.maximumMessageSize = 1 << 20
        task.resume()
    }

    func close() { task.cancel(with: .goingAway, reason: nil) }

    func request(_ op: UInt8, _ payload: Data = Data(),
                 event: (@Sendable (Data) async throws -> Void)? = nil) async throws -> Data {
        try await MobileTransport.exchange(op, payload) { packet in
            let timeout = Task { [task] in
                try await Task.sleep(for: .seconds(10))
                task.cancel(with: .goingAway, reason: nil)
            }
            defer { timeout.cancel() }
            let wire = try header.map { try encodeRelayEnvelope(header: $0, body: packet) } ?? packet
            try await task.send(.data(wire))
            while true {
                switch try await task.receive() {
                case .data(let reply):
                    let body: Data
                    if let header {
                        let envelope = try decodeRelayEnvelope(frame: reply)
                        guard envelope.header.hostId == header.hostId, envelope.header.deviceId == header.deviceId,
                              [.pairing, .response, .event].contains(envelope.header.frameType) else { throw URLError(.badServerResponse) }
                        body = envelope.body
                    } else { body = reply }
                    if body.first == 5, let event {
                        try await event(Data(body.dropFirst()))
                        continue
                    }
                    return body
                case .string(let control):
                    let frame = try JSONSerialization.jsonObject(with: Data(control.utf8)) as? [String: Any]
                    guard header != nil, frame?["t"] as? String == "hello" else { throw URLError(.badServerResponse) }
                @unknown default: throw URLError(.badServerResponse)
                }
            }
        }
    }
}
#endif
