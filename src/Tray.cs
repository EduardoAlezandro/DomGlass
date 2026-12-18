using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Markup;
using ManagedShell;
using ManagedShell.WindowsTray;
using Forms = System.Windows.Forms;

namespace DomGlass;

/// Background apps' tray icons. ManagedShell hosts the notification area (like RetroBar) and forwards everything to
/// explorer's own tray, so the icons still exist there if DomGlass exits.
static class Tray
{
    static ShellManager? shell;

    public static System.Collections.ObjectModel.ObservableCollection<NotifyIcon>? Icons => shell?.NotificationArea.TrayIcons;

    public static void Start()
    {
        try
        {
            var cfg = ShellManager.DefaultShellConfig;
            cfg.EnableTasksService = false; // the dock has its own window list
            shell = new ShellManager(cfg);
        }
        catch { shell = null; } // no tray, rest of the shell keeps working
    }

    public static void Stop() { try { shell?.Dispose(); } catch { } shell = null; }
}

/// Flyout under the top bar's chevron with every tray icon; clicks go straight to the owning app.
sealed class TrayFlyout : GlassPopup
{
    static TrayFlyout? instance;
    public static event Action<bool>? OpenChanged;
    public static void Toggle()
    {
        instance ??= new TrayFlyout();
        if (instance.IsVisible) instance.Dismiss(); else instance.Open();
    }

    const int Cols = 4;
    const double Cell = 44, W = Cols * Cell + 16 + 2; // exact columns + padding + rim: no empty extra column
    readonly ItemsControl items = new() { Margin = new Thickness(8), Width = Cols * Cell, HorizontalAlignment = HorizontalAlignment.Center };
    readonly System.Windows.Threading.DispatcherTimer watch = new() { Interval = TimeSpan.FromMilliseconds(100) };
    [System.Runtime.InteropServices.DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
    [System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)] static extern IntPtr FindWindow(string cls, string? name);
    readonly TextBlock empty = new() { Text = "Nenhum app em segundo plano", Opacity = 0.55, Margin = new Thickness(14), TextWrapping = TextWrapping.Wrap };

    TrayFlyout()
    {
        Width = W;
        SizeToContent = SizeToContent.Height;
        items.ItemsPanel = (ItemsPanelTemplate)XamlReader.Parse("""
            <ItemsPanelTemplate xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"><WrapPanel /></ItemsPanelTemplate>
            """);
        items.ItemTemplate = (DataTemplate)XamlReader.Parse("""
            <DataTemplate xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation">
              <Border x:Name="b" Width="44" Height="40" CornerRadius="10" Background="Transparent" ToolTip="{Binding Title}"
                      xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml">
                <Image Source="{Binding Icon}" Width="20" Height="20" RenderOptions.BitmapScalingMode="HighQuality" />
              </Border>
              <DataTemplate.Triggers>
                <Trigger SourceName="b" Property="IsMouseOver" Value="True"><Setter TargetName="b" Property="Background" Value="#26FFFFFF" /></Trigger>
              </DataTemplate.Triggers>
            </DataTemplate>
            """);
        // Helper processes DomGlass runs for itself (Everything = file search) are a service, not something to show.
        if (Tray.Icons != null)
            items.ItemsSource = new System.Windows.Data.ListCollectionView(Tray.Icons) { Filter = o => o is NotifyIcon i && !IsService(i) };

        // Right-clicking hands focus to the app's menu: stay open, close on a click outside (with no menu up) or Esc.
        StayOnDeactivate = true;
        watch.Tick += (_, _) =>
        {
            bool down = (GetAsyncKeyState(0x01) & 0x8000) != 0 || (GetAsyncKeyState(0x02) & 0x8000) != 0;
            if (!down || IsMouseOver || FindWindow("#32768", null) != IntPtr.Zero) return;
            Dismiss();
        };
        IsVisibleChanged += (_, _) => { if (IsVisible) watch.Start(); else watch.Stop(); };
        KeyDown += (_, e) => { if (e.Key == Key.Escape) Dismiss(); };

        // Forward real mouse input; the app decides (open window, show its menu...).
        items.MouseDown += (_, e) => Send(e, (i, m) => i.IconMouseDown(e.ChangedButton, m, Forms.SystemInformation.DoubleClickTime));
        items.MouseUp += (_, e) => Send(e, (i, m) => i.IconMouseUp(e.ChangedButton, m, Forms.SystemInformation.DoubleClickTime));
        items.MouseMove += (_, e) => Send(e, (i, m) => i.IconMouseMove(m));

        var root = new StackPanel();
        root.Children.Add(items);
        root.Children.Add(empty);
        Content = ShellWindow.Surface(root, 8);
        IsVisibleChanged += (_, _) => OpenChanged?.Invoke(IsVisible);
    }

    static bool IsService(NotifyIcon i)
    {
        try { return System.IO.Path.GetFileNameWithoutExtension(i.Path ?? "").Equals("Everything", StringComparison.OrdinalIgnoreCase); }
        catch { return false; }
    }

    static void Send(MouseEventArgs e, Action<NotifyIcon, uint> forward)
    {
        if ((e.OriginalSource as FrameworkElement)?.DataContext is not NotifyIcon icon) return;
        // Tell the app where its icon is, so its menu/flyout opens next to it (not at the hidden taskbar).
        if (e.OriginalSource is FrameworkElement fe && PresentationSource.FromVisual(fe) != null)
        {
            var tl = fe.PointToScreen(new Point(0, 0));
            var br = fe.PointToScreen(new Point(fe.ActualWidth, fe.ActualHeight));
            icon.Placement = new ManagedShell.Interop.NativeMethods.Rect { Left = (int)tl.X, Top = (int)tl.Y, Right = (int)br.X, Bottom = (int)br.Y };
        }
        var p = Forms.Cursor.Position;
        forward(icon, (uint)((p.Y << 16) | (p.X & 0xFFFF)));
        e.Handled = true;
    }

    void Open()
    {
        empty.Visibility = items.Items.Count > 0 ? Visibility.Collapsed : Visibility.Visible;
        var (wa, s) = UnderMouse();
        var c = (UIElement)Content;
        c.Measure(new Size(W, double.PositiveInfinity));
        int w = (int)(W * s), h = (int)Math.Ceiling(c.DesiredSize.Height * s);
        int x = Math.Clamp(Forms.Cursor.Position.X - w / 2, wa.Left + (int)(8 * s), wa.Right - w - (int)(8 * s));
        ShowAt(x, wa.Top + (int)(8 * s), w, h);
    }
}
