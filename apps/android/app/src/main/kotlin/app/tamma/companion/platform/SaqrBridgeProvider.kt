package app.tamma.companion.platform

import android.content.Context
import android.content.pm.ApplicationInfo
import android.util.Log
import app.tamma.companion.domain.saqr.SaqrBridge
import app.tamma.companion.domain.saqr.UniFFISaqrBridge

/**
 * Chooses the Saqr core for this process: the Rust `tamma-saqr-ffi` library through
 * [UniFFISaqrBridge] whenever `libtamma_saqr_ffi.so` is packaged (built into `jniLibs/` by
 * `scripts/build-jni-libs.sh`).
 *
 * The pure-Kotlin reference is only allowed where the native core cannot exist: a host JVM
 * (Robolectric unit tests) or a *debuggable* build assembled without `jniLibs/` (e.g. CI's
 * `assembleDebug`). A release build without the library fails fast instead of silently
 * downgrading the crypto core.
 */
object SaqrBridgeProvider {
    private const val TAG = "SaqrBridge"

    fun select(context: Context): SaqrBridge {
        UniFFISaqrBridge.loadOrNull()?.let { return it }
        val debuggable = context.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0
        val bridge = UniFFISaqrBridge.orReference(allowReferenceOnAndroid = debuggable)
        if (UniFFISaqrBridge.isAndroidRuntime) {
            Log.w(TAG, "native tamma_saqr_ffi not packaged; debug build using the Kotlin reference")
        }
        return bridge
    }
}
