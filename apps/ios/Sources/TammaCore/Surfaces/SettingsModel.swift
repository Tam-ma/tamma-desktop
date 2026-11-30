import Foundation
import Observation
import Darwin

public struct QuietHours: Sendable, Equatable, Codable {
    public var enabled: Bool
    /// Minutes after local midnight.
    public var startMinute: Int
    public var endMinute: Int

    public init(enabled: Bool, startMinute: Int, endMinute: Int) {
        self.enabled = enabled
        self.startMinute = startMinute
        self.endMinute = endMinute
    }

    public static let off = QuietHours(enabled: false, startMinute: 22 * 60, endMinute: 7 * 60)

    /// Handles windows that wrap midnight (22:00–07:00).
    public func contains(_ date: Date, calendar: Calendar = .current) -> Bool {
        guard enabled, startMinute != endMinute else { return false }
        let c = calendar.dateComponents([.hour, .minute], from: date)
        let m = (c.hour ?? 0) * 60 + (c.minute ?? 0)
        return startMinute < endMinute ? (m >= startMinute && m < endMinute) : (m >= startMinute || m < endMinute)
    }
}

public enum SpeechEngine: String, Sendable, CaseIterable, Codable {
    /// Apple Speech with `requiresOnDeviceRecognition` — audio never leaves the phone.
    case onDeviceApple
    case off
}

/// The relay privacy statement shown in Settings; versioned so a change is re-acknowledged.
public struct RelayPrivacyStatement: Sendable, Equatable {
    public var version: String
    public var effective: String
    public var points: [String]

    public static let current = RelayPrivacyStatement(
        version: "1.0",
        effective: "2026-11-01",
        points: [
            "Commands and replies are end-to-end encrypted between this phone and your workstation (Noise IK).",
            "The relay sees only routing metadata: host id, device id, frame type and a dedupe key.",
            "Offline commands are sealed with XChaCha20-Poly1305 and held for at most 24 hours.",
            "Push notifications carry only an opaque wake code — never content.",
            "There is no terminal access from this device.",
        ]
    )
}

/// Surface 5 — Settings & pairing.
@MainActor
@Observable
public final class SettingsModel {
    public enum SettingsError: Error, Equatable { case unknownDevice, nameMismatch }

    @ObservationIgnored public var scan: ((String) -> Void)?
    public var machine: String?
    public private(set) var computerName: String?
    public var transportIssue: CompanionIssue?

    /// Only names reported by the authenticated desktop are candidates for display.
    public func setComputerName(_ candidate: String?) {
        let name = candidate?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let dnsName = name.trimmingCharacters(in: CharacterSet(charactersIn: "."))
        var address = in_addr()
        guard !name.isEmpty, name.count <= 255, !name.contains(where: { $0.isNewline }),
              name.rangeOfCharacter(from: .controlCharacters) == nil,
              !name.contains(":"), !name.contains("/"), !name.contains("["),
              !dnsName.isEmpty, dnsName.lowercased() != "localhost", inet_aton(dnsName, &address) == 0,
              name != machine else { computerName = nil; return }
        computerName = name
    }
    public var pairing: PairingController
    public var devices: [PairedDevice]
    public var quietHours: QuietHours = .off
    public var speech: SpeechEngine = .onDeviceApple
    public private(set) var acknowledgedPrivacyVersion: String?
    @ObservationIgnored private let outbox: CommandOutbox

    public init(outbox: CommandOutbox, bridge: any SaqrBridge, devices: [PairedDevice] = []) {
        self.outbox = outbox
        self.pairing = PairingController(bridge: bridge)
        self.devices = devices
    }

    public var routeStatus: RouteStatus { outbox.routeStatus }
    public var queueItems: [QueueItem] { outbox.queue.ordered }

    /// Revocation requires typing the device's exact name (case-sensitive, trimmed).
    public func revoke(deviceId: String, typedName: String) throws {
        guard let d = devices.first(where: { $0.id == deviceId }) else { throw SettingsError.unknownDevice }
        guard typedName.trimmingCharacters(in: .whitespacesAndNewlines) == d.name else { throw SettingsError.nameMismatch }
        devices.removeAll { $0.id == deviceId }
    }

    public var privacyNeedsAcknowledgement: Bool { acknowledgedPrivacyVersion != RelayPrivacyStatement.current.version }

    public func acknowledgePrivacy() { acknowledgedPrivacyVersion = RelayPrivacyStatement.current.version }
}
