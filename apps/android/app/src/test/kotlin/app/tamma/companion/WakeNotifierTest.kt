package app.tamma.companion

import android.app.Application
import android.app.NotificationManager
import android.content.Context
import androidx.core.app.NotificationCompat
import androidx.test.core.app.ApplicationProvider
import app.tamma.companion.domain.push.WakeCopy
import app.tamma.companion.domain.surfaces.NotificationPrefs
import app.tamma.companion.domain.surfaces.QuietHours
import app.tamma.companion.notify.NotificationChannels
import app.tamma.companion.notify.WakeNotifier
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf

@RunWith(RobolectricTestRunner::class)
class WakeNotifierTest {
    private val ctx: Application = ApplicationProvider.getApplicationContext()
    private val nm get() = ctx.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
    private val wakes = mutableListOf<String>()
    private val noon = 1_800_000_000_000 - 1_800_000_000_000 % 86_400_000 + 12 * 3_600_000L

    @Before
    fun channels() = NotificationChannels.ensure(ctx)

    private fun notifier(prefs: NotificationPrefs = NotificationPrefs(), now: Long = noon) =
        WakeNotifier(ctx, { prefs }, { wakes += it }, nowMs = { now }, tzOffsetMinutes = { 0 })

    @Test
    fun validWakeSyncsAndPostsOnlyGenericCopy() {
        assertTrue(notifier().onPushData(mapOf("wakeCode" to "wk_01HXYZabcdef")))
        assertEquals(listOf("wk_01HXYZabcdef"), wakes)
        val posted = shadowOf(nm).allNotifications.single()
        assertEquals(WakeCopy.TITLE, posted.extras.getString(NotificationCompat.EXTRA_TITLE))
        assertEquals(WakeCopy.BODY, posted.extras.getCharSequence(NotificationCompat.EXTRA_TEXT).toString())
        assertEquals(NotificationChannels.WAKE, posted.channelId)
        assertEquals(NotificationCompat.GROUP_ALERT_ALL, NotificationCompat.getGroupAlertBehavior(posted))
    }

    @Test
    fun contentBearingPayloadIsRefusedAndNothingIsShown() {
        assertFalse(notifier().onPushData(mapOf("wakeCode" to "wk_01HXYZabcdef", "body" to "Deploy approved for api")))
        assertTrue(wakes.isEmpty())
        assertTrue(shadowOf(nm).allNotifications.isEmpty())
    }

    @Test
    fun duplicateWakesCoalesceIntoOneNotification() {
        val n = notifier()
        n.onPushData(mapOf("wakeCode" to "wk_01HXYZabcdef"))
        n.onPushData(mapOf("wakeCode" to "wk_01HXYZabcdeg"))
        assertEquals(1, shadowOf(nm).allNotifications.size)
    }

    @Test
    fun quietHoursPostSilently() {
        val night = noon - 10 * 3_600_000L // 02:00 UTC
        notifier(NotificationPrefs(quietHours = QuietHours(22 * 60, 7 * 60)), night).onPushData(mapOf("wakeCode" to "wk_01HXYZabcdef"))
        val posted = shadowOf(nm).allNotifications.single()
        // NotificationCompat.setSilent(true) ⇒ summary-only alerting, no sound, no vibration.
        assertEquals(NotificationCompat.GROUP_ALERT_SUMMARY, NotificationCompat.getGroupAlertBehavior(posted))
    }
}
