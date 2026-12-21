using System.Globalization;
using System.Windows;
using System.Windows.Media;

namespace TammaUsageWidget.Desktop.Controls;

/// 360° Quiet Studio ring gauge with dashed stroke for Unknown state (never renders Unknown as 0%).
public sealed class QuietRingGaugeControl : FrameworkElement
{
    public static readonly DependencyProperty RemainingPercentProperty =
        DependencyProperty.Register(nameof(RemainingPercent), typeof(int?), typeof(QuietRingGaugeControl),
            new FrameworkPropertyMetadata(null, FrameworkPropertyMetadataOptions.AffectsRender));

    public static readonly DependencyProperty AccountStateProperty =
        DependencyProperty.Register(nameof(AccountState), typeof(string), typeof(QuietRingGaugeControl),
            new FrameworkPropertyMetadata("unknown", FrameworkPropertyMetadataOptions.AffectsRender));

    public static readonly DependencyProperty IsDarkProperty =
        DependencyProperty.Register(nameof(IsDark), typeof(bool), typeof(QuietRingGaugeControl),
            new FrameworkPropertyMetadata(true, FrameworkPropertyMetadataOptions.AffectsRender));

    public int? RemainingPercent
    {
        get => (int?)GetValue(RemainingPercentProperty);
        set => SetValue(RemainingPercentProperty, value);
    }

    public string AccountState
    {
        get => (string)GetValue(AccountStateProperty);
        set => SetValue(AccountStateProperty, value);
    }

    public bool IsDark
    {
        get => (bool)GetValue(IsDarkProperty);
        set => SetValue(IsDarkProperty, value);
    }

    protected override void OnRender(DrawingContext dc)
    {
        base.OnRender(dc);
        var size = Math.Min(ActualWidth, ActualHeight);
        if (size <= 8) return;

        const double thickness = 4.2;
        var radius = (size - thickness) / 2.0;
        var center = new System.Windows.Point(ActualWidth / 2.0, ActualHeight / 2.0);

        var trackBrush = new SolidColorBrush(IsDark
            ? System.Windows.Media.Color.FromRgb(0x30, 0x30, 0x38)
            : System.Windows.Media.Color.FromRgb(0xEE, 0xEE, 0xEE));
        dc.DrawEllipse(null, new System.Windows.Media.Pen(trackBrush, thickness), center, radius, radius);

        if (AccountState == "unknown" || RemainingPercent is null)
        {
            var unkPen = new System.Windows.Media.Pen(
                new SolidColorBrush(System.Windows.Media.Color.FromArgb(0xB3, 0x88, 0x88, 0x8E)),
                thickness)
            {
                DashStyle = new DashStyle(new[] { 1.5, 1.5 }, 0)
            };
            dc.DrawEllipse(null, unkPen, center, radius, radius);
        }
        else if (RemainingPercent.Value > 0)
        {
            var frac = Math.Clamp(RemainingPercent.Value / 100.0, 0.0, 1.0);
            var strokeColor = AccountState switch
            {
                "low" => IsDark ? System.Windows.Media.Color.FromRgb(0xE8, 0xB6, 0x5A) : System.Windows.Media.Color.FromRgb(0xA6, 0x6F, 0x12),
                "exhausted" => IsDark ? System.Windows.Media.Color.FromRgb(0xF0, 0x7A, 0x7A) : System.Windows.Media.Color.FromRgb(0xC2, 0x3B, 0x3B),
                _ => IsDark ? System.Windows.Media.Color.FromRgb(0xF5, 0xF5, 0xF8) : System.Windows.Media.Color.FromRgb(0x0E, 0x0F, 0x11),
            };
            var pen = new System.Windows.Media.Pen(new SolidColorBrush(strokeColor), thickness)
            {
                StartLineCap = PenLineCap.Round,
                EndLineCap = PenLineCap.Round,
            };

            if (frac >= 0.999)
            {
                dc.DrawEllipse(null, pen, center, radius, radius);
            }
            else
            {
                var startAngle = -Math.PI / 2.0;
                var sweepAngle = frac * 2.0 * Math.PI;
                var endAngle = startAngle + sweepAngle;
                var startPt = new System.Windows.Point(center.X + radius * Math.Cos(startAngle), center.Y + radius * Math.Sin(startAngle));
                var endPt = new System.Windows.Point(center.X + radius * Math.Cos(endAngle), center.Y + radius * Math.Sin(endAngle));
                var fig = new PathFigure { StartPoint = startPt, IsClosed = false };
                fig.Segments.Add(new ArcSegment(endPt, new System.Windows.Size(radius, radius), 0, sweepAngle > Math.PI, SweepDirection.Clockwise, true));
                var geo = new PathGeometry();
                geo.Figures.Add(fig);
                dc.DrawGeometry(null, pen, geo);
            }
        }

        var label = RemainingPercent is int p ? $"{p}%" : "—";
        var textColor = AccountState == "unknown"
            ? System.Windows.Media.Color.FromRgb(0x88, 0x88, 0x8E)
            : (IsDark ? System.Windows.Media.Color.FromRgb(0xF5, 0xF5, 0xF8) : System.Windows.Media.Color.FromRgb(0x0E, 0x0F, 0x11));

        var ft = new FormattedText(
            label,
            CultureInfo.InvariantCulture,
            System.Windows.FlowDirection.LeftToRight,
            new Typeface(new System.Windows.Media.FontFamily("Cascadia Mono, Consolas"), FontStyles.Normal, FontWeights.Medium, FontStretches.Normal),
            size * 0.22,
            new SolidColorBrush(textColor),
            VisualTreeHelper.GetDpi(this).PixelsPerDip);

        dc.DrawText(ft, new System.Windows.Point(center.X - ft.Width / 2.0, center.Y - ft.Height / 2.0));
    }
}
