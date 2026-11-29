package app.tamma.companion.domain.saqr

import uniffi.tamma_saqr_ffi.SaqrCommandDelivery
import uniffi.tamma_saqr_ffi.SaqrFfiException
import uniffi.tamma_saqr_ffi.SaqrFrameHeader
import uniffi.tamma_saqr_ffi.SaqrFrameType
import uniffi.tamma_saqr_ffi.SaqrOfflineQueue
import uniffi.tamma_saqr_ffi.SaqrPurpose
import uniffi.tamma_saqr_ffi.SaqrSasTranscript
import uniffi.tamma_saqr_ffi.assertMobileCommandAllowed as ffiAssertMobileCommandAllowed
import uniffi.tamma_saqr_ffi.assertOfflineCommandAllowed as ffiAssertOfflineCommandAllowed
import uniffi.tamma_saqr_ffi.decodeRelayEnvelope as ffiDecodeRelayEnvelope
import uniffi.tamma_saqr_ffi.deriveSas as ffiDeriveSas
import uniffi.tamma_saqr_ffi.dpopJwkThumbprint as ffiDpopJwkThumbprint
import uniffi.tamma_saqr_ffi.encodeRelayEnvelope as ffiEncodeRelayEnvelope
import uniffi.tamma_saqr_ffi.isPtyMethod as ffiIsPtyMethod
import uniffi.tamma_saqr_ffi.openEnvelope as ffiOpenEnvelope
import uniffi.tamma_saqr_ffi.sasMatches as ffiSasMatches
import uniffi.tamma_saqr_ffi.sealEnvelope as ffiSealEnvelope
import uniffi.tamma_saqr_ffi.validateWakePayload as ffiValidateWakePayload

/**
 * Production [SaqrBridge]: every call crosses JNA into the Rust `tamma-saqr-ffi` core through
 * the generated UniFFI bindings in `uniffi.tamma_saqr_ffi` (checked in next to this module and
 * byte-pinned by `cargo test -p tamma-saqr-ffi --test bindings`).
 *
 * Security invariants kept identical to [KotlinSaqrReference] — and, where Rust is stricter,
 * Rust wins:
 * - **Direction binding.** [openEnvelope] always passes the caller's expected purpose to Rust,
 *   which refuses a reflected frame with `ENVELOPE.PURPOSE_MISMATCH` before deriving any key;
 *   the returned purpose is then re-checked here so a mismatch can never surface as plaintext.
 * - **Fresh nonces only.** Rust draws every 192-bit XChaCha20 nonce from the OS CSPRNG; a
 *   caller-supplied (vector-pinned) [SealInput.nonce] is refused rather than silently ignored.
 * - **Derived keys stay in Rust.** [deriveEnvelopeKey] and [sealedAad] are reference-only
 *   diagnostics and throw [UnsupportedOperationException] here.
 * - **Content-free errors.** Refusals carry only the stable dotted wire code.
 *
 * Obtain one with [load] / [loadOrNull]; [orReference] picks this bridge whenever the native
 * library loads and falls back to [KotlinSaqrReference] only on a pure JVM without it.
 */
public class UniFFISaqrBridge private constructor() : SaqrBridge {

    // -- SAS -------------------------------------------------------------------

    override fun deriveSas(transcript: SasTranscript): String = ffiDeriveSas(
        SaqrSasTranscript(
            hostSigningFingerprint = transcript.hostSigningFingerprint,
            hostNoiseFingerprint = transcript.hostNoiseFingerprint,
            deviceJkt = transcript.deviceJkt,
            deviceNoiseFingerprint = transcript.deviceNoiseFingerprint,
            invitation = transcript.invitation,
            nonce = transcript.nonce,
        ),
    )

    override fun sasMatches(expected: String, typed: String): Boolean = ffiSasMatches(expected, typed)

    /**
     * base64url(SHA-256(public key)). The FFI exposes fingerprints only for the device's own
     * keys, so a peer's *public* key is hashed here — no secret is involved.
     */
    override fun fingerprint(publicKey: ByteArray): String = Bytes.b64url(Bytes.sha256(publicKey))

    override fun jwkThumbprint(ed25519PublicKey: ByteArray): String = invalidOnRefusal { ffiDpopJwkThumbprint(ed25519PublicKey) }

    // -- Envelope v1 -----------------------------------------------------------

    /** The canonical header bytes, exactly as Rust frames them (validated on the way). */
    override fun encodeHeader(header: FrameHeader): ByteArray {
        val frame = encodeEnvelope(header, ByteArray(0))
        val len = ((frame[3].toInt() and 0xff) shl 8) or (frame[4].toInt() and 0xff)
        return frame.copyOfRange(PREFIX, PREFIX + len)
    }

    override fun encodeEnvelope(header: FrameHeader, ciphertext: ByteArray): ByteArray =
        invalidOnRefusal { ffiEncodeRelayEnvelope(header.toFfi(), ciphertext) }

    override fun decodeEnvelopeHeader(frame: ByteArray): HeaderResult = try {
        HeaderResult.Ok(ffiDecodeRelayEnvelope(frame).header.toDomain())
    } catch (e: SaqrFfiException.Refused) {
        HeaderResult.Err(headerError(e))
    }

    // -- Sealed offline envelope v1 -------------------------------------------

    override fun deriveEnvelopeKey(secret: ByteArray, scope: SealedScope): ByteArray =
        throw UnsupportedOperationException("envelope keys are derived inside tamma-saqr-ffi and never cross the FFI")

    override fun sealedAad(headerBytes: ByteArray, purpose: SealedPurpose, epoch: Long, expiresAtMs: Long): ByteArray =
        throw UnsupportedOperationException("the sealed AAD is built inside tamma-saqr-ffi")

    override fun sealEnvelope(input: SealInput): ByteArray {
        require(input.nonce == null) { "the native bridge never accepts a caller nonce (fresh CSPRNG nonce per seal)" }
        return invalidOnRefusal {
            ffiSealEnvelope(
                envelopeSecret = input.secret,
                header = input.header.toFfi(),
                purpose = input.purpose.toFfi(),
                epoch = u32(input.epoch),
                expiresAtMs = u64(input.expiresAtMs),
                plaintext = input.plaintext,
            )
        }
    }

    override fun openEnvelope(secret: ByteArray, frame: ByteArray, nowMs: Long, expectedPurpose: SealedPurpose): OpenResult {
        // Routing-header refusals first, so they keep the relay's finer-grained codes
        // (Rust reports every header problem as ENVELOPE.MALFORMED).
        when (val h = decodeEnvelopeHeader(frame)) {
            is HeaderResult.Err -> return OpenResult.Err(OpenError.valueOf(h.code.name))
            is HeaderResult.Ok -> Unit
        }
        val opened = try {
            // Direction binding: the expected purpose is mandatory on this path, so Rust refuses
            // a reflected frame before any key derivation or decryption.
            ffiOpenEnvelope(secret, frame, expectedPurpose.toFfi(), u64(nowMs))
        } catch (e: SaqrFfiException.Refused) {
            return OpenResult.Err(openError(e))
        }
        val purpose = opened.purpose.toDomain()
        if (purpose != expectedPurpose) {
            // Unreachable with a conforming core; never hand out plaintext if it ever happens.
            opened.plaintext.fill(0)
            return OpenResult.Err(OpenError.ENVELOPE_PURPOSE_MISMATCH)
        }
        return OpenResult.Ok(opened.plaintext, opened.header.toDomain(), purpose, opened.epoch.toLong(), opened.expiresAtMs.toLong())
    }

    // -- Beyond SaqrBridge: guards the companion routes through Rust ------------

    /** The content-free `{ wakeCode }` check; throws [SaqrRefusal] (`PUSH.*`) otherwise. */
    public fun validateWakePayload(rawJson: String): String = refusing { ffiValidateWakePayload(rawJson).wakeCode }

    /** Zero-PTY + allowlist guard for live commands; `true` when the method may be held offline. */
    public fun assertMobileCommandAllowed(method: String): Boolean =
        refusing { ffiAssertMobileCommandAllowed(method) } == SaqrCommandDelivery.HOLDABLE

    /** As [assertMobileCommandAllowed], additionally refusing live-only methods for the offline queue. */
    public fun assertOfflineCommandAllowed(method: String): Unit = refusing { ffiAssertOfflineCommandAllowed(method) }

    /** A Rust-owned six-state offline queue (`local_ttl_ms` = 0 uses the relay's 24 h hold). */
    public fun newOfflineQueue(localTtlMs: Long = 0): SaqrOfflineQueue = SaqrOfflineQueue(u64(localTtlMs))

    public companion object {
        /** The JNA/`System.loadLibrary` name (`libtamma_saqr_ffi.so` / `.dylib`, `tamma_saqr_ffi.dll`). */
        public const val LIBRARY_NAME: String = "tamma_saqr_ffi"

        private const val PREFIX = 5

        /**
         * Probes the native library once: loads it through JNA, which also verifies the UniFFI
         * contract version and every API checksum. A *missing* library (or a missing JNA
         * runtime) yields the error; a library that loads but mismatches the bindings throws,
         * because that is a build bug, not a reason to fall back.
         */
        private val probe: Throwable? by lazy {
            try {
                check(ffiIsPtyMethod("pty.write")) { "tamma_saqr_ffi failed its zero-PTY self-check" }
                null
            } catch (e: UnsatisfiedLinkError) {
                e
            } catch (e: NoClassDefFoundError) {
                e
            }
        }

        /** `true` when the compiled `tamma_saqr_ffi` library is loadable in this process. */
        public val isNativeAvailable: Boolean get() = probe == null

        /** Why the native library could not be loaded (`null` when it is available). */
        public val unavailableReason: String? get() = probe?.let { "${it.javaClass.simpleName}: ${it.message}" }

        /** `true` on an Android runtime (ART), where the native library ships in `jniLibs/`. */
        public val isAndroidRuntime: Boolean
            get() = System.getProperty("java.vm.vendor").orEmpty().contains("Android", ignoreCase = true) ||
                System.getProperty("java.runtime.name").orEmpty().contains("Android", ignoreCase = true)

        /** The native bridge, or [IllegalStateException] naming why the library did not load. */
        public fun load(): UniFFISaqrBridge {
            check(isNativeAvailable) { "native $LIBRARY_NAME unavailable (${unavailableReason}); build it with apps/android/scripts/build-jni-libs.sh" }
            return UniFFISaqrBridge()
        }

        public fun loadOrNull(): UniFFISaqrBridge? = if (isNativeAvailable) UniFFISaqrBridge() else null

        /**
         * The native bridge whenever the library loads. Otherwise the pure-Kotlin reference —
         * but only on a pure JVM (unit tests, `-PjvmOnly=true`), or on Android when the caller
         * explicitly opts in (debuggable builds without `jniLibs/`). Anything else is a
         * packaging bug and fails loudly rather than silently downgrading the crypto core.
         */
        public fun orReference(allowReferenceOnAndroid: Boolean = false): SaqrBridge {
            loadOrNull()?.let { return it }
            check(!isAndroidRuntime || allowReferenceOnAndroid) {
                "native $LIBRARY_NAME missing from this Android build (${unavailableReason})"
            }
            return KotlinSaqrReference()
        }

        private fun u32(v: Long): UInt {
            require(v in 0..0xffffffffL) { "u32 out of range" }
            return v.toUInt()
        }

        private fun u64(v: Long): ULong {
            require(v >= 0) { "u64 out of range" }
            return v.toULong()
        }

        /** Malformed input to an infallible-by-contract call: same exception type as the reference. */
        private inline fun <T> invalidOnRefusal(block: () -> T): T = try {
            block()
        } catch (e: SaqrFfiException.Refused) {
            throw IllegalArgumentException(e.code)
        }

        private inline fun <T> refusing(block: () -> T): T = try {
            block()
        } catch (e: SaqrFfiException.Refused) {
            throw SaqrRefusal(e.code)
        }

        /** Rust's static message for a holdable non-holdable frame (codes::ENVELOPE_MALFORMED). */
        private const val NOT_HOLDABLE_MESSAGE = "this frame type cannot be held"

        private fun headerError(e: SaqrFfiException.Refused): HeaderError = when {
            e.code == "FRAME.TOO_LARGE" -> HeaderError.FRAME_TOO_LARGE
            e.message.contains(NOT_HOLDABLE_MESSAGE) -> HeaderError.NOT_HOLDABLE
            else -> HeaderError.MALFORMED_FRAME
        }

        private fun openError(e: SaqrFfiException.Refused): OpenError = when (e.code) {
            "ENVELOPE.PURPOSE_MISMATCH" -> OpenError.ENVELOPE_PURPOSE_MISMATCH
            "ENVELOPE.EXPIRED" -> OpenError.ENVELOPE_EXPIRED
            "ENVELOPE.AUTH_FAILED" -> OpenError.ENVELOPE_AUTH_FAILED
            "FRAME.TOO_LARGE" -> OpenError.FRAME_TOO_LARGE
            "FFI.KEY_LENGTH" -> throw IllegalArgumentException(e.code)
            // ENVELOPE.MALFORMED and anything unexpected: fail closed.
            else -> OpenError.ENVELOPE_MALFORMED
        }

        private fun FrameHeader.toFfi() = SaqrFrameHeader(
            v = v.toUByte(),
            hostId = hostId,
            deviceId = deviceId,
            frameType = frameType.toFfi(),
            holdable = holdable,
            commandId = commandId,
            dedupeKey = dedupeKey,
        )

        private fun SaqrFrameHeader.toDomain() = FrameHeader(hostId, deviceId, frameType.toDomain(), holdable, commandId, dedupeKey)

        private fun FrameType.toFfi(): SaqrFrameType = when (this) {
            FrameType.Command -> SaqrFrameType.COMMAND
            FrameType.Prompt -> SaqrFrameType.PROMPT
            FrameType.Webhook -> SaqrFrameType.WEBHOOK
            FrameType.Response -> SaqrFrameType.RESPONSE
            FrameType.Event -> SaqrFrameType.EVENT
            FrameType.Stream -> SaqrFrameType.STREAM
            FrameType.Pairing -> SaqrFrameType.PAIRING
        }

        private fun SaqrFrameType.toDomain(): FrameType = when (this) {
            SaqrFrameType.COMMAND -> FrameType.Command
            SaqrFrameType.PROMPT -> FrameType.Prompt
            SaqrFrameType.WEBHOOK -> FrameType.Webhook
            SaqrFrameType.RESPONSE -> FrameType.Response
            SaqrFrameType.EVENT -> FrameType.Event
            SaqrFrameType.STREAM -> FrameType.Stream
            SaqrFrameType.PAIRING -> FrameType.Pairing
        }

        private fun SealedPurpose.toFfi(): SaqrPurpose = when (this) {
            SealedPurpose.PhoneToHost -> SaqrPurpose.PHONE_TO_HOST
            SealedPurpose.HostToPhone -> SaqrPurpose.HOST_TO_PHONE
            SealedPurpose.LocalStorage -> SaqrPurpose.LOCAL_STORAGE
        }

        private fun SaqrPurpose.toDomain(): SealedPurpose = when (this) {
            SaqrPurpose.PHONE_TO_HOST -> SealedPurpose.PhoneToHost
            SaqrPurpose.HOST_TO_PHONE -> SealedPurpose.HostToPhone
            SaqrPurpose.LOCAL_STORAGE -> SealedPurpose.LocalStorage
        }
    }
}

/** A Rust-side refusal carrying only its stable dotted wire code (e.g. `REMOTE.PTY_FORBIDDEN`). */
public class SaqrRefusal(public val code: String) : RuntimeException(code)
