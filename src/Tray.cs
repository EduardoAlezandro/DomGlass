using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Markup;
using ManagedShell;
using ManagedShell.WindowsTray;
using Forms = System.Windows.Forms;

namespace DomGlass;

/// Background apps' tray icons. ManagedShell hosts the notification area (like RetroBar) and forwards every icon to
/// explorer's own tray, so the icons still exist there if DomGlass exits.
static class Tray
{
    static ShellManager? shell;

    public static System.Collections.ObjectModel.ObservableCollection<NotifyIcon>? Icons => shell?.NotificationArea.TrayIcons;

    /// What the bar and the flyout show: the tray icons in a fixed order (saved drag order, then first seen),
    /// so they don't shuffle when an app re-adds its icon.
    public static readonly System.Collections.ObjectModel.ObservableCollection<NotifyIcon> Sorted = new();
    static readonly List<string> Order = new(App.Config.TrayOrder);
    // ponytail: Identifier is the icon's GUID or exe path + id; an app that changes both between runs loses its slot.
    static string Key(NotifyIcon i) => i.Identifier ?? i.Path ?? i.Title ?? "";

    static void Sync()
    {
        var src = Icons?.ToList() ?? new();
        foreach (var i in src) if (Settings.Rank(Order, Key(i)) == int.MaxValue) Order.Add(Key(i));
        var want = Settings.SortBy(src, Key, Order);
        for (int k = Sorted.Count - 1; k >= 0; k--) if (!want.Contains(Sorted[k])) Sorted.RemoveAt(k);
        for (int k = 0; k < want.Count; k++)
        {
            int at = Sorted.IndexOf(want[k]);
            if (at < 0) Sorted.Insert(k, want[k]); else if (at != k) Sorted.Move(at, k);
        }
    }

    /// Drag to reorder: icon goes to index among the shown icons; saved for next time.
    public static void MoveTo(NotifyIcon icon, int index)
    {
        var seq = Sorted.Where(i => i != icon).Select(Key).ToList();
        seq.Insert(Math.Clamp(index, 0, seq.Count), Key(icon));
        Order.RemoveAll(o => seq.Contains(o, StringComparer.OrdinalIgnoreCase));
        Order.InsertRange(0, seq);
        App.Config.TrayOrder = new List<string>(Order);
        App.Config.Save();
        Sync();
    }

    public static void Start()
    {
        try
        {
            var cfg = ShellManager.DefaultShellConfig;
            cfg.EnableTasksService = false; // the dock has its own window list
            shell = new ShellManager(cfg);
            shell.NotificationArea.TrayIcons.CollectionChanged += (_, _) => Sync();
            Sync();
        }
        catch { shell = null; } // no tray, rest of the shell keeps working
    }

    public static void Stop() { try { shell?.Dispose(); } catch { } shell = null; }

    /// The tray icons as a strip (top bar) or a grid (flyout). Clicks go to the owning app; left-press and drag moves the icon.
    public static ItemsControl View(bool wrap, double cellW, double cellH, double iconSize)
    {
        var items = new ItemsControl { ItemsSource = Sorted, AllowDrop = true, Background = System.Windows.Media.Brushes.Transparent };
        items.ItemsPanel = (ItemsPanelTemplate)XamlReader.Parse($"""
            <ItemsPanelTemplate xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation">{(wrap ? "<WrapPanel />" : "<StackPanel Orientation=\"Horizontal\" />")}</ItemsPanelTemplate>
            """);
        items.ItemTemplate = (DataTemplate)XamlReader.Parse($"""
            <DataTemplate xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation">
              <Border x:Name="b" Width="{cellW}" Height="{cellH}" CornerRadius="8" Background="Transparent" ToolTip="{"{"}Binding Title{"}"}"
                      xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml">
                <Image Source="{"{"}Binding Icon{"}"}" Width="{iconSize}" Height="{iconSize}" RenderOptions.BitmapScalingMode="HighQuality" />
              </Border>
              <DataTemplate.Triggers>
                <Trigger SourceName="b" Property="IsMouseOver" Value="True"><Setter TargetName="b" Property="Background" Value="#26FFFFFF" /></Trigger>
              </DataTemplate.Triggers>
            </DataTemplate>
            """);

        // Left button: held until release, so a press that moves becomes a drag instead of a click on the app.
        (NotifyIcon Icon, FrameworkElement El, Point At)? press = null;
        static (NotifyIcon, FrameworkElement)? Hit(MouseEventArgs e) =>
            e.OriginalSource is FrameworkElement { DataContext: NotifyIcon i } fe ? (i, fe) : null;
        items.MouseDown += (_, e) =>
        {
            if (Hit(e) is not var (icon, fe)) return;
            e.Handled = true;
            if (e.ChangedButton == MouseButton.Left) { press = (icon, fe, e.GetPosition(items)); return; }
            Send(fe, icon, (i, m) => i.IconMouseDown(e.ChangedButton, m, Forms.SystemInformation.DoubleClickTime));
        };
        items.MouseUp += (_, e) =>
        {
            if (Hit(e) is not var (icon, fe)) { press = null; return; }
            e.Handled = true;
            if (e.ChangedButton == MouseButton.Left)
            {
                if (press is not { } p) return;
                press = null;
                Send(p.El, p.Icon, (i, m) => i.IconMouseDown(MouseButton.Left, m, Forms.SystemInformation.DoubleClickTime));
            }
            Send(fe, icon, (i, m) => i.IconMouseUp(e.ChangedButton, m, Forms.SystemInformation.DoubleClickTime));
        };
        items.MouseMove += (_, e) =>
        {
            if (press is { } p && e.LeftButton == MouseButtonState.Pressed)
            {
                var now = e.GetPosition(items);
                if (Math.Abs(now.X - p.At.X) < 6 && Math.Abs(now.Y - p.At.Y) < 6) return;
                press = null;
                p.El.Opacity = 0.35;
                try { DragDrop.DoDragDrop(p.El, new DataObject(typeof(NotifyIcon), p.Icon), DragDropEffects.Move); }
                finally { p.El.Opacity = 1; }
                return;
            }
            if (Hit(e) is var (icon, fe)) Send(fe, icon, (i, m) => i.IconMouseMove(m));
        };
        items.MouseLeave += (_, _) => press = null;
        items.DragOver += (_, e) => { e.Effects = e.Data.GetDataPresent(typeof(NotifyIcon)) ? DragDropEffects.Move : DragDropEffects.None; e.Handled = true; };
        items.Drop += (_, e) =>
        {
            if (e.Data.GetData(typeof(NotifyIcon)) is not NotifyIcon icon) return;
            var at = e.GetPosition(items);
            int index = 0;
            for (int k = 0; k < Sorted.Count; k++)
            {
                if (Sorted[k] == icon || items.ItemContainerGenerator.ContainerFromIndex(k) is not FrameworkElement c) continue;
                var mid = c.TranslatePoint(new Point(c.ActualWidth / 2, c.ActualHeight / 2), items);
                // Reading order: rows above, or same row and left of the drop point.
                if (mid.Y < at.Y - c.ActualHeight / 2 || (Math.Abs(mid.Y - at.Y) <= c.ActualHeight / 2 && mid.X < at.X)) index++;
            }
            MoveTo(icon, index);
        };
        return items;
    }

    static void Send(FrameworkElement fe, NotifyIcon icon, Action<NotifyIcon, uint> forward)
    {
        // Tell the app where its icon is, so its menu/flyout opens next to it (not at the hidden taskbar).
        if (PresentationSource.FromVisual(fe) != null)
        {
            var tl = fe.PointToScreen(new Point(0, 0));
            var br = fe.PointToScreen(new Point(fe.ActualWidth, fe.ActualHeight));
            icon.Placement = new ManagedShell.Interop.NativeMethods.Rect { Left = (int)tl.X, Top = (int)tl.Y, Right = (int)br.X, Bottom = (int)br.Y };
        }
        var p = Forms.Cursor.Position;
        forward(icon, (uint)((p.Y << 16) | (p.X & 0xFFFF)));
    }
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
    readonly ItemsControl items = Tray.View(wrap: true, cellW: 44, cellH: 40, iconSize: 20);
    readonly System.Windows.Threading.DispatcherTimer watch = new() { Interval = TimeSpan.FromMilliseconds(100) };
    [System.Runtime.InteropServices.DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
    [System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)] static extern IntPtr FindWindow(string cls, string? name);
    readonly TextBlock empty = new() { Text = "Nenhum app em segundo plano", Opacity = 0.55, Margin = new Thickness(14), TextWrapping = TextWrapping.Wrap };

    TrayFlyout()
    {
        Width = W;
        SizeToContent = SizeToContent.Height;
        items.Margin = new Thickness(8);
        items.Width = Cols * Cell;
        items.HorizontalAlignment = HorizontalAlignment.Center;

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

        var root = new StackPanel();
        root.Children.Add(items);
        root.Children.Add(empty);
        Content = ShellWindow.Surface(root, 8);
        IsVisibleChanged += (_, _) => OpenChanged?.Invoke(IsVisible);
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
