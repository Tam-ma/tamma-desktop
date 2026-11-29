package app.tamma.companion.domain.saqr

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import java.io.File
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertTrue

/**
 * Cross-language parity: the Kotlin reference reproduces the shared vectors
 * (`packages/saqr-protocol/fixtures/saqr-vectors.v1.json`) byte-for-byte — the
 * same file that pins `crates/tamma-saqr` and `@tamma/saqr-protocol`.
 */
class SaqrVectorsTest {
    private val saqr: SaqrBridge = KotlinSaqrReference()
    private val ref = saqr as KotlinSaqrReference

    private val vectors: JsonObject by lazy {
        val path = requireNotNull(System.getProperty("tamma.saqrVectors")) { "tamma.saqrVectors system property not set" }
        Json.parseToJsonElement(File(path).readText()).jsonObject
    }

    private fun JsonObject.s(key: String) = getValue(key).jsonPrimitive.content
    private fun section(name: String) = vectors.getValue(name).jsonObject

    @Test
    fun `fixture is version 1`() {
        assertEquals(1, vectors.getValue("version").jsonPrimitive.int)
    }

    @Test
    fun `SAS - fingerprints, JWK thumbprint, canonical transcript and 4-char code`() {
        val v = section("sas")
        fun pub(k: String) = requireNotNull(Bytes.b64urlDecode(v.s(k)))
        assertEquals(v.s("hostSigningFingerprint"), saqr.fingerprint(pub("hostSigningPublic")))
        assertEquals(v.s("hostNoiseFingerprint"), saqr.fingerprint(pub("hostNoisePublic")))
        assertEquals(v.s("deviceNoiseFingerprint"), saqr.fingerprint(pub("deviceNoisePublic")))
        assertEquals(v.s("deviceJkt"), saqr.jwkThumbprint(pub("deviceSigningPublic")))

        val t = SasTranscript(v.s("hostSigningFingerprint"), v.s("hostNoiseFingerprint"), v.s("deviceJkt"), v.s("deviceNoiseFingerprint"), v.s("invitation"), v.s("nonce"))
        assertEquals(v.s("canonical"), ref.canonicalTranscript(t))
        assertEquals(v.s("sas"), saqr.deriveSas(t))
        assertEquals("2SGQ", saqr.deriveSas(t))
        assertTrue(saqr.deriveSas(t).all { it in SaqrConstants.SAS_ALPHABET })
        // A key-substitution attack yields a different code.
        assertFalse(saqr.deriveSas(t.copy(hostNoiseFingerprint = v.s("deviceNoiseFingerprint"))) == "2SGQ")
    }

    @Test
    fun `SAS typed entry - Crockford normalisation`() {
        assertTrue(saqr.sasMatches("2SGQ", "2sgq"))
        assertTrue(saqr.sasMatches("10A0", "IO-a 0"))
        assertFalse(saqr.sasMatches("2SGQ", "2SG"))
        assertFalse(saqr.sasMatches("2SGQ", "2SGR"))
    }

    @Test
    fun `DPoP - device JWK thumbprint matches the proof key`() {
        val v = section("dpop")
        assertEquals(v.s("jkt"), saqr.jwkThumbprint(requireNotNull(Bytes.b64urlDecode(v.s("devicePublic")))))
        assertEquals(section("sas").s("deviceJkt"), v.s("jkt"))
    }

    private fun header(h: JsonObject) = FrameHeader(
        hostId = h.s("hostId"),
        deviceId = h.s("deviceId"),
        frameType = requireNotNull(FrameType.fromWire(h.s("frameType"))),
        holdable = h.getValue("holdable").jsonPrimitive.boolean,
        commandId = h["commandId"]?.jsonPrimitive?.content,
        dedupeKey = h["dedupeKey"]?.jsonPrimitive?.content,
    )

    @Test
    fun `envelope v1 - canonical header JSON and framing are byte-identical`() {
        val v = section("envelope")
        val h = header(v.getValue("header").jsonObject)
        assertEquals(v.s("headerJson"), saqr.encodeHeader(h).decodeToString())
        val frame = saqr.encodeEnvelope(h, Bytes.fromHex(v.s("bodyHex")))
        assertEquals(v.s("frameHex"), Bytes.hex(frame))
        assertEquals(HeaderResult.Ok(h), saqr.decodeEnvelopeHeader(Bytes.fromHex(v.s("frameHex"))))
    }

    @Test
    fun `envelope v1 - malformed frames are refused`() {
        val good = Bytes.fromHex(section("envelope").s("frameHex"))
        val badMagic = good.copyOf().also { it[0] = 0 }
        assertEquals(HeaderResult.Err(HeaderError.MALFORMED_FRAME), saqr.decodeEnvelopeHeader(badMagic))
        assertEquals(HeaderResult.Err(HeaderError.MALFORMED_FRAME), saqr.decodeEnvelopeHeader(good.copyOf(4)))
        assertEquals(HeaderResult.Err(HeaderError.FRAME_TOO_LARGE), saqr.decodeEnvelopeHeader(ByteArray(SaqrConstants.MAX_FRAME_BYTES + 1)))
        val extraKey = """{"v":1,"hostId":"host_vector_0000000001","deviceId":"device_vector_01","frameType":"event","holdable":false,"text":"leak"}""".encodeToByteArray()
        assertEquals(HeaderResult.Err(HeaderError.MALFORMED_FRAME), saqr.decodeEnvelopeHeader(frameWith(extraKey)), "unknown header keys are refused")
        val holdStream = """{"v":1,"hostId":"host_vector_0000000001","deviceId":"device_vector_01","frameType":"stream","holdable":true,"commandId":"0194f6c2-7d3e"}""".encodeToByteArray()
        assertEquals(HeaderResult.Err(HeaderError.NOT_HOLDABLE), saqr.decodeEnvelopeHeader(frameWith(holdStream)))
    }

    private fun frameWith(header: ByteArray) =
        byteArrayOf(0x54, 0x52, 1, (header.size ushr 8).toByte(), header.size.toByte()) + header

    @Test
    fun `sealed v1 - HKDF key, AAD and full frame are byte-identical, and the plaintext opens`() {
        val v = section("sealed")
        val env = section("envelope")
        val h = header(env.getValue("header").jsonObject)
        val ikm = Bytes.fromHex(v.s("ikmHex"))
        val purpose = requireNotNull(SealedPurpose.fromWire(v.s("purpose")))
        val epoch = v.getValue("epoch").jsonPrimitive.long
        val expires = v.getValue("expiresAt").jsonPrimitive.long

        val okm = saqr.deriveEnvelopeKey(ikm, SealedScope(purpose, h.hostId, h.deviceId, epoch))
        assertEquals(v.s("okmHex"), Bytes.hex(okm))
        assertEquals(v.s("aadHex"), Bytes.hex(saqr.sealedAad(saqr.encodeHeader(h), purpose, epoch, expires)))

        val sealed = saqr.sealEnvelope(SealInput(ikm, h, purpose, epoch, expires, v.s("plaintext").encodeToByteArray(), Bytes.fromHex(v.s("nonceHex"))))
        assertEquals(v.s("frameHex"), Bytes.hex(sealed))

        val opened = saqr.openEnvelope(ikm, Bytes.fromHex(v.s("frameHex")), expires - 30_000, purpose)
        assertIs<OpenResult.Ok>(opened)
        assertEquals(v.s("plaintext"), opened.plaintext.decodeToString())
        assertEquals(h, opened.header)
        assertEquals(purpose, opened.purpose)
    }

    @Test
    fun `sealed v1 - tamper, expiry and wrong key are refused`() {
        val v = section("sealed")
        val ikm = Bytes.fromHex(v.s("ikmHex"))
        val frame = Bytes.fromHex(v.s("frameHex"))
        val expires = v.getValue("expiresAt").jsonPrimitive.long
        val tampered = frame.copyOf().also { it[it.size - 1] = (it[it.size - 1].toInt() xor 1).toByte() }
        assertEquals(OpenResult.Err(OpenError.ENVELOPE_AUTH_FAILED), saqr.openEnvelope(ikm, tampered, expires - 1, SealedPurpose.PhoneToHost))
        assertEquals(OpenResult.Err(OpenError.ENVELOPE_EXPIRED), saqr.openEnvelope(ikm, frame, expires, SealedPurpose.PhoneToHost))
        assertEquals(OpenResult.Err(OpenError.ENVELOPE_MALFORMED), saqr.openEnvelope(ikm, frame, expires - SaqrConstants.MAX_ENVELOPE_TTL_MS - 1, SealedPurpose.PhoneToHost))
        val wrongKey = ikm.copyOf().also { it[0] = (it[0].toInt() xor 0x80).toByte() }
        assertEquals(OpenResult.Err(OpenError.ENVELOPE_AUTH_FAILED), saqr.openEnvelope(wrongKey, frame, expires - 1, SealedPurpose.PhoneToHost))
    }

    @Test
    fun `sealed v1 - a frame reflected in the other direction is refused`() {
        val v = section("sealed")
        val ikm = Bytes.fromHex(v.s("ikmHex"))
        val frame = Bytes.fromHex(v.s("frameHex")) // purpose = phone-to-host
        val expires = v.getValue("expiresAt").jsonPrimitive.long
        assertEquals(OpenResult.Err(OpenError.ENVELOPE_PURPOSE_MISMATCH), saqr.openEnvelope(ikm, frame, expires - 1, SealedPurpose.HostToPhone))
        assertEquals(OpenResult.Err(OpenError.ENVELOPE_PURPOSE_MISMATCH), saqr.openEnvelope(ikm, frame, expires - 1, SealedPurpose.LocalStorage))
    }

    @Test
    fun `random-nonce seal round-trips`() {
        val env = section("envelope")
        val h = header(env.getValue("header").jsonObject)
        val secret = ByteArray(32) { it.toByte() }
        val a = saqr.sealEnvelope(SealInput(secret, h, SealedPurpose.PhoneToHost, 1, 2_000_000, "hi".encodeToByteArray()))
        val b = saqr.sealEnvelope(SealInput(secret, h, SealedPurpose.PhoneToHost, 1, 2_000_000, "hi".encodeToByteArray()))
        assertFalse(a.contentEquals(b), "fresh 192-bit nonce per encryption")
        val opened = saqr.openEnvelope(secret, a, 1_999_000, SealedPurpose.PhoneToHost)
        assertIs<OpenResult.Ok>(opened)
        assertContentEquals("hi".encodeToByteArray(), opened.plaintext)
    }

    @Test
    fun `HChaCha20 matches the draft-irtf-cfrg-xchacha test vector`() {
        val key = Bytes.fromHex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
        val nonce = Bytes.fromHex("000000090000004a0000000031415927")
        assertEquals(
            "82413b4227b27bfed30e42508a877d73a0f9e4d58a74a853c12ec41326d3ecdc",
            Bytes.hex(XChaCha20Poly1305.hChaCha20(key, nonce)),
        )
    }
}
