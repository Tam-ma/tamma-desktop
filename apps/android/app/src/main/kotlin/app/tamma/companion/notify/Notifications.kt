package app.tamma.companion.notify

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import app.tamma.companion.MainActivity
import app.tamma.companion.R
import app.tamma.companion.domain.push.WakeCopy
import app.tamma.companion.domain.push.WakePushEvaluator
import app.tamma.companion.domain.push.WakeVerdict
import app.tamma.companion.domain.surfaces.NotificationDelivery
import app.tamma.companion.domain.surfaces.NotificationPolicy
import app.tamma.companion.domain.surfaces.NotificationPrefs
import java.util.TimeZone

object NotificationChannels {
    const val WAKE = "tamma.wake"
    const val ESCALATIONS = "tamma.escalations"
    const val LIVE = "tamma.live"

    fun ensure(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java) ?: return
        nm.createNotificationChannels(
            listOf(
                NotificationChannel(WAKE, context.getString(R.string.channel_wake), NotificationManager.IMPORTANCE_DEFAULT).apply {
                    description = context.getString(R.string.channel_wake_desc)
                    lockscreenVisibility = android.app.Notification.VISIBILITY_PRIVATE
                },
                NotificationChannel(ESCALATIONS, context.getString(R.string.channel_escalations), NotificationManager.IMPORTANCE_HIGH),
                NotificationChannel(LIVE, context.getString(R.string.channel_live), NotificationManager.IMPORTANCE_LOW),
            ),
        )
    }
}

/**
 * Handles a push data map (the FCM service delegates `remoteMessage.data` here).
 * Only `{ wakeCode }` is accepted; the shown notification is always the generic
 * copy — never anything from the payload — and quiet hours are honoured.
 */
class WakeNotifier(
    private val context: Context,
    private val prefs: () -> NotificationPrefs,
    private val onWake: (String) -> Unit,
    private val nowMs: () -> Long = System::currentTimeMillis,
    private val tzOffsetMinutes: () -> Int = { TimeZone.getDefault().getOffset(System.currentTimeMillis()) / 60_000 },
) {
    /** Returns true when the payload was a valid wake. */
    fun onPushData(data: Map<String, String>): Boolean {
        val verdict = WakePushEvaluator.evaluate(data)
        if (verdict !is WakeVerdict.Wake) return false
        // The wake only triggers an authenticated E2EE sync; content arrives over the channel.
        onWake(verdict.wakeCode)
        val delivery = NotificationPolicy.delivery(prefs(), alwaysEscalate = false, nowMs(), tzOffsetMinutes())
        post(delivery)
        return true
    }

    private fun post(delivery: NotificationDelivery) {
        val open = PendingIntent.getActivity(
            context,
            0,
            Intent(Intent.ACTION_VIEW, Uri.parse("tamma://inbox"), context, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val n = NotificationCompat.Builder(context, NotificationChannels.WAKE)
            .setSmallIcon(R.drawable.ic_stat_tamma)
            .setContentTitle(WakeCopy.TITLE)
            .setContentText(WakeCopy.BODY)
            .setContentIntent(open)
            .setAutoCancel(true)
            .setOnlyAlertOnce(true)
            .setSilent(delivery == NotificationDelivery.Silent)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .build()
        if (NotificationManagerCompat.from(context).areNotificationsEnabled()) {
            try {
                NotificationManagerCompat.from(context).notify(WAKE_ID, n)
            } catch (_: SecurityException) {
                // POST_NOTIFICATIONS not granted: the sync already ran; nothing else to do.
            }
        }
    }

    companion object {
        /** One id: duplicate or late wakes coalesce instead of stacking. */
        const val WAKE_ID = 7001
    }
}

/**
 * Generic Live Update for a running workflow (Android's counterpart to Live
 * Activities): an ongoing, alert-once notification with generic state text only.
 */
object LiveUpdateNotifier {
    const val LIVE_ID = 7002

    fun show(context: Context, progressPercent: Int?) {
        val n = NotificationCompat.Builder(context, NotificationChannels.LIVE)
            .setSmallIcon(R.drawable.ic_stat_tamma)
            .setContentTitle(context.getString(R.string.live_update_title))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setProgress(100, progressPercent ?: 0, progressPercent == null)
            .build()
        try {
            NotificationManagerCompat.from(context).notify(LIVE_ID, n)
        } catch (_: SecurityException) {
            // Permission denied: Live Updates are optional.
        }
    }

    /**
     * Multi-thread Live Update summary (`N active · M need attention` + per-item status lines).
     * Stays VISIBILITY_PRIVATE on the lock screen so unauthenticated content is never exposed.
     */
    fun showSummary(
        context: Context,
        activeCount: Int,
        attentionCount: Int,
        statusLines: List<Pair<String, String>>,
        computerName: String? = null,
    ) {
        if (activeCount <= 0 && attentionCount <= 0) {
            end(context)
            return
        }
        val summary = context.getString(R.string.live_update_summary, activeCount, attentionCount)
        val label = computerName?.takeIf { it.isNotBlank() } ?: context.getString(R.string.your_computer)
        val title = "$label · $summary"
        val style = NotificationCompat.InboxStyle().setBigContentTitle(title)
        statusLines.take(5).forEach { (subject, status) ->
            style.addLine("$subject · $status")
        }
        val n = NotificationCompat.Builder(context, NotificationChannels.LIVE)
            .setSmallIcon(R.drawable.ic_stat_tamma)
            .setContentTitle(title)
            .setContentText(statusLines.firstOrNull()?.let { "${it.first} · ${it.second}" } ?: title)
            .setStyle(style)
            .setOngoing(activeCount > 0)
            .setOnlyAlertOnce(true)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .build()
        try {
            NotificationManagerCompat.from(context).notify(LIVE_ID, n)
        } catch (_: SecurityException) {
            // Permission denied: Live Updates are optional.
        }
    }

    fun end(context: Context) = NotificationManagerCompat.from(context).cancel(LIVE_ID)
}
