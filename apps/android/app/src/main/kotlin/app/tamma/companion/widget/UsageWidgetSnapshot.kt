package app.tamma.companion.widget

import android.content.Context
import app.tamma.companion.domain.surfaces.UsageWidgetSnapshotCodec
import app.tamma.companion.domain.surfaces.UsageWidgetSnapshotV1

object UsageWidgetSnapshotStore {
    private const val PREFS = "tamma.usage_widget"
    private const val KEY_JSON = "snapshot_v1"

    fun writeRawJson(context: Context, rawJson: String) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
            .putString(KEY_JSON, rawJson)
            .apply()
    }

    fun read(context: Context, nowMs: Long = System.currentTimeMillis()): UsageWidgetSnapshotV1? {
        val raw = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString(KEY_JSON, null) ?: return null
        return UsageWidgetSnapshotCodec.decode(raw, nowMs)
    }
}
