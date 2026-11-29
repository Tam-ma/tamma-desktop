package app.tamma.companion

import android.view.KeyEvent
import android.webkit.WebSettings
import android.webkit.WebView
import androidx.test.core.app.ApplicationProvider
import app.tamma.companion.domain.contract.CompanionSurface
import app.tamma.companion.input.KeyboardShortcuts
import app.tamma.companion.input.ShortcutAction
import app.tamma.companion.reading.ReadingRoomDecision
import app.tamma.companion.reading.ReadingRoomPolicy
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner

@RunWith(RobolectricTestRunner::class)
class KeyboardAndReadingRoomTest {
    @Test
    fun ctrlKOpensPaletteAndCtrlDigitsJumpToSurfaces() {
        assertEquals(ShortcutAction.OpenPalette, KeyboardShortcuts.resolve(KeyEvent.KEYCODE_K, ctrl = true))
        assertEquals(ShortcutAction.GoTo(CompanionSurface.Inbox), KeyboardShortcuts.resolve(KeyEvent.KEYCODE_1, ctrl = true))
        assertEquals(ShortcutAction.GoTo(CompanionSurface.Settings), KeyboardShortcuts.resolve(KeyEvent.KEYCODE_5, ctrl = true))
        assertNull(KeyboardShortcuts.resolve(KeyEvent.KEYCODE_6, ctrl = true))
        assertNull(KeyboardShortcuts.resolve(KeyEvent.KEYCODE_K, ctrl = false))
        assertNull(KeyboardShortcuts.resolve(KeyEvent.KEYCODE_K, ctrl = true, action = KeyEvent.ACTION_UP))
    }

    @Test
    fun readingRoomNavigationPolicy() {
        assertEquals(ReadingRoomDecision.Allow, ReadingRoomPolicy.forNavigation("about:blank#section-2", userGesture = false))
        assertEquals(ReadingRoomDecision.ConfirmExternal("https://lawh.invalid/doc"), ReadingRoomPolicy.forNavigation("https://lawh.invalid/doc", userGesture = true))
        listOf("https://lawh.invalid/auto-redirect" to false, "http://plain.invalid" to true, "file:///data/data/x" to true, "content://x" to true, "javascript:alert(1)" to true, "intent://scan#Intent;end" to true)
            .forEach { (url, gesture) -> assertEquals(url, ReadingRoomDecision.Block, ReadingRoomPolicy.forNavigation(url, gesture)) }
        assertTrue(ReadingRoomPolicy.allowsSubresource("data:image/png;base64,AAAA"))
        assertFalse(ReadingRoomPolicy.allowsSubresource("https://tracker.invalid/pixel.gif"))
    }

    @Test
    fun readingRoomWebViewIsHardened() {
        val web = WebView(ApplicationProvider.getApplicationContext())
        ReadingRoomPolicy.configure(web)
        val s = web.settings
        assertTrue(s.javaScriptEnabled)
        assertFalse(s.allowFileAccess)
        assertFalse(s.allowContentAccess)
        assertFalse(s.domStorageEnabled)
        assertFalse(s.javaScriptCanOpenWindowsAutomatically)
        assertEquals(WebSettings.MIXED_CONTENT_NEVER_ALLOW, s.mixedContentMode)
    }
}
