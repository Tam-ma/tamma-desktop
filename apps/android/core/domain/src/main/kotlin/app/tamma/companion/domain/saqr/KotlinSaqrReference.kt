package app.tamma.companion.domain.saqr

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.intOrNull
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.security.GeneralSecurityException
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * Pure-Kotlin reference [SaqrBridge] (JCA only: SHA-256, HMAC-SHA256,
 * ChaCha20-Poly1305 + an HChaCha20 subkey step for XChaCha20-Poly1305).
 *
 * It exists so the protocol is testable on any JVM and so the JNI binding has
 * an oracle; production Android builds bind `crates/tamma-saqr-ffi` instead.
 */
public class KotlinSaqrReference(private val random: SecureRandom = SecureRandom()) : SaqrBridge {

    // -- SAS -------------------------------------------------------------------

    public fun canonicalTranscript(t: SasTranscript): String = listOf(
        "tamma-sas/v1",
        t.hostSigningFingerprint,
        t.hostNoiseFingerprint,
        t.deviceJkt,
        t.deviceNoiseFingerprint,
        t.invitation,
        t.nonce,
    ).joinToString("\n")

    override fun deriveSas(transcript: SasTranscript): String {
        val d = Bytes.sha256(canonicalTranscript(transcript).encodeToByteArray())
        val bits = (((d[0].toInt() and 0xff) shl 16) or ((d[1].toInt() and 0xff) shl 8) or (d[2].toInt() and 0xff)) ushr 4
        return buildString {
            for (i in SaqrConstants.SAS_LENGTH - 1 downTo 0) append(SaqrConstants.SAS_ALPHABET[(bits shr (i * 5)) and 31])
        }
    }

    /** Crockford normalisation without regexes: uppercase, drop whitespace/dashes, O→0, I/L→1. */
    public fun normalizeSas(input: String): String = buildString {
        for (ch in input.uppercase()) {
            when {
                ch.isWhitespace() || ch == '-' -> Unit
                ch == 'O' -> append('0')
                ch == 'I' || ch == 'L' -> append('1')
                else -> append(ch)
            }
        }
    }

    override fun sasMatches(expected: String, typed: String): Boolean {
        val a = normalizeSas(expected)
        val b = normalizeSas(typed)
        if (a.length != SaqrConstants.SAS_LENGTH || b.length != SaqrConstants.SAS_LENGTH) return false
        var diff = 0
        for (i in 0 until SaqrConstants.SAS_LENGTH) diff = diff or (a[i].code xor b[i].code)
        return diff == 0
    }

    override fun fingerprint(publicKey: ByteArray): String = Bytes.b64url(Bytes.sha256(publicKey))

    override fun jwkThumbprint(ed25519PublicKey: ByteArray): String {
        require(ed25519PublicKey.size == 32) { "Ed25519 public keys are 32 bytes" }
        val canonical = "{\"crv\":\"Ed25519\",\"kty\":\"OKP\",\"x\":\"${Bytes.b64url(ed25519PublicKey)}\"}"
        return Bytes.b64url(Bytes.sha256(canonical.encodeToByteArray()))
    }

    // -- Envelope v1 -----------------------------------------------------------

    override fun encodeHeader(header: FrameHeader): ByteArray = buildString {
        append("{\"v\":").append(header.v)
        append(",\"hostId\":").append(Bytes.jsonString(header.hostId))
        append(",\"deviceId\":").append(Bytes.jsonString(header.deviceId))
        append(",\"frameType\":").append(Bytes.jsonString(header.frameType.wire))
        append(",\"holdable\":").append(header.holdable)
        header.commandId?.let { append(",\"commandId\":").append(Bytes.jsonString(it)) }
        header.dedupeKey?.let { append(",\"dedupeKey\":").append(Bytes.jsonString(it)) }
        append('}')
    }.encodeToByteArray()

    override fun encodeEnvelope(header: FrameHeader, ciphertext: ByteArray): ByteArray {
        val h = encodeHeader(header)
        require(h.isNotEmpty() && h.size <= SaqrConstants.MAX_HEADER_BYTES) { "envelope header out of bounds" }
        return byteArrayOf(MAGIC_T, MAGIC_R, SaqrConstants.PROTOCOL_VERSION.toByte(), (h.size ushr 8).toByte(), h.size.toByte()) + h + ciphertext
    }

    override fun decodeEnvelopeHeader(frame: ByteArray): HeaderResult {
        val bad = HeaderResult.Err(HeaderError.MALFORMED_FRAME)
        if (frame.size > SaqrConstants.MAX_FRAME_BYTES) return HeaderResult.Err(HeaderError.FRAME_TOO_LARGE)
        if (frame.size < PREFIX) return bad
        if (frame[0] != MAGIC_T || frame[1] != MAGIC_R || frame[2].toInt() != SaqrConstants.PROTOCOL_VERSION) return bad
        val len = ((frame[3].toInt() and 0xff) shl 8) or (frame[4].toInt() and 0xff)
        if (len == 0 || len > SaqrConstants.MAX_HEADER_BYTES || PREFIX + len > frame.size) return bad
        val text = try {
            Charsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT)
                .decode(ByteBuffer.wrap(frame, PREFIX, len)).toString()
        } catch (_: CharacterCodingException) {
            return bad
        }
        val obj = try {
            Json.parseToJsonElement(text) as? JsonObject
        } catch (_: IllegalArgumentException) {
            null
        } ?: return bad
        return validateHeader(obj)
    }

    private fun validateHeader(o: JsonObject): HeaderResult {
        val bad = HeaderResult.Err(HeaderError.MALFORMED_FRAME)
        if (o.keys.any { it !in HEADER_KEYS }) return bad
        fun str(key: String): String? = (o[key] as? JsonPrimitive)?.takeIf { it.isString }?.content
        val v = (o["v"] as? JsonPrimitive)?.takeIf { !it.isString }?.intOrNull
        if (v != SaqrConstants.PROTOCOL_VERSION) return bad
        val hostId = str("hostId")?.takeIf { Handles.isHandle(it, 16, 128) } ?: return bad
        val deviceId = str("deviceId")?.takeIf { Handles.isHandle(it, 8, 128) } ?: return bad
        val frameType = str("frameType")?.let(FrameType::fromWire) ?: return bad
        val holdable = (o["holdable"] as? JsonPrimitive)?.takeIf { !it.isString }?.booleanOrNull ?: return bad
        val commandId = if ("commandId" in o) str("commandId")?.takeIf { Handles.isHandle(it, 8, 64) } ?: return bad else null
        val dedupeKey = if ("dedupeKey" in o) str("dedupeKey")?.takeIf { Handles.isDedupeKey(it) } ?: return bad else null
        if (holdable) {
            if (!frameType.holdable) return HeaderResult.Err(HeaderError.NOT_HOLDABLE)
            if (commandId == null && dedupeKey == null) return bad
        }
        return HeaderResult.Ok(FrameHeader(hostId, deviceId, frameType, holdable, commandId, dedupeKey))
    }

    // -- Sealed offline envelope v1 -------------------------------------------

    public fun envelopeKeyInfo(scope: SealedScope): ByteArray =
        "tamma-saqr/v1/${scope.purpose.wire}\u0000${scope.hostId}\u0000${scope.deviceId}\u0000".encodeToByteArray() + Bytes.u32be(scope.epoch)

    override fun deriveEnvelopeKey(secret: ByteArray, scope: SealedScope): ByteArray =
        Bytes.hkdfSha256(secret, "tamma-saqr/envelope/v1".encodeToByteArray(), envelopeKeyInfo(scope), 32)

    override fun sealedAad(headerBytes: ByteArray, purpose: SealedPurpose, epoch: Long, expiresAtMs: Long): ByteArray =
        "tamma-saqr/sealed/v1\u0000".encodeToByteArray() +
            byteArrayOf(purpose.code.toByte()) +
            Bytes.u32be(epoch) +
            Bytes.u64be(expiresAtMs) +
            byteArrayOf((headerBytes.size ushr 8).toByte(), headerBytes.size.toByte()) +
            headerBytes

    override fun sealEnvelope(input: SealInput): ByteArray {
        val nonce = input.nonce ?: ByteArray(SaqrConstants.SEALED_NONCE_BYTES).also(random::nextBytes)
        require(nonce.size == SaqrConstants.SEALED_NONCE_BYTES) { "XChaCha20 nonces are 24 bytes" }
        val headerBytes = encodeHeader(input.header)
        val key = deriveEnvelopeKey(input.secret, SealedScope(input.purpose, input.header.hostId, input.header.deviceId, input.epoch))
        val ct = XChaCha20Poly1305.seal(key, nonce, input.plaintext, sealedAad(headerBytes, input.purpose, input.epoch, input.expiresAtMs))
        val body = byteArrayOf(MAGIC_T, MAGIC_S, SEALED_VERSION, input.purpose.code.toByte()) +
            Bytes.u32be(input.epoch) + Bytes.u64be(input.expiresAtMs) + nonce + ct
        return encodeEnvelope(input.header, body)
    }

    override fun openEnvelope(secret: ByteArray, frame: ByteArray, nowMs: Long, expectedPurpose: SealedPurpose): OpenResult {
        val header = when (val h = decodeEnvelopeHeader(frame)) {
            is HeaderResult.Err -> return OpenResult.Err(OpenError.valueOf(h.code.name))
            is HeaderResult.Ok -> h.header
        }
        val len = ((frame[3].toInt() and 0xff) shl 8) or (frame[4].toInt() and 0xff)
        val headerBytes = frame.copyOfRange(PREFIX, PREFIX + len)
        val body = frame.copyOfRange(PREFIX + len, frame.size)
        val malformed = OpenResult.Err(OpenError.ENVELOPE_MALFORMED)
        if (body.size < SaqrConstants.SEALED_PREFIX_BYTES + SaqrConstants.TAG_BYTES) return malformed
        if (body[0] != MAGIC_T || body[1] != MAGIC_S || body[2] != SEALED_VERSION) return malformed
        val purpose = SealedPurpose.fromCode(body[3].toInt()) ?: return malformed
        // Direction binding: never derive a key for a purpose the caller did not expect.
        if (purpose != expectedPurpose) return OpenResult.Err(OpenError.ENVELOPE_PURPOSE_MISMATCH)
        val buf = ByteBuffer.wrap(body)
        val epoch = buf.getInt(4).toLong() and 0xffffffffL
        val expires = buf.getLong(8)
        if (expires < 0) return malformed
        if (expires <= nowMs) return OpenResult.Err(OpenError.ENVELOPE_EXPIRED)
        if (expires - nowMs > SaqrConstants.MAX_ENVELOPE_TTL_MS) return malformed
        val key = deriveEnvelopeKey(secret, SealedScope(purpose, header.hostId, header.deviceId, epoch))
        val nonce = body.copyOfRange(16, 40)
        val ct = body.copyOfRange(40, body.size)
        return try {
            val pt = XChaCha20Poly1305.open(key, nonce, ct, sealedAad(headerBytes, purpose, epoch, expires))
            OpenResult.Ok(pt, header, purpose, epoch, expires)
        } catch (_: GeneralSecurityException) {
            OpenResult.Err(OpenError.ENVELOPE_AUTH_FAILED)
        }
    }

    private companion object {
        const val PREFIX = 5
        const val MAGIC_T: Byte = 0x54
        const val MAGIC_R: Byte = 0x52
        const val MAGIC_S: Byte = 0x53
        const val SEALED_VERSION: Byte = 1
        val HEADER_KEYS = setOf("v", "hostId", "deviceId", "frameType", "holdable", "commandId", "dedupeKey")
    }
}

/** Opaque routing-handle validation without regexes. */
internal object Handles {
    private fun base(c: Char) = (c in 'A'..'Z') || (c in 'a'..'z') || (c in '0'..'9') || c == '_' || c == '-'

    fun isHandle(s: String, min: Int, max: Int): Boolean = s.length in min..max && s.all(::base)

    fun isDedupeKey(s: String): Boolean = s.length in 8..128 && s.all { base(it) || it == '.' || it == ':' }

    fun isWakeCode(s: String): Boolean = isHandle(s, 8, 64)
}

/** XChaCha20-Poly1305 = HChaCha20 subkey + IETF ChaCha20-Poly1305 (JCA, Java 11+ / Android 28+). */
internal object XChaCha20Poly1305 {
    private const val TRANSFORMATION = "ChaCha20-Poly1305"

    fun seal(key: ByteArray, nonce: ByteArray, plaintext: ByteArray, aad: ByteArray): ByteArray =
        cipher(Cipher.ENCRYPT_MODE, key, nonce, aad).doFinal(plaintext)

    fun open(key: ByteArray, nonce: ByteArray, ciphertext: ByteArray, aad: ByteArray): ByteArray =
        cipher(Cipher.DECRYPT_MODE, key, nonce, aad).doFinal(ciphertext)

    private fun cipher(mode: Int, key: ByteArray, nonce: ByteArray, aad: ByteArray): Cipher {
        require(key.size == 32 && nonce.size == 24) { "XChaCha20-Poly1305 needs a 32-byte key and 24-byte nonce" }
        val subkey = hChaCha20(key, nonce.copyOfRange(0, 16))
        val iv = ByteArray(4) + nonce.copyOfRange(16, 24)
        return Cipher.getInstance(TRANSFORMATION).apply {
            init(mode, SecretKeySpec(subkey, "ChaCha20"), IvParameterSpec(iv))
            updateAAD(aad)
        }
    }

    /** RFC draft-irtf-cfrg-xchacha §2.2. */
    fun hChaCha20(key: ByteArray, nonce16: ByteArray): ByteArray {
        val s = IntArray(16)
        s[0] = 0x61707865
        s[1] = 0x3320646e
        s[2] = 0x79622d32
        s[3] = 0x6b206574
        for (i in 0 until 8) s[4 + i] = le32(key, i * 4)
        for (i in 0 until 4) s[12 + i] = le32(nonce16, i * 4)
        repeat(10) {
            qr(s, 0, 4, 8, 12); qr(s, 1, 5, 9, 13); qr(s, 2, 6, 10, 14); qr(s, 3, 7, 11, 15)
            qr(s, 0, 5, 10, 15); qr(s, 1, 6, 11, 12); qr(s, 2, 7, 8, 13); qr(s, 3, 4, 9, 14)
        }
        val out = ByteArray(32)
        intArrayOf(s[0], s[1], s[2], s[3], s[12], s[13], s[14], s[15]).forEachIndexed { i, w ->
            out[i * 4] = w.toByte()
            out[i * 4 + 1] = (w ushr 8).toByte()
            out[i * 4 + 2] = (w ushr 16).toByte()
            out[i * 4 + 3] = (w ushr 24).toByte()
        }
        return out
    }

    private fun le32(b: ByteArray, o: Int): Int =
        (b[o].toInt() and 0xff) or ((b[o + 1].toInt() and 0xff) shl 8) or ((b[o + 2].toInt() and 0xff) shl 16) or ((b[o + 3].toInt() and 0xff) shl 24)

    private fun qr(s: IntArray, a: Int, b: Int, c: Int, d: Int) {
        s[a] += s[b]; s[d] = (s[d] xor s[a]).rotateLeft(16)
        s[c] += s[d]; s[b] = (s[b] xor s[c]).rotateLeft(12)
        s[a] += s[b]; s[d] = (s[d] xor s[a]).rotateLeft(8)
        s[c] += s[d]; s[b] = (s[b] xor s[c]).rotateLeft(7)
    }
}

/** Byte helpers shared by the reference implementation and tests. */
public object Bytes {
    private const val B64URL = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"

    public fun sha256(data: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(data)

    public fun hmacSha256(key: ByteArray, data: ByteArray): ByteArray =
        Mac.getInstance("HmacSHA256").apply { init(SecretKeySpec(key, "HmacSHA256")) }.doFinal(data)

    /** RFC 5869 HKDF-SHA256. */
    public fun hkdfSha256(ikm: ByteArray, salt: ByteArray, info: ByteArray, length: Int): ByteArray {
        require(length in 1..255 * 32) { "HKDF length out of range" }
        val prk = hmacSha256(salt, ikm)
        val out = ByteArray(length)
        var t = ByteArray(0)
        var pos = 0
        var counter = 1
        while (pos < length) {
            t = hmacSha256(prk, t + info + byteArrayOf(counter.toByte()))
            val n = minOf(t.size, length - pos)
            t.copyInto(out, pos, 0, n)
            pos += n
            counter++
        }
        return out
    }

    public fun b64url(bytes: ByteArray): String = java.util.Base64.getUrlEncoder().withoutPadding().encodeToString(bytes)

    /** Strict unpadded base64url decoding (`null` on any other alphabet or a dangling sextet). */
    public fun b64urlDecode(input: String): ByteArray? {
        if (input.length % 4 == 1 || input.any { it !in B64URL }) return null
        return try {
            java.util.Base64.getUrlDecoder().decode(input)
        } catch (_: IllegalArgumentException) {
            null
        }
    }

    public fun hex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it.toInt() and 0xff) }

    public fun fromHex(hex: String): ByteArray {
        require(hex.length % 2 == 0 && hex.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }) { "invalid hex" }
        return ByteArray(hex.length / 2) { hex.substring(it * 2, it * 2 + 2).toInt(16).toByte() }
    }

    public fun u32be(v: Long): ByteArray {
        require(v in 0..0xffffffffL) { "u32 out of range" }
        return ByteBuffer.allocate(4).putInt(v.toInt()).array()
    }

    public fun u64be(v: Long): ByteArray {
        require(v >= 0) { "u64 out of range" }
        return ByteBuffer.allocate(8).putLong(v).array()
    }

    /** `JSON.stringify` for a string (escapes `"`, `\` and control characters only). */
    public fun jsonString(s: String): String = buildString {
        append('"')
        for (c in s) {
            when (c) {
                '"' -> append("\\\"")
                '\\' -> append("\\\\")
                '\b' -> append("\\b")
                '\u000C' -> append("\\f")
                '\n' -> append("\\n")
                '\r' -> append("\\r")
                '\t' -> append("\\t")
                else -> if (c < ' ') append("\\u%04x".format(c.code)) else append(c)
            }
        }
        append('"')
    }
}
