package app.tamma.companion.domain.surfaces

import app.tamma.companion.domain.contract.Clock
import app.tamma.companion.domain.contract.CommandGateway
import app.tamma.companion.domain.contract.CommandKind
import app.tamma.companion.domain.contract.CommandReceipt
import app.tamma.companion.domain.contract.OutgoingCommand
import app.tamma.companion.domain.contract.RouteKind
import app.tamma.companion.domain.contract.SendOutcome
import app.tamma.companion.domain.saqr.SaqrBridge
import app.tamma.companion.domain.saqr.SasTranscript

/**
 * Settings & Pairing: route indicator, QR + 4-char SAS pairing, typed-name
 * device revoke, quiet hours, on-device speech default, the offline queue
 * (see `OfflineQueue`), and the versioned relay privacy statement.
 */

public data class RouteIndicator(val route: RouteKind, val latencyMs: Int?, val generation: Long) {
    val label: String
        get() = when (route) {
            RouteKind.Offline -> "Offline — showing cached data"
            else -> "Connected via ${route.label}" + (latencyMs?.let { " · ${it} ms" } ?: "")
        }
    val online: Boolean get() = route != RouteKind.Offline
}

/** A route hint from the QR — untrusted until paired authentication succeeds over it. */
public data class RouteHint(val kind: RouteKind, val address: String)

/** Parsed pairing QR (D7-1 contract, identical to `apps/mobile/src/pairing/qr.ts`). */
public data class PairingQr(
    val hostId: String,
    val hostSigningFingerprint: String,
    val hostNoiseFingerprint: String,
    val invitation: String,
    val expiresAtMs: Long,
    val routeHints: List<RouteHint>,
)

public enum class QrParseError { NOT_A_PAIRING_CODE, UNSUPPORTED_VERSION, MALFORMED, EXPIRED }

public sealed interface QrParseResult {
    public data class Ok(val qr: PairingQr) : QrParseResult
    public data class Err(val error: QrParseError) : QrParseResult
}

/**
 * `tamma://pair?v=1&host=<hostId>&hfp=<b64url43>&nfp=<b64url43>&inv=<token>&exp=<unixMs>&r=lan:…,ts:…,relay:…`
 */
public object PairingQrParser {
    public const val PAIRING_TTL_MS: Long = 5L * 60 * 1000
    private const val PREFIX = "tamma://pair?"

    private fun b64(c: Char) = (c in 'A'..'Z') || (c in 'a'..'z') || (c in '0'..'9') || c == '_' || c == '-'

    private fun query(q: String): Map<String, String>? {
        val out = linkedMapOf<String, String>()
        for (part in q.split('&')) {
            if (part.isEmpty()) continue
            val eq = part.indexOf('=')
            if (eq <= 0) return null
            val key = try {
                java.net.URLDecoder.decode(part.substring(0, eq), "UTF-8")
            } catch (_: IllegalArgumentException) {
                return null
            }
            val value = try {
                java.net.URLDecoder.decode(part.substring(eq + 1), "UTF-8")
            } catch (_: IllegalArgumentException) {
                return null
            }
            if (key in out) return null // duplicated keys are ambiguous — refuse
            out[key] = value
        }
        return out
    }

    public fun parse(raw: String, nowMs: Long): QrParseResult {
        if (!raw.startsWith(PREFIX)) return QrParseResult.Err(QrParseError.NOT_A_PAIRING_CODE)
        val p = query(raw.removePrefix(PREFIX)) ?: return QrParseResult.Err(QrParseError.MALFORMED)
        if (p["v"] != "1") return QrParseResult.Err(QrParseError.UNSUPPORTED_VERSION)
        val host = p["host"].orEmpty()
        val hfp = p["hfp"].orEmpty()
        val nfp = p["nfp"].orEmpty()
        val inv = p["inv"].orEmpty()
        val exp = p["exp"]?.toLongOrNull()
        val malformed = QrParseResult.Err(QrParseError.MALFORMED)
        if (host.length !in 16..128 || !host.all(::b64)) return malformed
        if (hfp.length != 43 || !hfp.all(::b64) || nfp.length != 43 || !nfp.all(::b64)) return malformed
        if (inv.length !in 22..128 || !inv.all(::b64)) return malformed
        if (exp == null || exp - nowMs > PAIRING_TTL_MS + 60_000) return malformed
        if (exp <= nowMs) return QrParseResult.Err(QrParseError.EXPIRED)
        val hints = mutableListOf<RouteHint>()
        for (entry in p["r"].orEmpty().split(',')) {
            if (entry.isEmpty()) continue
            val colon = entry.indexOf(':')
            if (colon <= 0) return malformed
            val kind = when (entry.substring(0, colon)) {
                "lan" -> RouteKind.Lan
                "ts" -> RouteKind.Tailscale
                "cf" -> RouteKind.Tunnel
                "relay" -> RouteKind.Relay
                else -> return malformed
            }
            val address = entry.substring(colon + 1)
            if (address.isEmpty() || address.length > 256) return malformed
            hints += RouteHint(kind, address)
        }
        return QrParseResult.Ok(PairingQr(host, hfp, nfp, inv, exp, hints))
    }
}

public sealed interface PairingStage {
    public data object Idle : PairingStage
    public data class Scanned(val qr: PairingQr) : PairingStage

    /** Both screens show [sas]; the user types what the desktop shows. */
    public data class CompareSas(val qr: PairingQr, val sas: String, val attemptsLeft: Int) : PairingStage
    public data object AwaitingDesktopApproval : PairingStage
    public data object Paired : PairingStage
    public data class Failed(val reason: String) : PairingStage
}

public class PairingFlow(private val saqr: SaqrBridge) {
    public companion object {
        public const val MAX_SAS_ATTEMPTS: Int = 3
    }

    public var stage: PairingStage = PairingStage.Idle
        private set

    public fun scan(raw: String, nowMs: Long) {
        stage = when (val r = PairingQrParser.parse(raw, nowMs)) {
            is QrParseResult.Ok -> PairingStage.Scanned(r.qr)
            is QrParseResult.Err -> PairingStage.Failed(
                when (r.error) {
                    QrParseError.NOT_A_PAIRING_CODE -> "not a Tamma pairing code"
                    QrParseError.UNSUPPORTED_VERSION -> "this pairing code needs a newer app"
                    QrParseError.MALFORMED -> "this pairing code is damaged — show a fresh one on the desktop"
                    QrParseError.EXPIRED -> "this pairing code expired — show a fresh one on the desktop"
                },
            )
        }
    }

    /** After the provisional IK exchange, derive the SAS from the bound transcript. */
    public fun provisionalExchangeComplete(deviceJkt: String, deviceNoiseFingerprint: String, nonce: String) {
        val s = stage as? PairingStage.Scanned ?: return
        val sas = saqr.deriveSas(SasTranscript(s.qr.hostSigningFingerprint, s.qr.hostNoiseFingerprint, deviceJkt, deviceNoiseFingerprint, s.qr.invitation, nonce))
        stage = PairingStage.CompareSas(s.qr, sas, MAX_SAS_ATTEMPTS)
    }

    public fun confirmSas(typedFromDesktop: String) {
        val s = stage as? PairingStage.CompareSas ?: return
        stage = when {
            saqr.sasMatches(s.sas, typedFromDesktop) -> PairingStage.AwaitingDesktopApproval
            s.attemptsLeft > 1 -> s.copy(attemptsLeft = s.attemptsLeft - 1)
            else -> PairingStage.Failed("codes did not match — possible interception; pairing cancelled")
        }
    }

    public fun desktopApproved() {
        if (stage == PairingStage.AwaitingDesktopApproval) stage = PairingStage.Paired
    }

    public fun cancel() {
        stage = PairingStage.Idle
    }
}

public data class PairedDevice(val id: String, val label: String, val isThisDevice: Boolean, val lastSeenMs: Long)

public sealed interface RevokeResult {
    public data object ConfirmationMismatch : RevokeResult
    public data class Receipt(val receipt: CommandReceipt, val revokedSelf: Boolean) : RevokeResult
    public data class Unreachable(val reason: String) : RevokeResult
}

/** Quiet hours in minutes since local midnight; the window may wrap midnight. */
public data class QuietHours(val startMinute: Int, val endMinute: Int) {
    init {
        require(startMinute in 0 until 1440 && endMinute in 0 until 1440) { "minutes out of range" }
    }

    public fun contains(nowMs: Long, tzOffsetMinutes: Int): Boolean {
        val m = Clock.minuteOfDay(nowMs, tzOffsetMinutes)
        return if (startMinute <= endMinute) m in startMinute until endMinute else m >= startMinute || m < endMinute
    }
}

public data class NotificationPrefs(
    val quietHours: QuietHours? = null,
    /** Always-escalate decisions may break through quiet hours (opt-in). */
    val timeSensitiveEscalations: Boolean = false,
    val liveUpdates: Boolean = true,
)

/** Whether a wake-triggered notification is shown now, silently, or not at all. */
public enum class NotificationDelivery { Alert, Silent }

public object NotificationPolicy {
    public fun delivery(prefs: NotificationPrefs, alwaysEscalate: Boolean, nowMs: Long, tzOffsetMinutes: Int): NotificationDelivery {
        val quiet = prefs.quietHours?.contains(nowMs, tzOffsetMinutes) ?: false
        return when {
            !quiet -> NotificationDelivery.Alert
            alwaysEscalate && prefs.timeSensitiveEscalations -> NotificationDelivery.Alert
            else -> NotificationDelivery.Silent
        }
    }
}

/** Speech defaults: on-device transcription unless the user explicitly opts into cloud. */
public data class VoicePrefs(val cloudDictationOptIn: Boolean = false) {
    val engineLabel: String get() = if (cloudDictationOptIn) "Cloud dictation allowed" else "On-device transcription only"
}

/** Mirrors `packages/saqr-protocol/src/privacy.ts` (`GET /v1/privacy`). */
public object RelayPrivacyStatement {
    public const val VERSION: String = "1.0.0"
    public const val EFFECTIVE: String = "2026-11-28"
    public const val SUMMARY: String =
        "The relay passes end-to-end encrypted frames between your devices and your host. It can see timing, sizes and counts, but not what you send."
    public val CANNOT_SEE: List<String> = listOf(
        "Prompts, code, diffs, terminal output, file names or repository names.",
        "Approval decisions, comments or credentials.",
        "Notification text: wake triggers carry only an opaque wake code.",
    )
}

public class SettingsViewModel(
    private val gateway: CommandGateway,
    public val pairing: PairingFlow,
    devices: List<PairedDevice>,
) {
    public var devices: List<PairedDevice> = devices
        private set
    public var notifications: NotificationPrefs = NotificationPrefs()
        private set
    public var voice: VoicePrefs = VoicePrefs()
        private set

    public fun replaceDevices(next: List<PairedDevice>) {
        devices = next
    }

    public fun setQuietHours(q: QuietHours?) {
        notifications = notifications.copy(quietHours = q)
    }

    public fun setTimeSensitive(enabled: Boolean) {
        notifications = notifications.copy(timeSensitiveEscalations = enabled)
    }

    public fun setCloudDictation(optIn: Boolean) {
        voice = voice.copy(cloudDictationOptIn = optIn)
    }

    /** Typed-name confirmation, live-only. */
    public fun revoke(deviceId: String, typedName: String): RevokeResult {
        val device = devices.firstOrNull { it.id == deviceId } ?: return RevokeResult.ConfirmationMismatch
        if (typedName.trim() != device.label) return RevokeResult.ConfirmationMismatch
        if (!gateway.isOnline()) return RevokeResult.Unreachable("revocation needs a live connection to the workstation")
        return when (val outcome = gateway.send(OutgoingCommand(gateway.newCommandId(), CommandKind.DeviceRevoke, mapOf("deviceId" to device.id)))) {
            is SendOutcome.Receipt -> {
                if (outcome.receipt is CommandReceipt.Applied) devices = devices.filterNot { it.id == device.id }
                RevokeResult.Receipt(outcome.receipt, device.isThisDevice)
            }
            is SendOutcome.Held -> RevokeResult.Unreachable("held by relay")
            is SendOutcome.Unreachable -> RevokeResult.Unreachable(outcome.reason)
        }
    }
}
