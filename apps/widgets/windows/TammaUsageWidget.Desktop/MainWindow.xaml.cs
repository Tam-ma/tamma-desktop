using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Shapes;
using System.Windows.Threading;
using TammaUsageWidget.Core;

namespace TammaUsageWidget.Desktop;

public partial class MainWindow : Window
{
    private readonly DispatcherTimer _timer;
    private FileSystemWatcher? _watcher;
    private bool _expanded = true;
    private WidgetSnapshotV1? _snapshot;

    public MainWindow()
    {
        InitializeComponent();
        _timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(60) };
        _timer.Tick += (_, _) => LoadAndRender();
        _timer.Start();

        SetupWatcher();
        LoadAndRender();
    }

    private void SetupWatcher()
    {
        try
        {
            var dir = WidgetSnapshotLoader.ResolveStateRoot();
            if (!Directory.Exists(dir)) return;
            _watcher = new FileSystemWatcher(dir, WidgetSnapshotLoader.SnapshotFileName)
            {
                NotifyFilter = NotifyFilters.LastWrite | NotifyFilters.FileName | NotifyFilters.CreationTime,
                EnableRaisingEvents = true,
            };
            _watcher.Changed += (_, _) => Dispatcher.InvokeAsync(LoadAndRender);
            _watcher.Created += (_, _) => Dispatcher.InvokeAsync(LoadAndRender);
            _watcher.Renamed += (_, _) => Dispatcher.InvokeAsync(LoadAndRender);
        }
        catch
        {
            // Timer polling remains active.
        }
    }

    public void TriggerRefresh()
    {
        Task.Run(() =>
        {
            var fresh = WidgetSnapshotLoader.RefreshViaCli();
            Dispatcher.InvokeAsync(() =>
            {
                _snapshot = fresh;
                Render();
            });
        });
    }

    public void ToggleExpanded()
    {
        _expanded = !_expanded;
        Width = _expanded ? 336 : 228;
        Render();
    }

    private void LoadAndRender()
    {
        _snapshot = WidgetSnapshotLoader.LoadFromPath(WidgetSnapshotLoader.ResolveSnapshotPath());
        Render();
    }

    private void Render()
    {
        var snap = _snapshot;
        CompactPanel.Visibility = _expanded ? Visibility.Collapsed : Visibility.Visible;
        ExpandedList.Visibility = _expanded ? Visibility.Visible : Visibility.Collapsed;

        if (snap is null || snap.Freshness == "live")
        {
            FreshnessPill.Visibility = Visibility.Collapsed;
        }
        else
        {
            FreshnessPill.Visibility = Visibility.Visible;
            var offline = snap.Freshness == "offline";
            var fg = offline ? System.Windows.Media.Color.FromRgb(0xF0, 0x7A, 0x7A) : System.Windows.Media.Color.FromRgb(0xE8, 0xB6, 0x5A);
            FreshnessPill.BorderBrush = new SolidColorBrush(System.Windows.Media.Color.FromArgb(0x48, fg.R, fg.G, fg.B));
            FreshnessPill.Background = new SolidColorBrush(System.Windows.Media.Color.FromArgb(0x1C, fg.R, fg.G, fg.B));
            FreshnessText.Foreground = new SolidColorBrush(fg);
            FreshnessText.Text = offline ? "OFFLINE" : $"STALE · {WidgetFormatting.StaleMinutes(snap.GeneratedAtMs)}M";
        }

        if (snap is null)
        {
            PooledRing.RemainingPercent = null;
            PooledRing.AccountState = "unknown";
            CompactTodayText.Text = "$0.00";
            CompactWeekText.Text = "$0.00";
            SpendSummaryText.Text = "$0.00 / $0.00";
            ExpandedList.Children.Clear();
            ExpandedList.Children.Add(new TextBlock
            {
                Text = "Start Tamma Desktop to populate your provider quotas and spend.",
                Foreground = new SolidColorBrush(System.Windows.Media.Color.FromRgb(0x88, 0x88, 0x8E)),
                FontSize = 11,
                TextWrapping = TextWrapping.Wrap,
            });
            return;
        }

        PooledRing.RemainingPercent = snap.PooledRemainingPercent;
        PooledRing.AccountState = snap.PooledRemainingPercent is null ? "unknown"
            : snap.PooledRemainingPercent == 0 ? "exhausted"
            : snap.PooledRemainingPercent <= 25 ? "low"
            : "active";

        var todayStr = WidgetFormatting.Currency(snap.Spend.TodayUsd);
        var weekStr = WidgetFormatting.Currency(snap.Spend.WeekUsd);
        CompactTodayText.Text = todayStr;
        CompactWeekText.Text = weekStr;
        SpendSummaryText.Text = snap.Spend.WeekTokens > 0
            ? $"{todayStr} / {weekStr} · {WidgetFormatting.CompactTokens(snap.Spend.WeekTokens)}"
            : $"{todayStr} / {weekStr}";

        ExpandedList.Children.Clear();
        var top = snap.Accounts.Take(5).ToList();
        for (var i = 0; i < top.Count; i++)
        {
            var acc = top[i];
            var dotColor = acc.State switch
            {
                "active" => System.Windows.Media.Color.FromRgb(0x5C, 0xCB, 0x8A),
                "low" => System.Windows.Media.Color.FromRgb(0xE8, 0xB6, 0x5A),
                "exhausted" => System.Windows.Media.Color.FromRgb(0xF0, 0x7A, 0x7A),
                _ => System.Windows.Media.Color.FromRgb(0x88, 0x88, 0x8E),
            };
            var barColor = acc.State switch
            {
                "low" => System.Windows.Media.Color.FromRgb(0xE8, 0xB6, 0x5A),
                "exhausted" => System.Windows.Media.Color.FromRgb(0xF0, 0x7A, 0x7A),
                "unknown" => System.Windows.Media.Color.FromRgb(0x55, 0x55, 0x5D),
                _ => System.Windows.Media.Color.FromRgb(0xF5, 0xF5, 0xF8),
            };

            var rowPanel = new StackPanel { Margin = new Thickness(0, i == 0 ? 0 : 8, 0, 0) };
            var topGrid = new Grid { Margin = new Thickness(0, 0, 0, 5) };
            topGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            topGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

            var left = new StackPanel { Orientation = System.Windows.Controls.Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center };
            left.Children.Add(new Ellipse { Width = 6, Height = 6, Fill = new SolidColorBrush(dotColor), Margin = new Thickness(0, 0, 6, 0), VerticalAlignment = VerticalAlignment.Center });
            left.Children.Add(new TextBlock { Text = acc.Label, Foreground = new SolidColorBrush(System.Windows.Media.Color.FromRgb(0xF5, 0xF5, 0xF8)), FontSize = 11.5, FontWeight = FontWeights.Medium, TextTrimming = TextTrimming.CharacterEllipsis });
            topGrid.Children.Add(left);

            var detail = acc.State switch
            {
                "exhausted" => "Exhausted",
                "unknown" => "Unknown",
                _ => WidgetFormatting.ResetCountdown(acc.ResetsAtMs),
            };
            var pctText = acc.RemainingPercent is int r ? $"{r}%" : "—";
            var right = new StackPanel { Orientation = System.Windows.Controls.Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center };
            if (!string.IsNullOrEmpty(detail))
            {
                right.Children.Add(new TextBlock
                {
                    Text = detail,
                    Foreground = new SolidColorBrush(acc.State == "exhausted" ? System.Windows.Media.Color.FromRgb(0xF0, 0x7A, 0x7A) : System.Windows.Media.Color.FromRgb(0x88, 0x88, 0x8E)),
                    FontSize = 10.5,
                    FontFamily = new System.Windows.Media.FontFamily("Cascadia Mono, Consolas"),
                    Margin = new Thickness(0, 0, 8, 0),
                });
            }
            right.Children.Add(new TextBlock
            {
                Text = pctText,
                Foreground = new SolidColorBrush(System.Windows.Media.Color.FromRgb(0xF5, 0xF5, 0xF8)),
                FontSize = 10.5,
                FontWeight = FontWeights.Medium,
                FontFamily = new System.Windows.Media.FontFamily("Cascadia Mono, Consolas"),
            });
            Grid.SetColumn(right, 1);
            topGrid.Children.Add(right);
            rowPanel.Children.Add(topGrid);

            var barHost = new Grid { Height = 4 };
            barHost.Children.Add(new Border
            {
                Background = new SolidColorBrush(System.Windows.Media.Color.FromRgb(0x20, 0x20, 0x27)),
                CornerRadius = new CornerRadius(999),
            });
            if (acc.State != "unknown" && acc.RemainingPercent is int fillPct && fillPct > 0)
            {
                barHost.Children.Add(new Border
                {
                    Background = new SolidColorBrush(barColor),
                    CornerRadius = new CornerRadius(999),
                    HorizontalAlignment = System.Windows.HorizontalAlignment.Left,
                    Width = Math.Max(4, 302.0 * Math.Clamp(fillPct / 100.0, 0.0, 1.0)),
                });
            }
            rowPanel.Children.Add(barHost);
            ExpandedList.Children.Add(rowPanel);
        }
    }

    private void HeaderBar_MouseLeftButtonDown(object sender, MouseButtonEventArgs e)
    {
        if (e.LeftButton == MouseButtonState.Pressed) DragMove();
    }

    private void Refresh_Click(object sender, RoutedEventArgs e) => TriggerRefresh();
    private void ToggleExpand_Click(object sender, RoutedEventArgs e) => ToggleExpanded();

    private void OpenUsage_Click(object sender, RoutedEventArgs e)
    {
        try
        {
            Process.Start(new ProcessStartInfo("tamma://usage") { UseShellExecute = true });
        }
        catch
        {
            // Ignore when URL protocol is not registered yet.
        }
    }

    protected override void OnClosed(EventArgs e)
    {
        _timer.Stop();
        _watcher?.Dispose();
        base.OnClosed(e);
    }
}
