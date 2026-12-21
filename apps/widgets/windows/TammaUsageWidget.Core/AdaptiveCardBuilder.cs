using System.Text.Encodings.Web;
using System.Text.Json;

namespace TammaUsageWidget.Core;

/// Generates Windows 11 Widgets Board Adaptive Card v1.5 JSON for Small, Medium, and Large sizes,
/// faithfully carrying Tamma's Quiet Studio content-free layout and EN/AR copy.
public static class AdaptiveCardBuilder
{
    public static string BuildJson(
        WidgetSnapshotV1? snapshot,
        string size = "medium",
        bool arabic = false,
        DateTimeOffset? now = null)
    {
        var body = new List<object>();
        var current = now ?? DateTimeOffset.UtcNow;
        var title = arabic ? "الاستخدام والحدود" : "Usage & Limits";

        var freshnessText = "";
        if (snapshot is not null)
        {
            freshnessText = snapshot.Freshness switch
            {
                "offline" => arabic ? "غير متصل" : "OFFLINE",
                "stale" => arabic
                    ? $"قديم · {WidgetFormatting.StaleMinutes(snapshot.GeneratedAtMs, current)} د"
                    : $"STALE · {WidgetFormatting.StaleMinutes(snapshot.GeneratedAtMs, current)}M",
                _ => snapshot.PooledRemainingPercent is int p ? $"{p}%" : "—",
            };
        }

        body.Add(new
        {
            type = "ColumnSet",
            columns = new object[]
            {
                new
                {
                    type = "Column",
                    width = "stretch",
                    items = new object[]
                    {
                        new { type = "TextBlock", text = title, weight = "Bolder", size = "Medium", wrap = false }
                    }
                },
                new
                {
                    type = "Column",
                    width = "auto",
                    items = new object[]
                    {
                        new
                        {
                            type = "TextBlock",
                            text = freshnessText,
                            isSubtle = snapshot?.Freshness == "live",
                            color = snapshot?.Freshness == "offline" ? "Attention" : snapshot?.Freshness == "stale" ? "Warning" : "Default",
                            size = "Small",
                            fontType = "Monospace",
                            horizontalAlignment = "Right"
                        }
                    }
                }
            }
        });

        if (snapshot is null || snapshot.Accounts.Count == 0)
        {
            body.Add(new
            {
                type = "TextBlock",
                text = arabic
                    ? "شغّل Tamma Desktop لعرض حدود المزوّدين والتكلفة المكافئة."
                    : "Start Tamma Desktop to populate your provider quotas and spend.",
                wrap = true,
                isSubtle = true,
                spacing = "Medium"
            });
        }
        else
        {
            var limit = size.ToLowerInvariant() switch
            {
                "small" => 3,
                "large" => 8,
                _ => 4,
            };

            foreach (var acc in snapshot.Accounts.Take(limit))
            {
                var pctText = acc.RemainingPercent is int r ? $"{r}%" : "—";
                var statusColor = acc.State switch
                {
                    "exhausted" => "Attention",
                    "low" => "Warning",
                    "unknown" => "Default",
                    _ => "Good",
                };
                var detailText = acc.State switch
                {
                    "exhausted" => arabic ? "مستنفد" : "Exhausted",
                    "unknown" => arabic ? "غير معروف" : "Unknown",
                    _ => WidgetFormatting.ResetCountdown(acc.ResetsAtMs, current, arabic),
                };

                body.Add(new
                {
                    type = "ColumnSet",
                    spacing = "Small",
                    columns = new object[]
                    {
                        new
                        {
                            type = "Column",
                            width = "stretch",
                            items = new object[]
                            {
                                new { type = "TextBlock", text = acc.Label, weight = "Bolder", size = "Small", wrap = false }
                            }
                        },
                        new
                        {
                            type = "Column",
                            width = "auto",
                            items = new object[]
                            {
                                new { type = "TextBlock", text = detailText, isSubtle = acc.State != "exhausted", color = acc.State == "exhausted" ? "Attention" : "Default", size = "Small", fontType = "Monospace" }
                            }
                        },
                        new
                        {
                            type = "Column",
                            width = "48px",
                            items = new object[]
                            {
                                new { type = "TextBlock", text = pctText, weight = "Bolder", size = "Small", color = statusColor, fontType = "Monospace", horizontalAlignment = "Right" }
                            }
                        }
                    }
                });
            }

            var todayLabel = arabic ? "اليوم" : "Today";
            var weekLabel = arabic ? "٧ أيام" : "7-day";
            body.Add(new
            {
                type = "ColumnSet",
                spacing = "Medium",
                separator = true,
                columns = new object[]
                {
                    new
                    {
                        type = "Column",
                        width = "stretch",
                        items = new object[]
                        {
                            new { type = "TextBlock", text = $"{todayLabel} {WidgetFormatting.Currency(snapshot.Spend.TodayUsd)}", size = "Small", fontType = "Monospace" }
                        }
                    },
                    new
                    {
                        type = "Column",
                        width = "auto",
                        items = new object[]
                        {
                            new { type = "TextBlock", text = $"{weekLabel} {WidgetFormatting.Currency(snapshot.Spend.WeekUsd)}", size = "Small", isSubtle = true, fontType = "Monospace", horizontalAlignment = "Right" }
                        }
                    }
                }
            });

            if (size.Equals("large", StringComparison.OrdinalIgnoreCase))
            {
                body.Add(new
                {
                    type = "TextBlock",
                    text = arabic ? "تكلفة مكافئة لواجهة API وليست سعر الخطة." : "API-equivalent usage, not plan pricing.",
                    size = "Small",
                    isSubtle = true,
                    wrap = true,
                    spacing = "Small"
                });
            }
        }

        var card = new Dictionary<string, object>
        {
            ["type"] = "AdaptiveCard",
            ["$schema"] = "http://adaptivecards.io/schemas/adaptive-card.json",
            ["version"] = "1.5",
            ["rtl"] = arabic,
            ["body"] = body,
            ["actions"] = new object[]
            {
                new { type = "Action.Execute", title = arabic ? "تحديث" : "Refresh", verb = "refresh" },
                new { type = "Action.OpenUrl", title = arabic ? "فتح الاستخدام" : "Open Usage", url = "tamma://usage" }
            }
        };

        return JsonSerializer.Serialize(card, new JsonSerializerOptions
        {
            WriteIndented = true,
            Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping,
        });
    }
}
