package app.tamma.companion.domain.surfaces

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.longOrNull
import java.util.Locale
import kotlin.math.max
import kotlin.math.roundToInt

/**
 * Strictly content-free `WidgetSnapshotV1` model for Android Home Screen Glance widgets.
 * Never stores prompts, thread titles, repo names, paths, emails, or secrets.
 */
public data class UsageWidgetAccount(
    public val id: String,
    public val provider: String,
    public val label: String,
    public val state: String,
    public val remainingPercent: Int?,
    public val windowLabel: String?,
    public val resetsAtMs: Long?,
    public val stale: Boolean,
)

public data class UsageWidgetSpend(
    public val todayUsd: Double,
    public val weekUsd: Double,
    public val todayTokens: Long,
    public val weekTokens: Long,
    public val basis: String,
    public val todayShareOfWeek: Double,
)

public data class UsageWidgetSnapshotV1(
    public val version: Int = 1,
    public val generatedAtMs: Long,
    public val freshness: String,
    public val pooledRemainingPercent: Int?,
    public val nextResetAtMs: Long?,
    public val accounts: List<UsageWidgetAccount>,
    public val spend: UsageWidgetSpend,
)

public object UsageWidgetSnapshotCodec {
    public const val STALE_AFTER_MS: Long = 10 * 60_000L

    private val json = Json { ignoreUnknownKeys = true }

    public fun decode(rawJson: String, nowMs: Long = System.currentTimeMillis()): UsageWidgetSnapshotV1? {
        return try {
            val root = json.parseToJsonElement(rawJson).jsonObject
            if (root.intOrNull("version") != 1) return null
            val generatedAtMs = root.longOrNull("generated_at_ms") ?: nowMs
            val rawFreshness = root.strOrNull("freshness") ?: "live"
            val effectiveFreshness = when {
                rawFreshness == "offline" -> "offline"
                rawFreshness == "stale" || max(0L, nowMs - generatedAtMs) > STALE_AFTER_MS -> "stale"
                else -> "live"
            }
            val pooled = root.intOrNull("pooled_remaining_percent")?.coerceIn(0, 100)
            val nextReset = root.longOrNull("next_reset_at_ms")

            val accounts = root["accounts"]?.jsonArray.orEmpty().mapNotNull { el ->
                val item = el as? JsonObject ?: return@mapNotNull null
                val id = item.strOrNull("id")?.trim().orEmpty()
                if (id.isEmpty()) return@mapNotNull null
                UsageWidgetAccount(
                    id = id,
                    provider = item.strOrNull("provider") ?: "unknown",
                    label = item.strOrNull("label")?.takeIf { it.isNotBlank() } ?: id,
                    state = item.strOrNull("state") ?: "unknown",
                    remainingPercent = item.intOrNull("remaining_percent")?.coerceIn(0, 100),
                    windowLabel = item.strOrNull("window_label"),
                    resetsAtMs = item.longOrNull("resets_at_ms"),
                    stale = item.boolOrNull("stale") ?: false,
                )
            }

            val spendObj = root["spend"] as? JsonObject
            val spend = UsageWidgetSpend(
                todayUsd = (spendObj?.doubleOrNull("today_usd") ?: 0.0).coerceAtLeast(0.0),
                weekUsd = (spendObj?.doubleOrNull("week_usd") ?: 0.0).coerceAtLeast(0.0),
                todayTokens = (spendObj?.longOrNull("today_tokens") ?: 0L).coerceAtLeast(0L),
                weekTokens = (spendObj?.longOrNull("week_tokens") ?: 0L).coerceAtLeast(0L),
                basis = spendObj?.strOrNull("basis") ?: "not_reported",
                todayShareOfWeek = (spendObj?.doubleOrNull("today_share_of_week") ?: 0.0).coerceIn(0.0, 1.0),
            )

            UsageWidgetSnapshotV1(
                version = 1,
                generatedAtMs = generatedAtMs,
                freshness = effectiveFreshness,
                pooledRemainingPercent = pooled,
                nextResetAtMs = nextReset,
                accounts = accounts,
                spend = spend,
            )
        } catch (_: Throwable) {
            null
        }
    }

    public fun formatResetCountdown(
        resetsAtMs: Long?,
        nowMs: Long = System.currentTimeMillis(),
        arabic: Boolean = false,
    ): String {
        if (resetsAtMs == null) return ""
        val diffMs = resetsAtMs - nowMs
        if (diffMs <= 0L) return if (arabic) "الآن" else "now"
        val mins = max(1, (diffMs / 60_000.0).roundToInt())
        val days = mins / 1440
        val hours = (mins % 1440) / 60
        val remMins = mins % 60
        return when {
            days > 0 -> if (arabic) "${days}ي ${hours}س" else "${days}d ${hours}h"
            hours > 0 -> if (arabic) "${hours}س ${remMins}د" else "${hours}h ${remMins}m"
            else -> if (arabic) "${mins}د" else "${mins}m"
        }
    }

    public fun formatUsd(usd: Double): String {
        if (!usd.isFinite()) return "$0.00"
        return if (usd >= 1000.0) {
            String.format(Locale.US, "$%.0f", usd)
        } else {
            String.format(Locale.US, "$%.2f", usd)
        }
    }

    public fun formatTokens(count: Long): String {
        val d = count.toDouble()
        return when {
            d >= 1_000_000_000.0 -> String.format(Locale.US, "%.1fB", d / 1_000_000_000.0)
            d >= 1_000_000.0 -> String.format(Locale.US, "%.1fM", d / 1_000_000.0)
            d >= 1_000.0 -> String.format(Locale.US, "%.0fk", d / 1_000.0)
            else -> count.toString()
        }
    }

    private fun JsonObject.primitive(key: String): JsonPrimitive? =
        (this[key] as? JsonPrimitive)?.takeIf { !it.isString || it.content != "null" }

    private fun JsonObject.strOrNull(key: String): String? {
        val p = this[key] as? JsonPrimitive ?: return null
        return if (p.isString) p.content else null
    }

    private fun JsonObject.intOrNull(key: String): Int? = primitive(key)?.intOrNull
    private fun JsonObject.longOrNull(key: String): Long? = primitive(key)?.longOrNull
    private fun JsonObject.doubleOrNull(key: String): Double? = primitive(key)?.doubleOrNull
    private fun JsonObject.boolOrNull(key: String): Boolean? = primitive(key)?.booleanOrNull
}
