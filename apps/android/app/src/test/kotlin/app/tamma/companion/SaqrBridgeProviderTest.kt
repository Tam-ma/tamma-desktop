package app.tamma.companion

import android.app.Application
import androidx.test.core.app.ApplicationProvider
import app.tamma.companion.domain.saqr.KotlinSaqrReference
import app.tamma.companion.domain.saqr.SasTranscript
import app.tamma.companion.domain.saqr.UniFFISaqrBridge
import app.tamma.companion.platform.SaqrBridgeProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

@RunWith(RobolectricTestRunner::class)
class SaqrBridgeProviderTest {
    @Test
    fun prefersTheNativeCoreAndOtherwiseFallsBackOnlyOnTheHostJvm() {
        val bridge = SaqrBridgeProvider.select(ApplicationProvider.getApplicationContext<Application>())
        // Robolectric runs on a host JVM, never ART.
        assertFalse(UniFFISaqrBridge.isAndroidRuntime)
        if (UniFFISaqrBridge.isNativeAvailable) {
            assertTrue(bridge is UniFFISaqrBridge)
        } else {
            // The JNA AAR ships Android ABIs only, so the host JVM cannot load the Rust core.
            assertTrue(bridge is KotlinSaqrReference)
        }
        // Either way the pairing SAS is the pinned cross-language value.
        val t = SasTranscript(
            "l9gRsXpCbp_NetH_gjpGeesiPcVozTCrMBOKdMLBUpg",
            "Z73WNzQYdzyp635eSa6GXhPOCvabLwrh0Bqp3iMp5vU",
            "NkxN9sblvb4W9av4OjGgDslXY6Rt9Rg2Uc_FUK4FuC8",
            "tIIW-qvPYGYeV5TKxmrYw_qGiUqDnjjdt0z20U-wVCs",
            "Zt0ObhbMFg9mLVGgw8i1TNbeTwgPQUiX",
            "VYY8SGy3RRBEHt5aVKvCiQ",
        )
        assertEquals("2SGQ", bridge.deriveSas(t))
    }
}
