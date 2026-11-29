package app.tamma.companion.domain.surfaces

/**
 * Quotas & Cost — unified usage & limits.
 *
 * - Usage KPIs plus a per-model breakdown.
 * - Pooled multi-account limit bars for the 5h / 7d / monthly windows, with a
 *   hatched *refill preview* (what the bar drops to when the soonest window
 *   resets) and a hatched **unknown** state — never rendered as 0 %.
 * - A `PROVIDER.QUOTA.RECOVERED` badge after a recovery event.
 * - Spend split into three provenance buckets: actual / estimated / imputed.
 */

public enum class QuotaTier(public val label: String, public val windowMs: Long) {
    FiveHour("5h", 5L * 60 * 60 * 1000),
    SevenDay("7d", 7L * 24 * 60 * 60 * 1000),
    Monthly("monthly", 30L * 24 * 60 * 60 * 1000),
}

/** One account's window; `usedPercent == null` means the provider reported nothing. */
public data class QuotaWindow(val tier: QuotaTier, val usedPercent: Double?, val resetsAtMs: Long?)

public data class ProviderAccount(
    val id: String,
    val provider: String,
    val displayName: String,
    val windows: List<QuotaWindow>,
    val recoveredAtMs: Long? = null,
)

public enum class QuotaBarState { Ok, Approaching, Exhausted, Unknown }

public data class QuotaBarView(
    val provider: String,
    val tier: QuotaTier,
    val state: QuotaBarState,
    /** `null` ⇒ draw the hatched unknown fill. */
    val fillPercent: Double?,
    /** Fill after the soonest reset in the preview horizon (hatched segment), or `null`. */
    val refillPreviewPercent: Double?,
    val reportingAccounts: Int,
    val totalAccounts: Int,
    val valueText: String,
) {
    val partial: Boolean get() = reportingAccounts in 1 until totalAccounts
}

public data class ModelUsage(val model: String, val inputTokens: Long, val outputTokens: Long, val costMicros: Long)

public data class UsageKpis(val requests: Long, val inputTokens: Long, val outputTokens: Long, val costMicros: Long)

public data class ModelShare(val model: String, val costMicros: Long, val share: Double)

public enum class CostProvenance { Actual, Estimated, Imputed }

public data class SpendEntry(val amountMicros: Long, val provenance: CostProvenance)

public data class SpendBreakdown(val actualMicros: Long, val estimatedMicros: Long, val imputedMicros: Long) {
    val totalMicros: Long get() = actualMicros + estimatedMicros + imputedMicros

    public fun share(p: CostProvenance): Double {
        val total = totalMicros
        if (total == 0L) return 0.0
        return when (p) {
            CostProvenance.Actual -> actualMicros
            CostProvenance.Estimated -> estimatedMicros
            CostProvenance.Imputed -> imputedMicros
        }.toDouble() / total
    }
}

public object Quotas {
    public const val APPROACHING_THRESHOLD: Double = 90.0
    public const val RECOVERED_EVENT_TYPE: String = "PROVIDER.QUOTA.RECOVERED"
    public const val RECOVERED_BADGE_MS: Long = 30L * 60 * 1000
    public const val REFILL_PREVIEW_HORIZON_MS: Long = 60L * 60 * 1000

    /**
     * Pools all accounts of one provider for one tier. Each account contributes
     * equal capacity; only *reporting* accounts are averaged, and with none
     * reporting the bar is Unknown (hatched), never 0 %.
     */
    public fun pooledBar(provider: String, accounts: List<ProviderAccount>, tier: QuotaTier, nowMs: Long): QuotaBarView {
        val mine = accounts.filter { it.provider == provider }
        val windows = mine.mapNotNull { a -> a.windows.firstOrNull { it.tier == tier } }
        val known = windows.filter { it.usedPercent != null }
        if (known.isEmpty()) {
            return QuotaBarView(provider, tier, QuotaBarState.Unknown, null, null, 0, mine.size, "unknown")
        }
        val used = known.sumOf { it.usedPercent!!.coerceIn(0.0, 100.0) } / known.size
        val horizon = nowMs + REFILL_PREVIEW_HORIZON_MS
        val refills = known.any { val r = it.resetsAtMs; r != null && r <= horizon }
        val afterRefill = if (refills) {
            known.sumOf { w -> val r = w.resetsAtMs; if (r != null && r <= horizon) 0.0 else w.usedPercent!!.coerceIn(0.0, 100.0) } / known.size
        } else {
            null
        }
        val state = when {
            used >= 100.0 -> QuotaBarState.Exhausted
            used >= APPROACHING_THRESHOLD -> QuotaBarState.Approaching
            else -> QuotaBarState.Ok
        }
        val partialNote = if (known.size < mine.size) " · ${known.size} of ${mine.size} accounts reporting" else ""
        return QuotaBarView(provider, tier, state, used, afterRefill, known.size, mine.size, "${used.toInt()}% used$partialNote")
    }

    public fun bars(accounts: List<ProviderAccount>, nowMs: Long): List<QuotaBarView> =
        accounts.map { it.provider }.distinct().flatMap { p -> QuotaTier.entries.map { pooledBar(p, accounts, it, nowMs) } }

    public fun recoveredBadge(account: ProviderAccount, nowMs: Long): String? {
        val at = account.recoveredAtMs ?: return null
        return if (nowMs - at in 0..RECOVERED_BADGE_MS) RECOVERED_EVENT_TYPE else null
    }

    public fun kpis(models: List<ModelUsage>, requests: Long): UsageKpis =
        UsageKpis(requests, models.sumOf { it.inputTokens }, models.sumOf { it.outputTokens }, models.sumOf { it.costMicros })

    public fun modelBreakdown(models: List<ModelUsage>): List<ModelShare> {
        val total = models.sumOf { it.costMicros }
        return models.sortedByDescending { it.costMicros }
            .map { ModelShare(it.model, it.costMicros, if (total == 0L) 0.0 else it.costMicros.toDouble() / total) }
    }

    public fun spend(entries: List<SpendEntry>): SpendBreakdown = SpendBreakdown(
        actualMicros = entries.filter { it.provenance == CostProvenance.Actual }.sumOf { it.amountMicros },
        estimatedMicros = entries.filter { it.provenance == CostProvenance.Estimated }.sumOf { it.amountMicros },
        imputedMicros = entries.filter { it.provenance == CostProvenance.Imputed }.sumOf { it.amountMicros },
    )

    public fun formatMicros(micros: Long): String {
        val cents = micros / 10_000
        return "$" + "${cents / 100}.${(cents % 100).toString().padStart(2, '0')}"
    }
}
