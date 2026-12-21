using System.Diagnostics;
using System.Globalization;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace TammaUsageWidget.Core;

public sealed record WidgetSnapshotV1(
    [property: JsonPropertyName("version")] int Version,
    [property: JsonPropertyName("generated_at_ms")] long GeneratedAtMs,
    [property: JsonPropertyName("freshness")] string Freshness,
    [property: JsonPropertyName("pooled_remaining_percent")] int? PooledRemainingPercent,
    [property: JsonPropertyName("next_reset_at_ms")] long? NextResetAtMs,
    [property: JsonPropertyName("accounts")] List<WidgetAccount> Accounts,
    [property: JsonPropertyName("spend")] WidgetSpend Spend
);

public sealed record WidgetAccount(
    [property: JsonPropertyName("id")] string Id,
    [property: JsonPropertyName("provider")] string Provider,
    [property: JsonPropertyName("label")] string Label,
    [property: JsonPropertyName("state")] string State,
    [property: JsonPropertyName("remaining_percent")] int? RemainingPercent,
    [property: JsonPropertyName("used_percent")] double? UsedPercent,
    [property: JsonPropertyName("window_label")] string? WindowLabel,
    [property: JsonPropertyName("resets_at_ms")] long? ResetsAtMs,
    [property: JsonPropertyName("stale")] bool Stale
);

public sealed record WidgetSpend(
    [property: JsonPropertyName("today_usd")] double TodayUsd,
    [property: JsonPropertyName("week_usd")] double WeekUsd,
    [property: JsonPropertyName("today_tokens")] ulong TodayTokens,
    [property: JsonPropertyName("week_tokens")] ulong WeekTokens,
    [property: JsonPropertyName("basis")] string Basis,
    [property: JsonPropertyName("today_share_of_week")] double TodayShareOfWeek
);

public static class WidgetSnapshotLoader
{
    public const string SnapshotFileName = "widget-snapshot.v1.json";
    public const long StaleAfterMs = 10 * 60_000;

    public static string ResolveStateRoot()
    {
        var env = Environment.GetEnvironmentVariable("TAMMA_HOME");
        if (!string.IsNullOrWhiteSpace(env)) return env;
        var home = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        return Path.Combine(home, ".tamma");
    }

    public static string ResolveSnapshotPath() => Path.Combine(ResolveStateRoot(), SnapshotFileName);

    public static WidgetSnapshotV1? LoadFromPath(string path, DateTimeOffset? now = null)
    {
        if (!File.Exists(path)) return null;
        try
        {
            var json = File.ReadAllText(path);
            var snap = JsonSerializer.Deserialize<WidgetSnapshotV1>(json);
            if (snap is null || snap.Version != 1) return null;
            return WithEffectiveFreshness(snap, now ?? DateTimeOffset.UtcNow);
        }
        catch
        {
            return null;
        }
    }

    public static WidgetSnapshotV1 WithEffectiveFreshness(WidgetSnapshotV1 snap, DateTimeOffset now)
    {
        var ageMs = Math.Max(0, now.ToUnixTimeMilliseconds() - snap.GeneratedAtMs);
        var effective = snap.Freshness == "offline"
            ? "offline"
            : (snap.Freshness == "stale" || ageMs > StaleAfterMs ? "stale" : "live");
        return effective == snap.Freshness ? snap : snap with { Freshness = effective };
    }

    /// Triggers a quiet authenticated refresh via `tamma widget snapshot --refresh --json` (no open HTTP port).
    public static WidgetSnapshotV1? RefreshViaCli(string? tammaPath = null)
    {
        var exe = tammaPath ?? FindTammaExecutable();
        if (exe is null) return LoadFromPath(ResolveSnapshotPath());
        try
        {
            using var proc = new Process();
            proc.StartInfo = new ProcessStartInfo
            {
                FileName = exe,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                UseShellExecute = false,
                CreateNoWindow = true,
            };
            proc.StartInfo.ArgumentList.Add("widget");
            proc.StartInfo.ArgumentList.Add("snapshot");
            proc.StartInfo.ArgumentList.Add("--refresh");
            proc.StartInfo.ArgumentList.Add("--json");
            proc.Start();
            var output = proc.StandardOutput.ReadToEnd();
            if (!proc.WaitForExit(15_000) || proc.ExitCode != 0)
            {
                return LoadFromPath(ResolveSnapshotPath());
            }
            using var doc = JsonDocument.Parse(output);
            if (doc.RootElement.TryGetProperty("data", out var dataEl))
            {
                var snap = dataEl.Deserialize<WidgetSnapshotV1>();
                if (snap is not null && snap.Version == 1)
                {
                    return WithEffectiveFreshness(snap, DateTimeOffset.UtcNow);
                }
            }
        }
        catch
        {
            // Fall back to cached snapshot file cleanly.
        }
        return LoadFromPath(ResolveSnapshotPath());
    }

    private static string? FindTammaExecutable()
    {
        var localAppData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        var candidates = new[]
        {
            Path.Combine(localAppData, "Programs", "Tamma Desktop", "tamma.exe"),
            Path.Combine(localAppData, "Tamma", "tamma.exe"),
            "tamma.exe",
        };
        foreach (var path in candidates)
        {
            if (Path.IsPathRooted(path) && File.Exists(path)) return path;
        }
        return null;
    }
}

public static class WidgetFormatting
{
    public static string ResetCountdown(long? resetsAtMs, DateTimeOffset? now = null, bool arabic = false)
    {
        if (resetsAtMs is null) return "";
        var current = now ?? DateTimeOffset.UtcNow;
        var diffMs = resetsAtMs.Value - current.ToUnixTimeMilliseconds();
        if (diffMs <= 0) return arabic ? "الآن" : "now";
        var mins = Math.Max(1, (int)Math.Round(diffMs / 60_000.0));
        var days = mins / 1440;
        var hours = (mins % 1440) / 60;
        var remMins = mins % 60;
        if (days > 0) return arabic ? $"{days}ي {hours}س" : $"{days}d {hours}h";
        if (hours > 0) return arabic ? $"{hours}س {remMins}د" : $"{hours}h {remMins}m";
        return arabic ? $"{mins}د" : $"{mins}m";
    }

    public static string Currency(double usd)
    {
        if (!double.IsFinite(usd)) return "$0.00";
        return usd >= 1000
            ? $"${Math.Round(usd).ToString("0", CultureInfo.InvariantCulture)}"
            : $"${usd.ToString("0.00", CultureInfo.InvariantCulture)}";
    }

    public static string CompactTokens(ulong count)
    {
        var d = (double)count;
        if (d >= 1_000_000_000) return $"{(d / 1_000_000_000).ToString("0.0", CultureInfo.InvariantCulture)}B";
        if (d >= 1_000_000) return $"{(d / 1_000_000).ToString("0.0", CultureInfo.InvariantCulture)}M";
        if (d >= 1_000) return $"{Math.Round(d / 1_000).ToString("0", CultureInfo.InvariantCulture)}k";
        return count.ToString(CultureInfo.InvariantCulture);
    }

    public static int StaleMinutes(long generatedAtMs, DateTimeOffset? now = null)
    {
        var current = now ?? DateTimeOffset.UtcNow;
        var diffMs = Math.Max(60_000, current.ToUnixTimeMilliseconds() - generatedAtMs);
        return Math.Max(1, (int)Math.Round(diffMs / 60_000.0));
    }
}
