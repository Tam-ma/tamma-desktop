package app.tamma.companion.domain.transport

import app.tamma.companion.domain.saqr.FrameHeader
import app.tamma.companion.domain.saqr.FrameType
import app.tamma.companion.domain.saqr.HeaderResult
import app.tamma.companion.domain.saqr.SaqrBridge
import app.tamma.companion.domain.saqr.SaqrConstants
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull
import java.net.URI
import java.net.URLEncoder
import java.security.MessageDigest
import java.util.Base64

/**
 * Mobile transport v1 wire helpers matching `docs/spec/MOBILE-TRANSPORT.md`.
 *
 * - Binary operations: 1-byte op prefix (`0x01`–`0x04`, error `0xFF`) + payload, <= 1 MiB.
 * - Relay URLs: query parameters (`role=device&deviceId=...`, `role=pairing&pairingHandle=...`),
 *   DPoP `htu` derivation, and `encode_relay_envelope` / `decode_relay_envelope` framing.
 * - Relay control text messages (`hello`, `error`, `hold.receipt`, `pairing.approved`, `pong`).
 */
public object SaqrWire {
    public const val OP_HOST_BUNDLE: Byte = 0x01
    public const val OP_PAIRING: Byte = 0x02
    public const val OP_SESSION_OPEN: Byte = 0x03
    public const val OP_COMMAND: Byte = 0x04
    public const val OP_ERROR: Byte = 0xFF.toByte()

    public const val DEFAULT_RELAY_ORIGIN: String = "https://tamma-relay.tamma.workers.dev"
    public const val MDNS_SERVICE_TYPE: String = "_tamma-saqr._tcp."
    public const val MDNS_PATH: String = "/saqr"
    public const val MAX_WS_MESSAGE_BYTES: Int = SaqrConstants.MAX_FRAME_BYTES
    public const val RELAY_CLOSE_REVOKED: Int = 4003
    public const val RELAY_CLOSE_PAIRING_CLOSED: Int = 4004
    public const val RELAY_CLOSE_ALLOWLIST_STALE: Int = 4008
    public const val RELAY_CLOSE_SUPERSEDED: Int = 4001

    private val json: Json = Json { ignoreUnknownKeys = true }

    public fun encodeOp(op: Byte, payload: ByteArray = ByteArray(0)): ByteArray {
        val total = 1 + payload.size
        require(total <= MAX_WS_MESSAGE_BYTES) { "binary message exceeds 1 MiB limit ($total bytes)" }
        val out = ByteArray(total)
        out[0] = op
        payload.copyInto(out, destinationOffset = 1)
        return out
    }

    public fun decodeOp(frame: ByteArray): OpReply {
        if (frame.isEmpty()) return OpReply.Malformed("empty binary frame")
        if (frame.size > MAX_WS_MESSAGE_BYTES) return OpReply.Malformed("binary frame exceeds 1 MiB limit")
        val op = frame[0]
        val payload = frame.copyOfRange(1, frame.size)
        return if (op == OP_ERROR) {
            OpReply.Error(payload.toString(Charsets.US_ASCII).trim().ifEmpty { "SAQR.UNKNOWN_ERROR" })
        } else {
            OpReply.Ok(op, payload)
        }
    }

    /** Computes `base64url(SHA-256(UTF-8 invitation))` used as the relay `pairingHandle`. */
    public fun pairingHandle(invitation: String): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(invitation.toByteArray(Charsets.UTF_8))
        return Base64.getUrlEncoder().withoutPadding().encodeToString(digest)
    }

    /** Decodes base64url (with or without padding) into raw bytes. */
    public fun decodeBase64Url(value: String): ByteArray = Base64.getUrlDecoder().decode(value)

    /** Normalizes a relay URL into `wss://...` (or `ws://...` for explicit loopback/dev). */
    public fun toWebSocketUrl(url: String): String = when {
        url.startsWith("https://", ignoreCase = true) -> "wss://" + url.substring(8)
        url.startsWith("http://", ignoreCase = true) -> "ws://" + url.substring(7)
        else -> url
    }

    /** Builds the HTTPS `htu` (without query) required by relay DPoP verification. */
    public fun relayDpopHtu(relayConnectUrl: String): String {
        val withoutQuery = relayConnectUrl.substringBefore('?').substringBefore('#')
        return when {
            withoutQuery.startsWith("wss://", ignoreCase = true) -> "https://" + withoutQuery.substring(6)
            withoutQuery.startsWith("ws://", ignoreCase = true) -> "http://" + withoutQuery.substring(5)
            else -> withoutQuery
        }
    }

    /**
     * Extracts the relay routing host handle from `/v1/hosts/<handle>/connect`.
     * Per `MOBILE-TRANSPORT.md`, this handle may differ from the logical Noise `hostId`.
     */
    public fun extractRelayHostHandle(relayConnectUrl: String): String? {
        val uri = try {
            URI(relayConnectUrl)
        } catch (_: IllegalArgumentException) {
            return null
        }
        val segments = uri.path.orEmpty().split('/').filter { it.isNotEmpty() }
        // Expected: ["v1", "hosts", "<handle>", "connect"]
        val hostsIndex = segments.indexOf("hosts")
        if (hostsIndex < 0 || hostsIndex + 1 >= segments.size) return null
        return segments[hostsIndex + 1].takeIf { it.isNotBlank() }
    }

    /** Constructs the default relay connect URL for a given host handle. */
    public fun defaultRelayConnectUrl(hostHandle: String, origin: String = DEFAULT_RELAY_ORIGIN): String {
        val wsOrigin = toWebSocketUrl(origin.trimEnd('/'))
        return "$wsOrigin/v1/hosts/$hostHandle/connect"
    }

    public fun relayPairingUpgradeUrl(relayConnectUrl: String, pairingHandle: String): String {
        val base = toWebSocketUrl(relayConnectUrl).substringBefore('?')
        val encoded = URLEncoder.encode(pairingHandle, "UTF-8")
        return "$base?role=pairing&pairingHandle=$encoded"
    }

    public fun relayDeviceUpgradeUrl(relayConnectUrl: String, deviceId: String): String {
        val base = toWebSocketUrl(relayConnectUrl).substringBefore('?')
        val encoded = URLEncoder.encode(deviceId, "UTF-8")
        return "$base?role=device&deviceId=$encoded"
    }

    /** Wraps an op-prefixed live payload in a non-holdable v1 relay envelope. */
    public fun wrapRelayLive(
        bridge: SaqrBridge,
        relayHostHandle: String,
        deviceId: String,
        frameType: FrameType,
        opPayload: ByteArray,
    ): ByteArray {
        val header = FrameHeader(
            hostId = relayHostHandle,
            deviceId = deviceId,
            frameType = frameType,
            holdable = false,
        )
        return bridge.encodeEnvelope(header, opPayload)
    }

    /** Wraps a `seal_offline` payload in an outer holdable v1 relay envelope (`frameType=command`). */
    public fun wrapRelayOffline(
        bridge: SaqrBridge,
        relayHostHandle: String,
        deviceId: String,
        commandId: String,
        sealedPayload: ByteArray,
    ): ByteArray {
        val header = FrameHeader(
            hostId = relayHostHandle,
            deviceId = deviceId,
            frameType = FrameType.Command,
            holdable = true,
            commandId = commandId,
        )
        return bridge.encodeEnvelope(header, sealedPayload)
    }

    /** Decodes a v1 relay envelope, returning its validated header and raw body bytes. */
    public fun unwrapRelayEnvelope(bridge: SaqrBridge, frame: ByteArray): RelayEnvelopeResult {
        if (frame.size < 5) return RelayEnvelopeResult.Malformed("envelope too short")
        val headerRes = bridge.decodeEnvelopeHeader(frame)
        val header = when (headerRes) {
            is HeaderResult.Ok -> headerRes.header
            is HeaderResult.Err -> return RelayEnvelopeResult.Malformed(headerRes.code.name)
        }
        val headerLen = ((frame[3].toInt() and 0xFF) shl 8) or (frame[4].toInt() and 0xFF)
        val bodyOffset = 5 + headerLen
        if (bodyOffset > frame.size) return RelayEnvelopeResult.Malformed("truncated envelope body")
        return RelayEnvelopeResult.Ok(header, frame.copyOfRange(bodyOffset, frame.size))
    }

    /** Parses a relay text control frame (e.g. `hello`, `error`, `hold.receipt`, `pong`). */
    public fun parseRelayControl(text: String): RelayControlMessage {
        if (text == "pong") return RelayControlMessage.Pong
        val obj: JsonObject = try {
            json.parseToJsonElement(text).jsonObject
        } catch (_: Exception) {
            return RelayControlMessage.Unknown(text)
        }
        return when (obj["t"]?.jsonPrimitive?.content) {
            "hello" -> RelayControlMessage.Hello(
                role = obj["role"]?.jsonPrimitive?.content.orEmpty(),
                hostOnline = obj["hostOnline"]?.jsonPrimitive?.booleanOrNull ?: false,
                generation = obj["generation"]?.jsonPrimitive?.longOrNull,
            )
            "error" -> RelayControlMessage.Error(
                code = obj["code"]?.jsonPrimitive?.content ?: "INTERNAL",
                message = obj["message"]?.jsonPrimitive?.content ?: "relay error",
                commandId = obj["ref"]?.let { runCatching { it.jsonObject["commandId"]?.jsonPrimitive?.content }.getOrNull() },
                retryAfterMs = obj["retryAfterMs"]?.jsonPrimitive?.longOrNull,
            )
            "hold.receipt" -> RelayControlMessage.HoldReceipt(
                dedupeKey = obj["dedupeKey"]?.jsonPrimitive?.content.orEmpty(),
                commandId = obj["commandId"]?.jsonPrimitive?.content,
                state = obj["state"]?.jsonPrimitive?.content.orEmpty(),
                duplicate = obj["duplicate"]?.jsonPrimitive?.booleanOrNull ?: false,
                forwarded = obj["forwarded"]?.jsonPrimitive?.booleanOrNull ?: false,
                expiresAtMs = obj["expiresAt"]?.jsonPrimitive?.longOrNull ?: 0L,
                reason = obj["reason"]?.jsonPrimitive?.content,
                deliveryAttempts = obj["deliveryAttempts"]?.jsonPrimitive?.intOrNull ?: 0,
            )
            "pairing.approved" -> RelayControlMessage.PairingApproved(
                deviceId = obj["deviceId"]?.jsonPrimitive?.content.orEmpty(),
            )
            else -> RelayControlMessage.Unknown(text)
        }
    }

    /** Parses a signed host key bundle returned by Op `0x01`. */
    public fun parseHostKeyBundle(bytes: ByteArray): HostKeyBundleData? {
        val obj = try {
            json.parseToJsonElement(bytes.toString(Charsets.UTF_8)).jsonObject
        } catch (_: Exception) {
            return null
        }
        val v = obj["v"]?.jsonPrimitive?.intOrNull ?: return null
        val hostId = obj["hostId"]?.jsonPrimitive?.content ?: return null
        val signingKey = obj["signingKey"]?.jsonPrimitive?.content ?: return null
        val noiseKey = obj["noiseKey"]?.jsonPrimitive?.content ?: return null
        val signature = obj["signature"]?.jsonPrimitive?.content ?: return null
        return HostKeyBundleData(v, hostId, signingKey, noiseKey, signature)
    }

    /** True for Saqr/relay error codes that require stopping automatic reconnect. */
    public fun isTerminalAuthError(code: String): Boolean = when (code) {
        "DEVICE.REVOKED",
        "HOST_REVOKED",
        "DEVICE.REPAIR_REQUIRED",
        "PAIRING.HOST_BUNDLE_INVALID",
        "HOST_KEY_MISMATCH",
        "HOST_MISMATCH",
        -> true
        else -> false
    }

    /** True for transient errors expected while waiting for desktop pairing approval. */
    public fun isPendingApprovalError(code: String): Boolean = when (code) {
        "DEVICE.UNKNOWN",
        "DEVICE_UNKNOWN",
        "PAIRING.PENDING",
        "ALLOWLIST_STALE",
        "HOST_OFFLINE",
        -> true
        else -> false
    }
}

public sealed interface OpReply {
    public data class Ok(val op: Byte, val payload: ByteArray) : OpReply {
        override fun equals(other: Any?): Boolean =
            other is Ok && op == other.op && payload.contentEquals(other.payload)

        override fun hashCode(): Int = 31 * op.toInt() + payload.contentHashCode()
    }

    public data class Error(val code: String) : OpReply
    public data class Malformed(val reason: String) : OpReply
}

public sealed interface RelayEnvelopeResult {
    public data class Ok(val header: FrameHeader, val body: ByteArray) : RelayEnvelopeResult {
        override fun equals(other: Any?): Boolean =
            other is Ok && header == other.header && body.contentEquals(other.body)

        override fun hashCode(): Int = 31 * header.hashCode() + body.contentHashCode()
    }

    public data class Malformed(val reason: String) : RelayEnvelopeResult
}

public sealed interface RelayControlMessage {
    public data class Hello(val role: String, val hostOnline: Boolean, val generation: Long?) : RelayControlMessage
    public data class Error(val code: String, val message: String, val commandId: String?, val retryAfterMs: Long?) : RelayControlMessage
    public data class HoldReceipt(
        val dedupeKey: String,
        val commandId: String?,
        val state: String,
        val duplicate: Boolean,
        val forwarded: Boolean,
        val expiresAtMs: Long,
        val reason: String?,
        val deliveryAttempts: Int,
    ) : RelayControlMessage
    public data class PairingApproved(val deviceId: String) : RelayControlMessage
    public data object Pong : RelayControlMessage
    public data class Unknown(val raw: String) : RelayControlMessage
}

/** Public signed host key bundle returned by Op `0x01` and stored after verification. */
public data class HostKeyBundleData(
    val v: Int,
    val hostId: String,
    val signingKey: String,
    val noiseKey: String,
    val signature: String,
)
