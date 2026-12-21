using System.Text.Json;
using TammaUsageWidget.Core;

var passed = 0;

void Assert(bool cond, string msg)
{
    if (!cond) throw new Exception($"FAIL: {msg}");
    passed++;
}

var now = DateTimeOffset.FromUnixTimeMilliseconds(1_797_856_000_000);
var snap = new WidgetSnapshotV1(
    Version: 1,
    GeneratedAtMs: now.ToUnixTimeMilliseconds(),
    Freshness: "live",
    PooledRemainingPercent: 60,
    NextResetAtMs: now.ToUnixTimeMilliseconds() + 2 * 3_600_000 + 15 * 60_000,
    Accounts: new List<WidgetAccount>
    {
        new("claude-max", "claude", "Claude Max", "active", 78, 22.0, "5h", now.ToUnixTimeMilliseconds() + 2 * 3_600_000 + 15 * 60_000, false),
        new("kimi", "kimi", "Kimi", "unknown", null, null, null, null, false),
        new("agy", "antigravity", "Antigravity", "exhausted", 0, 100.0, "5h", now.ToUnixTimeMilliseconds() + 45 * 60_000, false),
    },
    Spend: new WidgetSpend(2.49, 18.40, 412_000, 3_100_000, "api_equivalent", 0.135)
);

// 1. Round-trip file load & unknown-never-0 invariant
var tmp = Path.Combine(Path.GetTempPath(), $"tamma-widget-test-{Guid.NewGuid():N}.json");
try
{
    File.WriteAllText(tmp, JsonSerializer.Serialize(snap));
    var loaded = WidgetSnapshotLoader.LoadFromPath(tmp, now);
    Assert(loaded is not null, "snapshot should deserialize");
    Assert(loaded!.Accounts[1].RemainingPercent is null, "unknown account remaining_percent must stay null");
    Assert(loaded.Freshness == "live", "fresh snapshot must be live");

    var stale = WidgetSnapshotLoader.LoadFromPath(tmp, now.AddMinutes(15));
    Assert(stale!.Freshness == "stale", "15-minute-old snapshot must degrade to stale");
}
finally
{
    if (File.Exists(tmp)) File.Delete(tmp);
}

// 2. Formatting EN + AR
Assert(WidgetFormatting.ResetCountdown(now.ToUnixTimeMilliseconds() + 2 * 3_600_000 + 15 * 60_000, now, false) == "2h 15m", "EN countdown");
Assert(WidgetFormatting.ResetCountdown(now.ToUnixTimeMilliseconds() + 2 * 3_600_000 + 15 * 60_000, now, true) == "2س 15د", "AR countdown");
Assert(WidgetFormatting.Currency(2.49) == "$2.49", "currency formatting");
Assert(WidgetFormatting.CompactTokens(3_100_000) == "3.1M", "compact tokens");

// 3. Adaptive Card v1.5 generation (EN + AR, Large note)
var cardEn = AdaptiveCardBuilder.BuildJson(snap, "large", arabic: false, now: now);
using var docEn = JsonDocument.Parse(cardEn);
Assert(docEn.RootElement.GetProperty("version").GetString() == "1.5", "AdaptiveCard 1.5");
Assert(cardEn.Contains("API-equivalent usage, not plan pricing."), "Large card carries cost basis note");
Assert(cardEn.Contains("—"), "Unknown account renders em-dash, not 0%");

var cardAr = AdaptiveCardBuilder.BuildJson(snap, "medium", arabic: true, now: now);
using var docAr = JsonDocument.Parse(cardAr);
Assert(docAr.RootElement.GetProperty("rtl").GetBoolean(), "Arabic card sets rtl=true");
Assert(cardAr.Contains("الاستخدام والحدود"), "Arabic title");

Console.WriteLine($"TammaUsageWidget.Core.Tests: {passed} assertions passed.");
