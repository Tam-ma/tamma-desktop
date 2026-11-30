#if canImport(TammaSaqrFFI)
import Foundation
import TammaCore
import TammaSaqrFFI

private struct HostBundle: Codable {
    let v: UInt8
    let hostId, signingKey, noiseKey, signature: String
    var ffi: SaqrHostKeyBundle {
        .init(v: v, hostId: hostId, signingKey: signingKey, noiseKey: noiseKey, signature: signature)
    }
    func publicKey() throws -> Data {
        var text = noiseKey.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        while !text.count.isMultiple(of: 4) { text += "=" }
        guard let bytes = Data(base64Encoded: text), bytes.count == 32 else { throw URLError(.cannotDecodeContentData) }
        return bytes
    }
}

private struct SavedPair: Codable {
    let bundle: HostBundle
    let routes: [RouteHint]
    let deviceId: String
    let signingSeed, noiseSecret: Data
}

@MainActor
final class CompanionConnection {
    let store: CompanionStore
    var workflowThreads: [String: String] = [:]
    var pendingStop: (thread: String, id: String)?
    private let keychain: any SecureKeyStore
    private let queueDirectory: URL?
    private var runner: Task<Void, Never>?
    private var pushedPage: [String: Any]?
    private var resume = ResumeState()
    private var cursor: SaqrSyncCursor? { resume.cursor.map { .init(storeId: $0.storeId, seq: $0.seq) } }
    private var socket: GatewaySocket?
    private var session: SaqrNoiseSession?

    init(store: CompanionStore, keychain: any SecureKeyStore = SecureEnclaveKeyStore(), queueDirectory: URL? = nil) {
        self.keychain = keychain
        self.queueDirectory = queueDirectory
        self.store = store
        store.threads.desktopControlsPolicy = true
        store.workflows.stopThread = { [weak self] workflow, command in
            guard let self, let thread = workflowThreads[workflow], pendingStop == nil else { throw URLError(.resourceUnavailable) }
            pendingStop = (thread, command)
        }
        store.settings.scan = { [weak self] uri in self?.scan(uri) }
    }

    func start() {
        guard runner == nil else { return }
        do {
            guard let data = try keychain.load(label: "paired") else { return }
            let pair = try JSONDecoder().decode(SavedPair.self, from: data)
            let device = try SaqrDeviceKeys.restore(material: .init(deviceId: pair.deviceId, signingSeed: pair.signingSeed, noiseSecret: pair.noiseSecret))
            try loadQueue(for: pair.deviceId)
            store.settings.pairing.restored(host: pair.bundle.hostId)
            runner = Task { await self.connect(pair, device: device, expires: nil) }
        } catch { store.settings.transportIssue = .init(code: "APP.IDENTITY_LOCKED") }
    }

    private func loadQueue(for device: String) throws {
        let directory = try queueDirectory ?? FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        let file = directory.appendingPathComponent("outbox-" + device + ".json")
        if FileManager.default.fileExists(atPath: file.path) {
            store.outbox.restoreQueue(try OfflineQueue.restore(Data(contentsOf: file), now: Date()))
        } else { store.outbox.restoreQueue(OfflineQueue()) }
        store.outbox.saveQueue = { [weak self] queue in
            do { try queue.snapshot().write(to: file, options: [.atomic, .completeFileProtection]) }
            catch { self?.store.settings.transportIssue = .init(code: "APP.SAVE_FAILED") }
        }
    }

    private func scan(_ uri: String) {
        runner?.cancel()
        socket?.close()
        resume = ResumeState()
        store.outbox.routes.markAllDown()
        store.settings.pairing.scan(uri, nowMs: MobileTransport.nowMs())
        guard case .scanned(let invite) = store.settings.pairing.phase else { return }
        let device = SaqrDeviceKeys.generate()
        runner = Task {
            do {
                let (bundle, sas) = try await MobileTransport.firstAvailable(invite.routes) { route in
                    let link = try GatewaySocket(route: route, device: device, invitation: invite.invitation)
                    defer { link.close() }
                    let bundle = try JSONDecoder().decode(HostBundle.self, from: await link.request(1))
                    let pairing = try SaqrPairingSession(device: device, qrUri: uri, bundle: bundle.ffi, label: "iOS companion", platform: "ios", nowMs: MobileTransport.nowMs())
                    let wire = try await link.request(2, pairing.requestMessage(nowMs: MobileTransport.nowMs()))
                    let data = Data(try pairing.readResponse(message: wire).utf8)
                    guard let response = try JSONSerialization.jsonObject(with: data) as? [String: Any],
                          response["t"] as? String == "pair.pending" else { throw URLError(.userAuthenticationRequired) }
                    return (bundle, pairing.sas())
                }
                try Task.checkCancellation()
                store.settings.pairing.verified(code: sas)
                while case .comparing = store.settings.pairing.phase {
                    guard MobileTransport.nowMs() < invite.expiresAtMs else { throw URLError(.timedOut) }
                    try await Task.sleep(for: .milliseconds(200))
                }
                guard case .awaitingHostApproval = store.settings.pairing.phase else { return }
                let material = device.exportForKeystore()
                let pair = SavedPair(bundle: bundle, routes: invite.routes, deviceId: material.deviceId,
                                     signingSeed: material.signingSeed, noiseSecret: material.noiseSecret)
                await connect(pair, device: device, expires: invite.expiresAtMs)
            } catch where !Task.isCancelled { store.settings.pairing.fail(issue(for: error).code) }
            catch {}
        }
    }

    private func issue(for error: any Error) -> CompanionIssue {
        if let ffi = error as? SaqrFfiError, case let .Refused(code, _) = ffi { return .init(code: code) }
        return CompanionIssue(error)
    }

    func updateComputerName(_ name: String?) {
        guard let hostID = store.settings.machine else { return }
        store.settings.setComputerName(name)
        let key = "computer-name." + hostID
        if UserDefaults.standard.string(forKey: key) != store.settings.computerName {
            UserDefaults.standard.set(store.settings.computerName, forKey: key)
        }
    }

    private func identifyMachine(_ pair: SavedPair) {
        store.settings.machine = pair.bundle.hostId
        store.settings.setComputerName(UserDefaults.standard.string(forKey: "computer-name." + pair.bundle.hostId))
    }

    private func connect(_ pair: SavedPair, device: SaqrDeviceKeys, expires: UInt64?) async {
        if expires == nil { identifyMachine(pair) }
        let discovery = DesktopDiscovery()
        if pair.routes.contains(where: { $0.kind == .lan }) { discovery.start(hostID: pair.bundle.hostId) }
        defer { discovery.stop() }
        var deadline = expires
        var delay = 1
        while !Task.isCancelled {
            if let deadline, MobileTransport.nowMs() >= deadline { store.settings.pairing.fail("PAIRING.INVITATION_EXPIRED"); return }
            do {
                var candidates = pair.routes
                if let found = discovery.hint, !candidates.contains(found) { candidates.insert(found, at: 0) }
                let (route, link, noise) = try await MobileTransport.firstAvailable(candidates) { route in
                    let link = try GatewaySocket(route: route, device: device)
                    do {
                        let noise = try SaqrNoiseSession.open(device: device, hostId: pair.bundle.hostId,
                            hostNoisePublic: pair.bundle.publicKey(), nowMs: MobileTransport.nowMs(), resume: self.cursor)
                        _ = try noise.finish(message: await link.request(3, noise.handshakeMessage()))
                        return (route, link, noise)
                    } catch { link.close(); throw error }
                }
                defer { link.close(); noise.close() }
                try Task.checkCancellation()
                if let deadline, MobileTransport.nowMs() >= deadline { throw URLError(.timedOut) }
                if deadline != nil {
                    try loadQueue(for: pair.deviceId)
                    try keychain.save(JSONEncoder().encode(pair), label: "paired")
                    store.settings.pairing.hostApproved()
                    deadline = nil
                }
                identifyMachine(pair)
                socket = link
                session = noise
                store.outbox.routes.configure(route.kind, address: route.address)
                store.outbox.routes.report(route.kind, healthy: true)
                store.settings.transportIssue = nil
                delay = 1
                try await synchronize(deviceID: pair.deviceId)
            } catch {
                guard !Task.isCancelled else { return }
                store.outbox.routes.markAllDown()
                pendingStop = nil
                session = nil
                socket = nil
                store.settings.transportIssue = issue(for: error)
                if let error = error as? SaqrError, ["DEVICE.REVOKED", "DEVICE.GENERATION_FENCED", "DEVICE.REPAIR_REQUIRED", "DEVICE.KEY_MISMATCH", "DPOP.KEY_MISMATCH", "PAIRING.KEY_MISMATCH"].contains(error.code) {
                    store.settings.pairing.fail(error.code)
                    return
                }
                try? await Task.sleep(for: .seconds(delay))
                delay = min(deadline == nil ? 30 : 5, delay * 2)
            }
        }
    }

    func rpc(_ method: String, params: [String: Any] = [:], id: String = MobileTransport.commandID()) async throws -> [String: Any] {
        guard let socket, let session else { throw URLError(.notConnectedToInternet) }
        let json = try JSONSerialization.data(withJSONObject: params)
        let frame = try session.command(method: method, paramsJson: String(decoding: json, as: UTF8.self), commandId: id, nowMs: MobileTransport.nowMs())
        let wire = try await socket.request(4, frame) { [weak self] event in
            let plain = try session.readReply(wire: event, nowMs: MobileTransport.nowMs())
            try await self?.receiveEvent(plain)
        }
        let response = try session.readReply(wire: wire, nowMs: MobileTransport.nowMs())
        guard let receipt = try JSONSerialization.jsonObject(with: Data(response.utf8)) as? [String: Any],
              receipt["commandId"] as? String == id, receipt["status"] as? String == "committed",
              let result = receipt["result"] as? [String: Any] else { throw URLError(.badServerResponse) }
        return result
    }

    private func receiveEvent(_ json: String) throws {
        guard let receipt = try JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any],
              receipt["status"] as? String == "committed", let page = receipt["result"] as? [String: Any] else {
            throw URLError(.cannotParseResponse)
        }
        // Each refresh replaces the screen snapshots. Coalesce notifications to the newest watermark.
        pushedPage = page
    }

    private func synchronize(deviceID: String) async throws {
        var selection: [String?] = []
        pushedPage = nil
        var refresh = true
        while !Task.isCancelled {
            try await drainQueue()
            let event: [String: Any]
            if refresh {
                event = try await rpc("events.resume", params: ["storeId": cursor?.storeId ?? "", "after_seq": cursor?.seq ?? 0, "subscribe": true])
            } else {
                // Read buffered push frames in Noise nonce order while checking host liveness.
                _ = try await rpc("remote.ping")
                event = pushedPage ?? ["storeId": cursor?.storeId ?? "", "seq": cursor?.seq ?? 0, "snapshot": false, "events": []]
                pushedPage = nil
            }
            guard let id = event["storeId"] as? String, let seq = event["seq"] as? UInt64,
                  let snapshot = event["snapshot"] as? Bool, let events = event["events"] as? [Any] else {
                throw URLError(.cannotParseResponse)
            }
            if refresh || resume.requiresRefresh(storeID: id, snapshot: snapshot, hasEvents: !events.isEmpty) {
                try await refreshSurfaces(deviceID: deviceID)
                selection = []
                refresh = false
            }
            let current = [store.threads.selectedThreadId, store.workflows.selectedWorkflowId]
            if selection != current { try await refreshDetails(); selection = current }
            try resume.applied(storeID: id, sequence: seq, snapshot: snapshot)
            try await Task.sleep(for: .seconds(2))
        }
    }
}
#endif
