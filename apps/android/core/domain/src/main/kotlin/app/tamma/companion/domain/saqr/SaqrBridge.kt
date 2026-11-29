package app.tamma.companion.domain.saqr

/**
 * The Saqr endpoint surface the Android companion needs, shaped like the
 * UniFFI bindings for `crates/tamma-saqr-ffi` (records as data classes,
 * fallible calls as typed results, byte strings as `ByteArray`) so the JNI
 * binding can implement this interface 1:1.
 *
 * [KotlinSaqrReference] is the pure-Kotlin implementation verified byte-for-byte
 * against `packages/saqr-protocol/fixtures/saqr-vectors.v1.json` — the same
 * vectors that pin the Rust crate and the TypeScript package.
 */
public interface SaqrBridge {
    /** 4-char Crockford SAS from the pairing transcript (top 20 bits of SHA-256). */
    public fun deriveSas(transcript: SasTranscript): String

    /** Constant-time comparison of a typed SAS (O→0, I/L→1, spaces/dashes ignored). */
    public fun sasMatches(expected: String, typed: String): Boolean

    /** base64url(SHA-256(public key)). */
    public fun fingerprint(publicKey: ByteArray): String

    /** RFC 7638 thumbprint of an Ed25519 OKP JWK. */
    public fun jwkThumbprint(ed25519PublicKey: ByteArray): String

    /** Canonical routing-header bytes (fixed key order). */
    public fun encodeHeader(header: FrameHeader): ByteArray

    /** Envelope v1: "TR" ‖ v1 ‖ u16be(len) ‖ header ‖ ciphertext. */
    public fun encodeEnvelope(header: FrameHeader, ciphertext: ByteArray): ByteArray

    public fun decodeEnvelopeHeader(frame: ByteArray): HeaderResult

    /** HKDF-SHA256 scoped envelope key (32 bytes). */
    public fun deriveEnvelopeKey(secret: ByteArray, scope: SealedScope): ByteArray

    public fun sealedAad(headerBytes: ByteArray, purpose: SealedPurpose, epoch: Long, expiresAtMs: Long): ByteArray

    public fun sealEnvelope(input: SealInput): ByteArray

    /**
     * Opens a sealed frame. [expectedPurpose] binds the direction: a frame whose
     * purpose byte differs (e.g. a phone-to-host frame reflected back to the
     * phone) is refused before any key is derived.
     */
    public fun openEnvelope(secret: ByteArray, frame: ByteArray, nowMs: Long, expectedPurpose: SealedPurpose): OpenResult
}

public data class SasTranscript(
    val hostSigningFingerprint: String,
    val hostNoiseFingerprint: String,
    val deviceJkt: String,
    val deviceNoiseFingerprint: String,
    val invitation: String,
    val nonce: String,
)

public enum class FrameType(public val wire: String, public val holdable: Boolean) {
    Command("command", true),
    Prompt("prompt", true),
    Webhook("webhook", true),
    Response("response", false),
    Event("event", false),
    Stream("stream", false),
    Pairing("pairing", false),
    ;

    public companion object {
        public fun fromWire(wire: String): FrameType? = entries.firstOrNull { it.wire == wire }
    }
}

public data class FrameHeader(
    val hostId: String,
    val deviceId: String,
    val frameType: FrameType,
    val holdable: Boolean,
    val commandId: String? = null,
    val dedupeKey: String? = null,
) {
    val v: Int get() = SaqrConstants.PROTOCOL_VERSION
}

public enum class HeaderError { MALFORMED_FRAME, NOT_HOLDABLE, FRAME_TOO_LARGE }

public sealed interface HeaderResult {
    public data class Ok(val header: FrameHeader) : HeaderResult
    public data class Err(val code: HeaderError) : HeaderResult
}

public enum class SealedPurpose(public val wire: String, public val code: Int) {
    PhoneToHost("phone-to-host", 1),
    HostToPhone("host-to-phone", 2),
    LocalStorage("local-storage", 3),
    ;

    public companion object {
        public fun fromCode(code: Int): SealedPurpose? = entries.firstOrNull { it.code == code }
        public fun fromWire(wire: String): SealedPurpose? = entries.firstOrNull { it.wire == wire }
    }
}

public data class SealedScope(val purpose: SealedPurpose, val hostId: String, val deviceId: String, val epoch: Long)

public class SealInput(
    public val secret: ByteArray,
    public val header: FrameHeader,
    public val purpose: SealedPurpose,
    public val epoch: Long,
    public val expiresAtMs: Long,
    public val plaintext: ByteArray,
    /** Only for pinned vectors; production callers pass `null` (fresh random nonce). */
    public val nonce: ByteArray? = null,
)

public enum class OpenError { ENVELOPE_PURPOSE_MISMATCH, ENVELOPE_MALFORMED, ENVELOPE_EXPIRED, ENVELOPE_AUTH_FAILED, MALFORMED_FRAME, NOT_HOLDABLE, FRAME_TOO_LARGE }

public sealed interface OpenResult {
    public class Ok(public val plaintext: ByteArray, public val header: FrameHeader, public val purpose: SealedPurpose, public val epoch: Long, public val expiresAtMs: Long) : OpenResult
    public data class Err(val code: OpenError) : OpenResult
}

public object SaqrConstants {
    public const val PROTOCOL_VERSION: Int = 1
    public const val MAX_FRAME_BYTES: Int = 1024 * 1024
    public const val MAX_HEADER_BYTES: Int = 2 * 1024
    public const val SAS_ALPHABET: String = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"
    public const val SAS_LENGTH: Int = 4
    public const val SEALED_PREFIX_BYTES: Int = 40
    public const val SEALED_NONCE_BYTES: Int = 24
    public const val TAG_BYTES: Int = 16
    public const val MAX_ENVELOPE_TTL_MS: Long = 24L * 60 * 60 * 1000 + 5L * 60 * 1000
}
