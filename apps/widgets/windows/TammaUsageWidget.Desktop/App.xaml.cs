using System.Drawing;
using System.Windows;
using Forms = System.Windows.Forms;

namespace TammaUsageWidget.Desktop;

public partial class App : System.Windows.Application
{
    private MainWindow? _mainWindow;
    private Forms.NotifyIcon? _trayIcon;

    protected override void OnStartup(StartupEventArgs e)
    {
        base.OnStartup(e);
        _mainWindow = new MainWindow();
        _mainWindow.Show();

        _trayIcon = new Forms.NotifyIcon
        {
            Icon = SystemIcons.Application,
            Text = "Tamma Usage & Limits",
            Visible = true,
            ContextMenuStrip = BuildTrayMenu(),
        };
        _trayIcon.DoubleClick += (_, _) => ToggleWindow();
    }

    private Forms.ContextMenuStrip BuildTrayMenu()
    {
        var menu = new Forms.ContextMenuStrip();
        menu.Items.Add("Show / Hide Widget", null, (_, _) => ToggleWindow());
        menu.Items.Add("Refresh Now", null, (_, _) => _mainWindow?.TriggerRefresh());
        menu.Items.Add("Toggle Compact / Expanded", null, (_, _) => _mainWindow?.ToggleExpanded());
        menu.Items.Add(new Forms.ToolStripSeparator());
        menu.Items.Add("Quit", null, (_, _) => Shutdown());
        return menu;
    }

    private void ToggleWindow()
    {
        if (_mainWindow is null) return;
        if (_mainWindow.IsVisible) _mainWindow.Hide();
        else
        {
            _mainWindow.Show();
            _mainWindow.Activate();
        }
    }

    protected override void OnExit(ExitEventArgs e)
    {
        if (_trayIcon is not null)
        {
            _trayIcon.Visible = false;
            _trayIcon.Dispose();
        }
        base.OnExit(e);
    }
}
