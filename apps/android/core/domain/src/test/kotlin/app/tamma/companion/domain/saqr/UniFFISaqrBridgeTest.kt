package app.tamma.companion.domain.saqr

import app.tamma.companion.domain.contract.ZeroPtyContract
import app.tamma.companion.domain.push.WakePushEvaluator
import app.tamma.companion.domain.push.WakeVerdict
import app.tamma.companion.domain.queue.QueueState
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import org.junit.jupiter.api.Assumptions.assumeTrue
import uniffi.tamma_saqr_ffi.SaqrDeviceKeys
import uniffi.tamma_saqr_ffi.SaqrDpopClaims
import uniffi.tamma_saqr_ffi.SaqrFfiException
import uniffi.tamma_saqr_ffi.SaqrQueueFailure
import uniffi.tamma_saqr_ffi.SaqrQueueFailureCode
import uniffi.tamma_saqr_ffi.SaqrQueueState
import uniffi.tamma_saqr_ffi.SaqrSasTranscript
import uniffi.tamma_saqr_ffi.SaqrSecretMaterial
import uniffi.tamma_saqr_ffi.SaqrSupersede
import uniffi.tamma_saqr_ffi.buildDpopProof
import uniffi.tamma_saqr_ffi.dpopAth
import uniffi.tamma_saqr_ffi.isPtyMethod
import uniffi.tamma_saqr_ffi.queueCanTransition
import uniffi.tamma_saqr_ffi.queueStateLabel
import uniffi.tamma_saqr_ffi.remoteMethodAllowlist
import uniffi.tamma_saqr_ffi.saqrHtu
import uniffi.tamma_saqr_ffi.sasCanonical
import java.io.File
import kotlin.test.BeforeTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertTrue
import kotlin.test.fail

/**
 * Live Kotlin → JNA → Rust parity: every call here crosses into the compiled
 * `tamma_saqr_ffi` library and is checked against the shared vectors
 * (`packages/saqr-protocol/fixtures/saqr-vectors.v1.json`) and, where both exist, against
 * [KotlinSaqrReference].
 *
 * Runs when the library is loadable (`TAMMA_SAQR_FFI_LIB_DIR` / `jna.library.path`). When a
 * directory was given, Gradle sets `tamma.saqrFfi.required` and a load failure fails the
 * build; otherwise the class is skipped and [NativeUnavailableFallbackTest] runs instead.
 */
class UniFFISaqrBridgeTest {
    private val ref = KotlinSaqrReference()

    private val saqr: UniFFISaqrBridge by lazy {
        UniFFISaqrBridge.loadOrNull() ?: run {
            if (System.getProperty("tamma.saqrFfi.required") == "true") {
                fail("tamma_saqr_ffi was required but did not load: ${UniFFISaqrBridge.unavailableReason}")
            }
            assumeTrue(false, "native tamma_saqr_ffi not built; set TAMMA_SAQR_FFI_LIB_DIR to run the live UniFFI parity test")
            error("unreachable")
        }
    }

    /** Skip (or, when required, fail) before any test touches the generated JNA bindings. */
    @BeforeTest
    fun requireNativeLibrary() {
        saqr
    }

    private val vectors: JsonObject by lazy {
        val path = requireNotNull(System.getProperty("tamma.saqrVectors")) { "tamma.saqrVectors system property not set" }
        Json.parseToJsonElement(File(path).readText()).jsonObject
    }

    private fun JsonObject.s(key: String) = getValue(key).jsonPrimitive.content
    private fun section(name: String) = vectors.getValue(name).jsonObject

    private fun vectorHeader() = section("envelope").getValue("header").jsonObject.let { h ->
        FrameHeader(
            hostId = h.s("hostId"),
            deviceId = h.s("deviceId"),
            frameType = requireNotNull(FrameType.fromWire(h.s("frameType"))),
            holdable = h.getValue("holdable").jsonPrimitive.boolean,
            commandId = h["commandId"]?.jsonPrimitive?.content,
            dedupeKey = h["dedupeKey"]?.jsonPrimitive?.content,
        )
    }

    /** Inputs are SHA-256("tamma-saqr-test-vector/<label>") (see the fixture's `derivation`). */
    private fun seed(label: String) = Bytes.sha256("tamma-saqr-test-vector/$label".encodeToByteArray())

    private fun vectorDevice(): SaqrDeviceKeys = SaqrDeviceKeys.restore(
        SaqrSecretMaterial(deviceId = "device_vector_01", signingSeed = seed("device-signing"), noiseSecret = seed("device-noise")),
    )

    private inline fun refusalCode(block: () -> Unit): String =
        assertFailsWith<SaqrFfiException.Refused> { block() }.code

    @Test
    fun `the live Rust core is loaded and preferred over the reference`() {
        assertTrue(UniFFISaqrBridge.isNativeAvailable)
        assertIs<UniFFISaqrBridge>(UniFFISaqrBridge.orReference())
        assertTrue(isPtyMethod("pty.write"))
    }

    @Test
    fun `SAS - 2SGQ, canonical transcript and Crockford entry cross the FFI`() {
        val v = section("sas")
        val t = SasTranscript(v.s("hostSigningFingerprint"), v.s("hostNoiseFingerprint"), v.s("deviceJkt"), v.s("deviceNoiseFingerprint"), v.s("invitation"), v.s("nonce"))
        assertEquals("2SGQ", saqr.deriveSas(t))
        assertEquals(v.s("sas"), saqr.deriveSas(t))
        assertEquals(ref.deriveSas(t), saqr.deriveSas(t))
        val ffiT = SaqrSasTranscript(t.hostSigningFingerprint, t.hostNoiseFingerprint, t.deviceJkt, t.deviceNoiseFingerprint, t.invitation, t.nonce)
        assertEquals(v.s("canonical"), sasCanonical(ffiT))
        assertFalse(saqr.deriveSas(t.copy(hostNoiseFingerprint = v.s("deviceNoiseFingerprint"))) == "2SGQ", "key substitution changes the SAS")
        assertTrue(saqr.sasMatches("2SGQ", "2sgq"))
        assertTrue(saqr.sasMatches("10A0", "IO-a 0"))
        assertFalse(saqr.sasMatches("2SGQ", "2SG"))
        assertFalse(saqr.sasMatches("2SGQ", "2SGR"))
    }

    @Test
    fun `device keys restored in Rust reproduce the pinned fingerprints and JKT`() {
        val v = section("sas")
        vectorDevice().use { d ->
            assertEquals(v.s("deviceJkt"), d.jkt())
            assertEquals(v.s("deviceNoiseFingerprint"), d.noiseFingerprint())
            assertEquals(v.s("deviceSigningPublic"), d.signingPublicB64url())
            assertEquals(v.s("deviceJkt"), saqr.jwkThumbprint(d.signingPublic()))
            assertEquals(v.s("deviceNoiseFingerprint"), saqr.fingerprint(d.noisePublic()))
        }
        assertFailsWith<IllegalArgumentException> { saqr.jwkThumbprint(ByteArray(31)) }
    }

    @Test
    fun `DPoP - the Rust-signed proof is byte-identical to the vector`() {
        val v = section("dpop")
        val segments = v.getValue("proofSegments").jsonArray.map { it.jsonPrimitive.content }
        assertEquals(v.s("ath"), dpopAth("vector-channel-binding".encodeToByteArray()))
        assertEquals(v.s("htu"), saqrHtu("host_vector_0000000001", "rpc"))
        val claims = SaqrDpopClaims(
            htm = v.s("htm"),
            htu = v.s("htu"),
            nowMs = v.getValue("nowMs").jsonPrimitive.long.toULong(),
            jti = v.s("jti"),
            nonce = v.s("nonce"),
            ath = v.s("ath"),
        )
        vectorDevice().use { d -> assertEquals(segments.joinToString("."), buildDpopProof(d, claims)) }
    }

    @Test
    fun `envelope v1 - Rust framing matches the vector and the reference`() {
        val v = section("envelope")
        val h = vectorHeader()
        assertEquals(v.s("headerJson"), saqr.encodeHeader(h).decodeToString())
        assertEquals(v.s("frameHex"), Bytes.hex(saqr.encodeEnvelope(h, Bytes.fromHex(v.s("bodyHex")))))
        assertEquals(HeaderResult.Ok(h), saqr.decodeEnvelopeHeader(Bytes.fromHex(v.s("frameHex"))))
    }

    @Test
    fun `envelope v1 - Rust refuses malformed frames with the reference's codes`() {
        val good = Bytes.fromHex(section("envelope").s("frameHex"))
        fun frameWith(header: String) = header.encodeToByteArray().let { byteArrayOf(0x54, 0x52, 1, (it.size ushr 8).toByte(), it.size.toByte()) + it }
        val cases = listOf(
            good.copyOf().also { it[0] = 0 },
            good.copyOf(4),
            ByteArray(SaqrConstants.MAX_FRAME_BYTES + 1),
            frameWith("""{"v":1,"hostId":"host_vector_0000000001","deviceId":"device_vector_01","frameType":"event","holdable":false,"text":"leak"}"""),
            frameWith("""{"v":1,"hostId":"host_vector_0000000001","deviceId":"device_vector_01","frameType":"stream","holdable":true,"commandId":"0194f6c2-7d3e"}"""),
        )
        for (frame in cases) {
            val native = saqr.decodeEnvelopeHeader(frame)
            assertIs<HeaderResult.Err>(native)
            assertEquals(ref.decodeEnvelopeHeader(frame), native)
        }
        assertEquals(HeaderResult.Err(HeaderError.NOT_HOLDABLE), saqr.decodeEnvelopeHeader(cases.last()))
        assertEquals(HeaderResult.Err(HeaderError.FRAME_TOO_LARGE), saqr.decodeEnvelopeHeader(cases[2]))
    }

    @Test
    fun `sealed v1 - Rust opens the pinned XChaCha20-Poly1305 frame`() {
        val v = section("sealed")
        val ikm = Bytes.fromHex(v.s("ikmHex"))
        assertContentEquals(seed("envelope-secret"), ikm)
        val purpose = requireNotNull(SealedPurpose.fromWire(v.s("purpose")))
        val expires = v.getValue("expiresAt").jsonPrimitive.long
        val opened = saqr.openEnvelope(ikm, Bytes.fromHex(v.s("frameHex")), expires - 30_000, purpose)
        assertIs<OpenResult.Ok>(opened)
        assertEquals(v.s("plaintext"), opened.plaintext.decodeToString())
        assertEquals(vectorHeader(), opened.header)
        assertEquals(purpose, opened.purpose)
        assertEquals(v.getValue("epoch").jsonPrimitive.long, opened.epoch)
        assertEquals(expires, opened.expiresAtMs)
        // The reference, sealing with the pinned nonce, produces the exact frame Rust just opened.
        val refFrame = ref.sealEnvelope(SealInput(ikm, vectorHeader(), purpose, opened.epoch, expires, v.s("plaintext").encodeToByteArray(), Bytes.fromHex(v.s("nonceHex"))))
        assertEquals(v.s("frameHex"), Bytes.hex(refFrame))
    }

    @Test
    fun `sealed v1 - a frame reflected in the other direction is refused before decryption`() {
        val v = section("sealed")
        val ikm = Bytes.fromHex(v.s("ikmHex"))
        val frame = Bytes.fromHex(v.s("frameHex")) // phone-to-host
        val expires = v.getValue("expiresAt").jsonPrimitive.long
        for (wrong in listOf(SealedPurpose.HostToPhone, SealedPurpose.LocalStorage)) {
            assertEquals(OpenResult.Err(OpenError.ENVELOPE_PURPOSE_MISMATCH), saqr.openEnvelope(ikm, frame, expires - 1, wrong))
            // Refused even with a wrong key: the purpose check precedes key derivation.
            assertEquals(OpenResult.Err(OpenError.ENVELOPE_PURPOSE_MISMATCH), saqr.openEnvelope(ByteArray(32), frame, expires - 1, wrong))
        }
        // A host-to-phone frame sealed live in Rust cannot be replayed back to the host.
        val h = vectorHeader().copy(frameType = FrameType.Response, holdable = false, commandId = null)
        val down = saqr.sealEnvelope(SealInput(ikm, h, SealedPurpose.HostToPhone, 7, expires, "receipt".encodeToByteArray()))
        assertEquals(OpenResult.Err(OpenError.ENVELOPE_PURPOSE_MISMATCH), saqr.openEnvelope(ikm, down, expires - 1, SealedPurpose.PhoneToHost))
        assertIs<OpenResult.Ok>(saqr.openEnvelope(ikm, down, expires - 1, SealedPurpose.HostToPhone))
    }

    @Test
    fun `sealed v1 - tamper, expiry, TTL and wrong key are refused like the reference`() {
        val v = section("sealed")
        val ikm = Bytes.fromHex(v.s("ikmHex"))
        val frame = Bytes.fromHex(v.s("frameHex"))
        val expires = v.getValue("expiresAt").jsonPrimitive.long
        val tampered = frame.copyOf().also { it[it.size - 1] = (it[it.size - 1].toInt() xor 1).toByte() }
        val wrongKey = ikm.copyOf().also { it[0] = (it[0].toInt() xor 0x80).toByte() }
        val headerLen = ((frame[3].toInt() and 0xff) shl 8) or (frame[4].toInt() and 0xff)
        val shortBody = frame.copyOf(5 + headerLen + SaqrConstants.SEALED_PREFIX_BYTES) // no room for the tag
        val cases = listOf(
            Triple(ikm, tampered, expires - 1) to OpenError.ENVELOPE_AUTH_FAILED,
            Triple(ikm, frame, expires) to OpenError.ENVELOPE_EXPIRED,
            Triple(ikm, frame, expires - SaqrConstants.MAX_ENVELOPE_TTL_MS - 1) to OpenError.ENVELOPE_MALFORMED,
            Triple(wrongKey, frame, expires - 1) to OpenError.ENVELOPE_AUTH_FAILED,
            Triple(ikm, shortBody, expires - 1) to OpenError.ENVELOPE_MALFORMED,
        )
        for ((input, code) in cases) {
            val (key, f, now) = input
            assertEquals(OpenResult.Err(code), saqr.openEnvelope(key, f, now, SealedPurpose.PhoneToHost))
            assertEquals(ref.openEnvelope(key, f, now, SealedPurpose.PhoneToHost), saqr.openEnvelope(key, f, now, SealedPurpose.PhoneToHost))
        }
        assertFailsWith<IllegalArgumentException> { saqr.openEnvelope(ByteArray(31), frame, expires - 1, SealedPurpose.PhoneToHost) }
    }

    @Test
    fun `sealed v1 - Rust seals with fresh nonces and both implementations open each other`() {
        val h = vectorHeader()
        val secret = ByteArray(32) { it.toByte() }
        val plain = """{"method":"orc.prompt","params":{"text":"live"}}""".encodeToByteArray()
        val a = saqr.sealEnvelope(SealInput(secret, h, SealedPurpose.PhoneToHost, 1, 2_000_000, plain))
        val b = saqr.sealEnvelope(SealInput(secret, h, SealedPurpose.PhoneToHost, 1, 2_000_000, plain))
        assertFalse(a.contentEquals(b), "fresh 192-bit nonce per encryption")
        // Rust → Kotlin reference.
        val viaRef = ref.openEnvelope(secret, a, 1_999_000, SealedPurpose.PhoneToHost)
        assertIs<OpenResult.Ok>(viaRef)
        assertContentEquals(plain, viaRef.plaintext)
        // Kotlin reference → Rust.
        val refFrame = ref.sealEnvelope(SealInput(secret, h, SealedPurpose.LocalStorage, 9, 2_000_000, plain))
        val viaRust = saqr.openEnvelope(secret, refFrame, 1_999_000, SealedPurpose.LocalStorage)
        assertIs<OpenResult.Ok>(viaRust)
        assertContentEquals(plain, viaRust.plaintext)
        assertEquals(9, viaRust.epoch)
    }

    @Test
    fun `sealed v1 - the native bridge refuses caller nonces and never exports derived keys`() {
        val v = section("sealed")
        val ikm = Bytes.fromHex(v.s("ikmHex"))
        assertFailsWith<IllegalArgumentException> {
            saqr.sealEnvelope(SealInput(ikm, vectorHeader(), SealedPurpose.PhoneToHost, 7, 1_800_000_060_000, ByteArray(1), Bytes.fromHex(v.s("nonceHex"))))
        }
        assertFailsWith<UnsupportedOperationException> { saqr.deriveEnvelopeKey(ikm, SealedScope(SealedPurpose.PhoneToHost, "host_vector_0000000001", "device_vector_01", 7)) }
        assertFailsWith<UnsupportedOperationException> { saqr.sealedAad(ByteArray(1), SealedPurpose.PhoneToHost, 7, 1) }
        // A non-holdable frame type cannot be sealed as holdable.
        assertFailsWith<IllegalArgumentException> {
            saqr.sealEnvelope(SealInput(ikm, vectorHeader().copy(frameType = FrameType.Stream), SealedPurpose.PhoneToHost, 7, 1_800_000_060_000, ByteArray(1)))
        }
    }

    @Test
    fun `offline queue - all six states and the transition table live in Rust`() {
        // Labels and legal edges match the Kotlin domain queue state machine exactly.
        val pairs = SaqrQueueState.entries.zip(listOf(QueueState.QueuedLocal, QueueState.Sending, QueueState.Delivered, QueueState.Acked, QueueState.Failed, QueueState.Superseded))
        for ((ffi, domain) in pairs) assertEquals(domain.wire, queueStateLabel(ffi))
        for ((a, da) in pairs) for ((b, db) in pairs) assertEquals(QueueState.canTransition(da, db), queueCanTransition(a, b), "${da.wire} → ${db.wire}")

        val t0 = 1_800_000_000_000uL
        saqr.newOfflineQueue().use { q ->
            fun enqueue(id: String, text: String, at: ULong) =
                q.enqueue(id, "orc.prompt", "thread:t1", """{"text":"$text"}""", SaqrSupersede.LATEST_WINS, at)

            assertEquals(SaqrQueueState.QUEUED_LOCAL, enqueue("c1", "a", t0).state)
            assertEquals(SaqrQueueState.SENDING, q.markSending("c1", t0 + 1u).state)
            assertEquals(SaqrQueueState.DELIVERED, q.markDelivered("c1", t0 + 2u).state)
            assertEquals(SaqrQueueState.ACKED, q.markAcked("c1", "r1", t0 + 3u).state)
            assertEquals(SaqrQueueState.ACKED, q.markAcked("c1", "r1", t0 + 4u).state, "idempotent ack")

            enqueue("c2", "b", t0 + 5u)
            enqueue("c3", "c", t0 + 6u)
            assertEquals(SaqrQueueState.SUPERSEDED, q.get("c2")?.state, "latest-wins supersedes the unsent prompt")
            assertEquals("c3", q.get("c2")?.supersededBy)

            q.markSending("c3", t0 + 7u)
            val failure = SaqrQueueFailure(SaqrQueueFailureCode.DELIVERY_UNCONFIRMED, "no receipt", true, null, null)
            assertEquals(SaqrQueueState.FAILED, q.markFailed("c3", failure, t0 + 8u).state)
            assertEquals(SaqrQueueState.QUEUED_LOCAL, q.retry("c3", t0 + 9u).state)

            assertEquals("QUEUE.ILLEGAL_TRANSITION", refusalCode { q.markAcked("c3", "r3", t0 + 10u) })
            assertEquals("QUEUE.COMMAND_ID_REUSED", refusalCode { enqueue("c1", "different", t0 + 11u) })
            assertEquals("REMOTE.PTY_FORBIDDEN", refusalCode { q.enqueue("c4", "pty.write", "thread:t1", "{}", SaqrSupersede.NEVER, t0) })

            // Snapshot → restore round-trips through Rust's serde.
            q.markSending("c3", t0 + 12u)
            uniffi.tamma_saqr_ffi.SaqrOfflineQueue.restore(q.snapshotJson(), 0u, t0 + 13u).use { r ->
                assertEquals(SaqrQueueState.QUEUED_LOCAL, r.get("c3")?.state, "an in-flight item returns to queued-local after a crash")
                assertEquals(q.list().map { it.commandId }, r.list().map { it.commandId })
            }
        }
    }

    @Test
    fun `push - only an exact wakeCode payload passes the Rust validator`() {
        val ok = """{"wakeCode":"wake_0123456789"}"""
        assertEquals("wake_0123456789", saqr.validateWakePayload(ok))
        assertEquals(WakeVerdict.Wake("wake_0123456789"), WakePushEvaluator.evaluate(mapOf("wakeCode" to "wake_0123456789")))

        val leaky = """{"wakeCode":"wake_0123456789","title":"Deploy prod?"}"""
        assertEquals("PUSH.NOT_CONTENT_FREE", assertFailsWith<SaqrRefusal> { saqr.validateWakePayload(leaky) }.code)
        assertIs<WakeVerdict.Refused>(WakePushEvaluator.evaluate(mapOf("wakeCode" to "wake_0123456789", "title" to "Deploy prod?")))

        for (bad in listOf("{}", """{"body":"hi"}""", """{"wakeCode":42}""", """{"wakeCode":"short"}""", "not json", """{"wakeCode":"a","wakeCode":"b"}""")) {
            assertTrue(assertFailsWith<SaqrRefusal>(bad) { saqr.validateWakePayload(bad) }.code.startsWith("PUSH."), bad)
        }
    }

    @Test
    fun `zero PTY - Rust refuses terminal methods with REMOTE_PTY_FORBIDDEN`() {
        for (m in listOf("pty.write", "PTY.lease.acquire", "terminal.open", "shell.exec", "tty.raw", "x.pty")) {
            assertTrue(isPtyMethod(m), m)
            assertEquals("REMOTE.PTY_FORBIDDEN", assertFailsWith<SaqrRefusal>(m) { saqr.assertMobileCommandAllowed(m) }.code)
            assertEquals("REMOTE.PTY_FORBIDDEN", assertFailsWith<SaqrRefusal>(m) { saqr.assertOfflineCommandAllowed(m) }.code)
            assertTrue(ZeroPtyContract.namesTerminal(m), "the Kotlin contract agrees on $m")
        }
        assertTrue(saqr.assertMobileCommandAllowed("orc.prompt"), "prompts may be held offline")
        assertFalse(saqr.assertMobileCommandAllowed("orc.stop"), "stop is live-only")
        assertEquals("REMOTE.LIVE_REQUIRED", assertFailsWith<SaqrRefusal> { saqr.assertOfflineCommandAllowed("orc.stop") }.code)
        assertEquals("REMOTE.METHOD_FORBIDDEN", assertFailsWith<SaqrRefusal> { saqr.assertMobileCommandAllowed("fs.read") }.code)
        val allow = remoteMethodAllowlist()
        assertTrue(allow.isNotEmpty())
        assertTrue(allow.none { isPtyMethod(it.method) || ZeroPtyContract.namesTerminal(it.method) })
    }
}

/**
 * The pure-JVM path (`-PjvmOnly=true` without a built library): the bridge reports why the
 * native core is missing and [UniFFISaqrBridge.orReference] falls back to the reference.
 */
class NativeUnavailableFallbackTest {
    @Test
    fun `without the native library the JVM falls back to the Kotlin reference explicitly`() {
        assumeTrue(!UniFFISaqrBridge.isNativeAvailable, "native tamma_saqr_ffi is loaded; covered by UniFFISaqrBridgeTest")
        assertFalse(UniFFISaqrBridge.isAndroidRuntime)
        assertNotNull(UniFFISaqrBridge.unavailableReason)
        assertIs<KotlinSaqrReference>(UniFFISaqrBridge.orReference())
        assertEquals(null, UniFFISaqrBridge.loadOrNull())
        val e = assertFailsWith<IllegalStateException> { UniFFISaqrBridge.load() }
        assertTrue(e.message.orEmpty().contains("build-jni-libs.sh"))
    }
}
