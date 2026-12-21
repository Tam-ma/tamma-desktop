package app.tamma.companion.widget

import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.compose.runtime.Composable
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.glance.GlanceId
import androidx.glance.GlanceModifier
import androidx.glance.GlanceTheme
import androidx.glance.LocalSize
import androidx.glance.action.clickable
import androidx.glance.appwidget.GlanceAppWidget
import androidx.glance.appwidget.GlanceAppWidgetReceiver
import androidx.glance.appwidget.SizeMode
import androidx.glance.appwidget.action.actionStartActivity
import androidx.glance.appwidget.cornerRadius
import androidx.glance.appwidget.provideContent
import androidx.glance.background
import androidx.glance.layout.Alignment
import androidx.glance.layout.Column
import androidx.glance.layout.ColumnScope
import androidx.glance.layout.Row
import androidx.glance.layout.Spacer
import androidx.glance.layout.fillMaxSize
import androidx.glance.layout.fillMaxWidth
import androidx.glance.layout.height
import androidx.glance.layout.padding
import androidx.glance.layout.width
import androidx.glance.text.FontWeight
import androidx.glance.text.Text
import androidx.glance.text.TextStyle
import app.tamma.companion.MainActivity
import app.tamma.companion.R
import app.tamma.companion.domain.surfaces.UsageWidgetSnapshotCodec
import app.tamma.companion.domain.surfaces.UsageWidgetSnapshotV1
import java.util.Locale

/**
 * Responsive content-free Usage & Limits Glance widget matching Tamma's Quiet Studio design:
 * - Compact strip (Juice 05): pooled headroom %, account count, next reset countdown
 * - Small (Juice 01): top 3 accounts + Today spend
 * - Medium (Juice 02): top 4 accounts with reset countdowns + Today / 7-day spend & tokens
 */
class UsageGlanceWidget : GlanceAppWidget() {
    companion object {
        private val COMPACT_STRIP = DpSize(180.dp, 64.dp)
        private val SMALL_CARD = DpSize(180.dp, 140.dp)
        private val MEDIUM_CARD = DpSize(280.dp, 160.dp)
    }

    override val sizeMode = SizeMode.Responsive(setOf(COMPACT_STRIP, SMALL_CARD, MEDIUM_CARD))

    override suspend fun provideGlance(context: Context, id: GlanceId) {
        val nowMs = System.currentTimeMillis()
        val snap = UsageWidgetSnapshotStore.read(context, nowMs)
        val arabic = Locale.getDefault().language.equals("ar", ignoreCase = true)
        val openQuotas = Intent(Intent.ACTION_VIEW, Uri.parse("tamma://quotas"), context, MainActivity::class.java)

        provideContent {
            val size = LocalSize.current
            GlanceTheme {
                Column(
                    modifier = GlanceModifier
                        .fillMaxSize()
                        .background(GlanceTheme.colors.surface)
                        .cornerRadius(16.dp)
                        .padding(14.dp)
                        .clickable(actionStartActivity(openQuotas)),
                ) {
                    if (snap == null || snap.accounts.isEmpty()) {
                        EmptyState(context)
                    } else if (size.height < 110.dp) {
                        CompactGlanceStrip(context, snap, nowMs, arabic)
                    } else if (size.width < 250.dp) {
                        SmallUsageCard(context, snap)
                    } else {
                        MediumUsageCard(context, snap, nowMs, arabic)
                    }
                }
            }
        }
    }

    @Composable
    private fun EmptyState(context: Context) {
        Text(
            text = context.getString(R.string.usage_widget_title),
            style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 13.sp, color = GlanceTheme.colors.onSurface),
        )
        Spacer(GlanceModifier.height(6.dp))
        Text(
            text = context.getString(R.string.usage_widget_empty),
            style = TextStyle(fontSize = 11.sp, color = GlanceTheme.colors.onSurfaceVariant),
        )
    }

    @Composable
    private fun CompactGlanceStrip(context: Context, snap: UsageWidgetSnapshotV1, nowMs: Long, arabic: Boolean) {
        val pct = snap.pooledRemainingPercent?.let { "$it%" } ?: "—"
        val reset = UsageWidgetSnapshotCodec.formatResetCountdown(snap.nextResetAtMs, nowMs, arabic)
        Row(
            modifier = GlanceModifier.fillMaxSize(),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = pct,
                style = TextStyle(fontWeight = FontWeight.Bold, fontSize = 15.sp, color = GlanceTheme.colors.onSurface),
            )
            Spacer(GlanceModifier.width(10.dp))
            Text(
                text = context.getString(R.string.usage_widget_title),
                modifier = GlanceModifier.defaultWeight(),
                style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 12.sp, color = GlanceTheme.colors.onSurfaceVariant),
            )
            if (reset.isNotEmpty()) {
                Text(
                    text = reset,
                    style = TextStyle(fontSize = 11.sp, color = GlanceTheme.colors.onSurfaceVariant),
                )
            }
        }
    }

    @Composable
    private fun ColumnScope.SmallUsageCard(context: Context, snap: UsageWidgetSnapshotV1) {
        Text(
            text = context.getString(R.string.usage_widget_title),
            style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 13.sp, color = GlanceTheme.colors.onSurface),
        )
        Spacer(GlanceModifier.height(6.dp))
        snap.accounts.take(3).forEach { acc ->
            Row(modifier = GlanceModifier.fillMaxWidth().padding(vertical = 2.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    text = acc.label,
                    modifier = GlanceModifier.defaultWeight(),
                    style = TextStyle(fontSize = 11.sp, color = GlanceTheme.colors.onSurface),
                    maxLines = 1,
                )
                Text(
                    text = acc.remainingPercent?.let { "$it%" } ?: "—",
                    style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 11.sp, color = GlanceTheme.colors.onSurface),
                )
            }
        }
        Spacer(GlanceModifier.defaultWeight())
        Row(modifier = GlanceModifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(
                text = context.getString(R.string.usage_widget_today),
                modifier = GlanceModifier.defaultWeight(),
                style = TextStyle(fontSize = 10.sp, color = GlanceTheme.colors.onSurfaceVariant),
            )
            Text(
                text = UsageWidgetSnapshotCodec.formatUsd(snap.spend.todayUsd),
                style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 12.sp, color = GlanceTheme.colors.onSurface),
            )
        }
    }

    @Composable
    private fun ColumnScope.MediumUsageCard(context: Context, snap: UsageWidgetSnapshotV1, nowMs: Long, arabic: Boolean) {
        Row(modifier = GlanceModifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(
                text = context.getString(R.string.usage_widget_title),
                modifier = GlanceModifier.defaultWeight(),
                style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 13.sp, color = GlanceTheme.colors.onSurface),
            )
            if (snap.freshness != "live") {
                Text(
                    text = if (snap.freshness == "offline") context.getString(R.string.usage_widget_offline) else context.getString(R.string.usage_widget_stale),
                    style = TextStyle(fontSize = 10.sp, color = GlanceTheme.colors.onSurfaceVariant),
                )
            }
        }
        Spacer(GlanceModifier.height(6.dp))
        snap.accounts.take(4).forEach { acc ->
            val detail = when (acc.state) {
                "exhausted" -> context.getString(R.string.usage_widget_exhausted)
                "unknown" -> context.getString(R.string.quotas_unknown)
                else -> UsageWidgetSnapshotCodec.formatResetCountdown(acc.resetsAtMs, nowMs, arabic)
            }
            Row(modifier = GlanceModifier.fillMaxWidth().padding(vertical = 2.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    text = acc.label,
                    modifier = GlanceModifier.defaultWeight(),
                    style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 11.sp, color = GlanceTheme.colors.onSurface),
                    maxLines = 1,
                )
                if (detail.isNotEmpty()) {
                    Text(
                        text = detail,
                        style = TextStyle(fontSize = 10.sp, color = GlanceTheme.colors.onSurfaceVariant),
                    )
                    Spacer(GlanceModifier.width(8.dp))
                }
                Text(
                    text = acc.remainingPercent?.let { "$it%" } ?: "—",
                    style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 11.sp, color = GlanceTheme.colors.onSurface),
                )
            }
        }
        Spacer(GlanceModifier.defaultWeight())
        Row(modifier = GlanceModifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(
                text = "${context.getString(R.string.usage_widget_today)} ${UsageWidgetSnapshotCodec.formatUsd(snap.spend.todayUsd)}",
                modifier = GlanceModifier.defaultWeight(),
                style = TextStyle(fontWeight = FontWeight.Medium, fontSize = 11.sp, color = GlanceTheme.colors.onSurface),
            )
            Text(
                text = "${context.getString(R.string.usage_widget_seven_day)} ${UsageWidgetSnapshotCodec.formatUsd(snap.spend.weekUsd)}",
                style = TextStyle(fontSize = 11.sp, color = GlanceTheme.colors.onSurfaceVariant),
            )
        }
    }
}

class UsageGlanceWidgetReceiver : GlanceAppWidgetReceiver() {
    override val glanceAppWidget: GlanceAppWidget = UsageGlanceWidget()
}
