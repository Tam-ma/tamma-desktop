package app.tamma.companion.widget

import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.compose.ui.unit.dp
import androidx.glance.GlanceId
import androidx.glance.GlanceModifier
import androidx.glance.GlanceTheme
import androidx.glance.action.clickable
import androidx.glance.appwidget.GlanceAppWidget
import androidx.glance.appwidget.GlanceAppWidgetReceiver
import androidx.glance.appwidget.action.actionStartActivity
import androidx.glance.appwidget.provideContent
import androidx.glance.background
import androidx.glance.layout.Column
import androidx.glance.layout.fillMaxSize
import androidx.glance.layout.padding
import androidx.glance.text.FontWeight
import androidx.glance.text.Text
import androidx.glance.text.TextStyle
import app.tamma.companion.MainActivity
import app.tamma.companion.R

/**
 * Counts-only snapshot for the home-screen widget. Deliberately content-free:
 * a widget is visible on the lock/home screen, so it never shows titles, repo
 * names or prompts — only how many decisions wait and quota headroom.
 */
data class WidgetSnapshot(val pendingDecisions: Int, val fiveHourLabel: String)

object WidgetSnapshotStore {
    private const val PREFS = "tamma.widget"

    fun write(context: Context, snapshot: WidgetSnapshot) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
            .putInt("pending", snapshot.pendingDecisions)
            .putString("fiveHour", snapshot.fiveHourLabel)
            .apply()
    }

    fun read(context: Context): WidgetSnapshot {
        val p = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        return WidgetSnapshot(p.getInt("pending", 0), p.getString("fiveHour", null) ?: context.getString(R.string.quotas_unknown))
    }
}

class CompanionWidget : GlanceAppWidget() {
    override suspend fun provideGlance(context: Context, id: GlanceId) {
        val snapshot = WidgetSnapshotStore.read(context)
        val open = Intent(Intent.ACTION_VIEW, Uri.parse("tamma://inbox"), context, MainActivity::class.java)
        provideContent {
            GlanceTheme {
                Column(
                    GlanceModifier.fillMaxSize().background(GlanceTheme.colors.surface).padding(12.dp).clickable(actionStartActivity(open)),
                ) {
                    Text(context.getString(R.string.app_name), style = TextStyle(fontWeight = FontWeight.Medium, color = GlanceTheme.colors.onSurface))
                    Text(context.getString(R.string.widget_pending, snapshot.pendingDecisions), style = TextStyle(color = GlanceTheme.colors.onSurface))
                    Text(context.getString(R.string.widget_quota, snapshot.fiveHourLabel), style = TextStyle(color = GlanceTheme.colors.onSurfaceVariant))
                }
            }
        }
    }
}

class CompanionWidgetReceiver : GlanceAppWidgetReceiver() {
    override val glanceAppWidget: GlanceAppWidget = CompanionWidget()
}
