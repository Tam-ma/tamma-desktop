package app.tamma.companion.domain.transport

import app.tamma.companion.domain.saqr.SaqrRefusal
import uniffi.tamma_saqr_ffi.SaqrDeviceKeys
import uniffi.tamma_saqr_ffi.SaqrDpopClaims
import uniffi.tamma_saqr_ffi.SaqrFfiException
import uniffi.tamma_saqr_ffi.SaqrHostKeyBundle
import uniffi.tamma_saqr_ffi.SaqrNoiseSession
import uniffi.tamma_saqr_ffi.SaqrPairingSession
import uniffi.tamma_saqr_ffi.SaqrSecretMaterial
import uniffi.tamma_saqr_ffi.SaqrSyncCursor
import uniffi.tamma_saqr_ffi.buildDpopProof as ffiBuildDpopProof

/** Raw device key material exported for Keystore wrapping. Never log or display it. */
public data class DeviceSecretMaterial(
    val deviceId: String,
    val signingSeed: ByteArray,
    val noiseSecret: ByteArray,
) {
    override fun equals(other: Any?): Boolean =
        other is DeviceSecretMaterial &&
            deviceId == other.deviceId &&
            signingSeed.contentEquals(other.signingSeed) &&
            noiseSecret.contentEquals(other.noiseSecret)

    override fun hashCode(): Int {
        var result = deviceId.hashCode()
        result = 31 * result + signingSeed.contentHashCode()
        result = 31 * result + noiseSecret.contentHashCode()
        return result
    }

    override fun toString(): String = "DeviceSecretMaterial(deviceId=$deviceId, <redacted>)"
}

/** Durable sync cursor (`storeId`, `seq`) offered during `session.open`. */
public data class SyncCursor(val storeId: String, val seq: Long)

/** Decrypted session grant returned by Op `0x03` (`finish`). */
public data class SessionGrant(
    val sessionId: String,
    val generation: Long,
    val envelopeEpoch: Int,
    val resumePlanJson: String?,
)

/** Device keypair handle backed by Rust (`SaqrDeviceKeys`) or a test double. */
public interface DeviceIdentityHandle : AutoCloseable {
    public val deviceId: String
    public val jkt: String
    public val noiseFingerprint: String
    public fun exportForKeystore(): DeviceSecretMaterial
    public fun buildDpopProof(
        htm: String,
        htu: String,
        nowMs: Long,
        jti: String,
        nonce: String? = null,
        ath: String? = null,
    ): String
}

/** Provisional pairing handshake handle backed by Rust (`SaqrPairingSession`) or a test double. */
public interface PairingSessionHandle : AutoCloseable {
    public fun sas(): String
    public fun requestMessage(nowMs: Long): ByteArray
    public fun readResponse(message: ByteArray): String
}

/** Open Noise IK session handle backed by Rust (`SaqrNoiseSession`) or a test double. */
public interface NoiseSessionHandle : AutoCloseable {
    public fun handshakeMessage(): ByteArray
    public fun finish(message: ByteArray): SessionGrant
    public fun isOpen(): Boolean
    public fun command(method: String, paramsJson: String, commandId: String, nowMs: Long): ByteArray
    public fun readReply(wire: ByteArray, nowMs: Long): String
    public fun sealOffline(method: String, paramsJson: String, commandId: String, nowMs: Long, ttlMs: Long): ByteArray
    public fun openReceipt(frame: ByteArray, nowMs: Long): String
    public fun closeSession()
}

/** Crypto session provider: production uses UniFFI Rust (`UniFFISaqrCryptoProvider`); tests inject fakes. */
public interface SaqrCryptoProvider {
    public fun generateDeviceKeys(): DeviceIdentityHandle
    public fun restoreDeviceKeys(material: DeviceSecretMaterial): DeviceIdentityHandle
    public fun startPairing(
        device: DeviceIdentityHandle,
        qrUri: String,
        bundle: HostKeyBundleData,
        label: String,
        platform: String,
        nowMs: Long,
    ): PairingSessionHandle

    public fun openSession(
        device: DeviceIdentityHandle,
        hostId: String,
        hostNoisePublic: ByteArray,
        nowMs: Long,
        resume: SyncCursor?,
    ): NoiseSessionHandle
}

/** Production [SaqrCryptoProvider] delegating every cryptographic operation to `crates/tamma-saqr-ffi`. */
public object UniFFISaqrCryptoProvider : SaqrCryptoProvider {
    override fun generateDeviceKeys(): DeviceIdentityHandle = UniFFIDeviceIdentity(SaqrDeviceKeys.generate())

    override fun restoreDeviceKeys(material: DeviceSecretMaterial): DeviceIdentityHandle = refusing {
        val ffiMat = SaqrSecretMaterial(
            deviceId = material.deviceId,
            signingSeed = material.signingSeed,
            noiseSecret = material.noiseSecret,
        )
        UniFFIDeviceIdentity(SaqrDeviceKeys.restore(ffiMat))
    }

    override fun startPairing(
        device: DeviceIdentityHandle,
        qrUri: String,
        bundle: HostKeyBundleData,
        label: String,
        platform: String,
        nowMs: Long,
    ): PairingSessionHandle = refusing {
        val native = (device as UniFFIDeviceIdentity).native
        val ffiBundle = SaqrHostKeyBundle(
            v = bundle.v.toUByte(),
            hostId = bundle.hostId,
            signingKey = bundle.signingKey,
            noiseKey = bundle.noiseKey,
            signature = bundle.signature,
        )
        UniFFIPairingSession(SaqrPairingSession(native, qrUri, ffiBundle, label, platform, nowMs.toULong()))
    }

    override fun openSession(
        device: DeviceIdentityHandle,
        hostId: String,
        hostNoisePublic: ByteArray,
        nowMs: Long,
        resume: SyncCursor?,
    ): NoiseSessionHandle = refusing {
        val native = (device as UniFFIDeviceIdentity).native
        val ffiResume = resume?.let { SaqrSyncCursor(it.storeId, it.seq.toULong()) }
        UniFFINoiseSession(SaqrNoiseSession.open(native, hostId, hostNoisePublic, nowMs.toULong(), ffiResume))
    }

    private inline fun <T> refusing(block: () -> T): T = try {
        block()
    } catch (e: SaqrFfiException.Refused) {
        throw SaqrRefusal(e.code)
    }

    private class UniFFIDeviceIdentity(val native: SaqrDeviceKeys) : DeviceIdentityHandle {
        override val deviceId: String get() = native.deviceId()
        override val jkt: String get() = native.jkt()
        override val noiseFingerprint: String get() = native.noiseFingerprint()

        override fun exportForKeystore(): DeviceSecretMaterial {
            val m = native.exportForKeystore()
            return DeviceSecretMaterial(m.deviceId, m.signingSeed, m.noiseSecret)
        }

        override fun buildDpopProof(
            htm: String,
            htu: String,
            nowMs: Long,
            jti: String,
            nonce: String?,
            ath: String?,
        ): String = refusing {
            ffiBuildDpopProof(
                native,
                SaqrDpopClaims(htm = htm, htu = htu, nowMs = nowMs.toULong(), jti = jti, nonce = nonce, ath = ath),
            )
        }

        override fun close() {
            native.close()
        }
    }

    private class UniFFIPairingSession(private val native: SaqrPairingSession) : PairingSessionHandle {
        override fun sas(): String = native.sas()
        override fun requestMessage(nowMs: Long): ByteArray = refusing { native.requestMessage(nowMs.toULong()) }
        override fun readResponse(message: ByteArray): String = refusing { native.readResponse(message) }
        override fun close() {
            native.close()
        }
    }

    private class UniFFINoiseSession(private val native: SaqrNoiseSession) : NoiseSessionHandle {
        override fun handshakeMessage(): ByteArray = native.handshakeMessage()
        override fun finish(message: ByteArray): SessionGrant = refusing {
            val g = native.finish(message)
            SessionGrant(g.sessionId, g.generation.toLong(), g.envelopeEpoch.toInt(), g.resumePlanJson)
        }
        override fun isOpen(): Boolean = native.isOpen()
        override fun command(method: String, paramsJson: String, commandId: String, nowMs: Long): ByteArray = refusing {
            native.command(method, paramsJson, commandId, nowMs.toULong())
        }
        override fun readReply(wire: ByteArray, nowMs: Long): String = refusing { native.readReply(wire, nowMs.toULong()) }
        override fun sealOffline(method: String, paramsJson: String, commandId: String, nowMs: Long, ttlMs: Long): ByteArray = refusing {
            native.sealOffline(method, paramsJson, commandId, nowMs.toULong(), ttlMs.toULong())
        }
        override fun openReceipt(frame: ByteArray, nowMs: Long): String = refusing { native.openReceipt(frame, nowMs.toULong()) }
        override fun closeSession() {
            native.closeSession()
        }
        override fun close() {
            native.close()
        }
    }
}
