package app.tamma.companion.domain.surfaces

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull

class UsageWidgetSnapshotTest {
    @Test
    fun decodesWidgetSnapshotV1AndPreservesUnknownAsNull() {
        val nowMs = 1_797_856_000_000L
        val raw = """
            {
              "version": 1,
              "generated_at_ms": $nowMs,
              "freshness": "live",
              "pooled_remaining_percent": 60,
              "next_reset_at_ms": ${nowMs + 2 * 3_600_000L + 15 * 60_000L},
              "accounts": [
                {
                  "id": "claude-max",
                  "provider": "claude",
                  "label": "Claude Max",
                  "state": "active",
                  "remaining_percent": 78,
                  "window_label": "5h",
                  "resets_at_ms": ${nowMs + 2 * 3_600_000L + 15 * 60_000L},
                  "stale": false
                },
                {
                  "id": "kimi",
                  "provider": "kimi",
                  "label": "Kimi",
                  "state": "unknown",
                  "remaining_percent": null,
                  "window_label": null,
                  "resets_at_ms": null,
                  "stale": false
                }
              ],
              "spend": {
                "today_usd": 2.49,
                "week_usd": 18.40,
                "today_tokens": 412000,
                "week_tokens": 3100000,
                "basis": "api_equivalent",
                "today_share_of_week": 0.135
              }
            }
        """.trimIndent()

        val live = UsageWidgetSnapshotCodec.decode(raw, nowMs + 60_000L)
        assertNotNull(live)
        assertEquals("live", live.freshness)
        assertEquals(2, live.accounts.size)
        assertEquals(78, live.accounts[0].remainingPercent)
        assertNull(live.accounts[1].remainingPercent)
        assertEquals("$2.49", UsageWidgetSnapshotCodec.formatUsd(live.spend.todayUsd))
        assertEquals("3.1M", UsageWidgetSnapshotCodec.formatTokens(live.spend.weekTokens))

        val stale = UsageWidgetSnapshotCodec.decode(raw, nowMs + 15 * 60_000L)
        assertNotNull(stale)
        assertEquals("stale", stale.freshness)
    }

    @Test
    fun formatsEnglishAndArabicResetCountdowns() {
        val nowMs = 1_000_000_000L
        val target = nowMs + 2 * 3_600_000L + 15 * 60_000L
        assertEquals("2h 15m", UsageWidgetSnapshotCodec.formatResetCountdown(target, nowMs, arabic = false))
        assertEquals("2س 15د", UsageWidgetSnapshotCodec.formatResetCountdown(target, nowMs, arabic = true))
    }
}
