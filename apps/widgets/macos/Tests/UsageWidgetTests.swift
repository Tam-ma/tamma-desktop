import Foundation
import Testing
@testable import TammaUsageWidgetShared

@Test func decodesSnapshotV1AndPreservesUnknownAsNil() throws {
    let raw = """
    {
      "version": 1,
      "generated_at_ms": 1797856000000,
      "freshness": "live",
      "pooled_remaining_percent": 60,
      "next_reset_at_ms": 1797864100000,
      "accounts": [
        {
          "id": "claude-max",
          "provider": "claude",
          "label": "Claude Max",
          "state": "active",
          "remaining_percent": 78,
          "used_percent": 22.0,
          "window_label": "5h",
          "resets_at_ms": 1797864100000,
          "stale": false
        },
        {
          "id": "kimi",
          "provider": "kimi",
          "label": "Kimi",
          "state": "unknown",
          "remaining_percent": null,
          "used_percent": null,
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
    """
    let snap = try JSONDecoder().decode(WidgetSnapshotV1.self, from: Data(raw.utf8))
    #expect(snap.version == 1)
    #expect(snap.accounts.count == 2)
    #expect(snap.accounts[0].remainingPercent == 78)
    #expect(snap.accounts[1].state == .unknown)
    #expect(snap.accounts[1].remainingPercent == nil)
    #expect(UsageWidgetFormatting.currency(snap.spend.todayUsd) == "$2.49")
    #expect(UsageWidgetFormatting.tokens(snap.spend.weekTokens) == "3.1M")
}

@Test func degradesFreshnessToStaleAfterTenMinutes() {
    let base = Date(timeIntervalSince1970: 1_797_856_000)
    let snap = UsageWidgetFormatting.sample(now: base)
    let later = base.addingTimeInterval(15 * 60)
    let effective = UsageWidgetStore.withEffectiveFreshness(snap, now: later)
    #expect(effective.freshness == .stale)
}

@Test func formatsResetCountdownsInEnglishAndArabic() {
    let now = Date(timeIntervalSince1970: 1_000_000)
    let deltaSeconds: Int64 = 2 * 3_600 + 15 * 60
    let twoHoursFifteenMs: Int64 = (1_000_000 + deltaSeconds) * 1_000
    #expect(UsageWidgetFormatting.resetCountdown(twoHoursFifteenMs, now: now, arabic: false) == "2h 15m")
    #expect(UsageWidgetFormatting.resetCountdown(twoHoursFifteenMs, now: now, arabic: true) == "2س 15د")
}
