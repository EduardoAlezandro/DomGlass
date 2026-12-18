using System.Globalization;
using System.Net.NetworkInformation;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Threading;
using Windows.Media.Control;
using Forms = System.Windows.Forms;

namespace DomGlass;

/// Top bar. Left: menu + active window title. Right: tray chevron, now playing, battery, volume, network, clock + notifications.
sealed class TopBar : ShellWindow
{
    static readonly CultureInfo Br = new("pt-BR");
    static readonly FontFamily UiFont = new("Segoe UI Variable Text, Segoe UI");

    readonly TextBlock title = new() { FontWeight = FontWeights.SemiBold, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(6, 0, 0, 0), TextTrimming = TextTrimming.CharacterEllipsis, MaxWidth = 520 };
    readonly TextBlock clock = new() { FontFamily = UiFont, FontSize = 13, FontWeight = FontWeights.Normal, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(8, 0, 0, 0) };
    readonly TextBlock battery = new() { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 6, 0) };
    readonly System.Windows.Shapes.Ellipse badge = new() { Width = 7, Height = 7, HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Top, Margin = new Thickness(0, -1, -3, 0), IsHitTestVisible = false, Visibility = Visibility.Collapsed };
    readonly Button play, prev, next;
    readonly TextBlock sound = new() { Text = "", VerticalAlignment = VerticalAlignment.Center }, net = new() { Text = "", VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(10, 0, 0, 0) };
    readonly Border media;
    readonly TextBlock song = new() { MaxWidth = 120, FontSize = 12, TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(6, 0, 0, 0) };
    readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromMilliseconds(500) };
    GlobalSystemMediaTransportControlsSession? session;
    bool busy;
    int tick;

    public TopBar(Forms.Screen screen) : base(screen)
    {
        var menu = IconButton("", "Menu", () => { });
        menu.Click += (_, _) => OpenMenu(menu);

        // Chevron points down to the tray flyout and turns over while it is open.
        var chevron = IconButton("", "Apps em segundo plano", TrayFlyout.Toggle);
        var turn = new RotateTransform();
        chevron.RenderTransformOrigin = new Point(0.5, 0.5);
        chevron.RenderTransform = turn;
        // Dragging an icon onto the arrow opens it; dropping on the arrow keeps the icon inside it.
        chevron.AllowDrop = true;
        chevron.DragEnter += (_, e) => { if (e.Data.GetDataPresent(typeof(ManagedShell.WindowsTray.NotifyIcon)) && !TrayFlyout.IsOpen) TrayFlyout.Toggle(); };
        chevron.DragOver += (_, e) => { e.Effects = e.Data.GetDataPresent(typeof(ManagedShell.WindowsTray.NotifyIcon)) ? DragDropEffects.Move : DragDropEffects.None; e.Handled = true; };
        chevron.Drop += (_, e) => { if (e.Data.GetData(typeof(ManagedShell.WindowsTray.NotifyIcon)) is ManagedShell.WindowsTray.NotifyIcon icon) Tray.MoveTo(icon, int.MaxValue, toBar: false); };
        TrayFlyout.OpenChanged += open => turn.BeginAnimation(RotateTransform.AngleProperty, new DoubleAnimation(open ? 180 : 0, TimeSpan.FromMilliseconds(220)) { EasingFunction = new CubicEase() });

        // Compact now-playing pill; prev/next only when the player supports them.
        play = Small("", "Tocar/pausar", () => Control(m => m.TryTogglePlayPauseAsync()));
        prev = Small("", "Anterior", () => Control(m => m.TrySkipPreviousAsync()));
        next = Small("", "Próxima", () => Control(m => m.TrySkipNextAsync()));
        media = new Border
        {
            CornerRadius = new CornerRadius(11), Height = 22, Padding = new Thickness(8, 0, 2, 0), Margin = new Thickness(2, 0, 6, 0),
            Background = new SolidColorBrush(Color.FromArgb(0x1C, 255, 255, 255)), BorderBrush = new SolidColorBrush(Color.FromArgb(0x22, 255, 255, 255)), BorderThickness = new Thickness(1),
            VerticalAlignment = VerticalAlignment.Center, Visibility = Visibility.Collapsed,
            Child = Row(HorizontalAlignment.Left,
                new TextBlock { Text = "", FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"), FontSize = 11, Opacity = 0.8, VerticalAlignment = VerticalAlignment.Center },
                song, prev, play, next),
        };

        // Sound + network share one tab: one hover highlight, one click (opens the control center).
        var status = new Button
        {
            Style = (Style)Application.Current.Resources["Glass"], ToolTip = "Central de controle",
            Content = new StackPanel { Orientation = Orientation.Horizontal, Children = { sound, net } },
        };
        status.Click += (_, _) => ControlCenter.Toggle();

        // Clock + bell are one button; while the notification panel is open the clock moves into it (big).
        badge.Fill = App.Config.AccentBrush;
        var bell = new Grid { VerticalAlignment = VerticalAlignment.Center, Children = { new TextBlock { Text = "", FontSize = 14 }, badge } };
        var notif = new Button
        {
            Style = (Style)Application.Current.Resources["Glass"], ToolTip = "Notificações",
            Content = new StackPanel { Orientation = Orientation.Horizontal, Children = { bell, clock } },
        };
        notif.Click += (_, _) => NotificationCenter.Toggle();
        NotificationCenter.OpenChanged += open => clock.BeginAnimation(OpacityProperty, new DoubleAnimation(open ? 0 : 1, TimeSpan.FromMilliseconds(200)));

        var left = Row(HorizontalAlignment.Left, menu, title);
        // Background apps' icons right on the bar, like the Windows tray; drag to reorder (shared with the flyout).
        var trayIcons = Tray.View(bar: true, cellW: 30, cellH: 28, iconSize: 16);
        trayIcons.VerticalAlignment = VerticalAlignment.Center;
        var right = Row(HorizontalAlignment.Right, trayIcons, chevron, media, battery, status, notif);

        var grid = new Grid();
        grid.Children.Add(left);
        grid.Children.Add(right);
        var surface = Surface(grid);
        surface.Padding = new Thickness(6, 0, 6, 0);
        surface.ContextMenu = StandardMenu(); // right click anywhere on the bar, like the Windows taskbar
        Content = surface;

        timer.Tick += (_, _) => Tick();
        timer.Start();
        Closed += (_, _) => timer.Stop();
        Tick();
    }

    protected override uint Edge => Native.ABE_TOP;
    protected override double ThicknessDip => 34;
    protected override void Place(Native.RECT r) => MoveTo(r.Left, r.Top, r.Right - r.Left, r.Bottom - r.Top);

    /// The ≡ button: the same standard menu the right click on the bar and the dock opens.
    static void OpenMenu(Button anchor)
    {
        var m = StandardMenu();
        m.PlacementTarget = anchor;
        m.Placement = System.Windows.Controls.Primitives.PlacementMode.Bottom;
        m.IsOpen = true;
    }

    static Button Small(string glyph, string tip, Action click)
    {
        var b = IconButton(glyph, tip, click);
        b.FontSize = 11;
        b.Padding = new Thickness(5, 3, 5, 3);
        return b;
    }

    void Tick()
    {
        clock.Text = DateTime.Now.ToString("ddd d 'de' MMM  HH:mm", Br);

        var fg = Native.GetForegroundWindow();
        title.Text = WindowList.IsAppWindow(fg) && WindowList.IsOn(fg, Screen) ? WindowList.Title(fg) : "";

        var p = Forms.SystemInformation.PowerStatus;
        battery.Text = p.BatteryChargeStatus.HasFlag(Forms.BatteryChargeStatus.NoSystemBattery)
            ? ""
            : $"{(int)(p.BatteryLifePercent * 100)}%{(p.PowerLineStatus == Forms.PowerLineStatus.Online ? " ⚡" : "")}";

        if (tick % 4 == 0) Volume.Reload(); // default output may change (headset, USB)
        sound.Text = SoundGlyph(Volume.Muted ? 0 : Volume.Level);
        if (tick % 10 == 0) { net.Text = NetGlyph(); _ = RefreshBadge(); }
        if (tick % 2 == 0) _ = RefreshMedia();
        tick++;
    }

    /// Speaker with 0–3 waves following the current level.
    public static string SoundGlyph(double level) =>
        level <= 0.001 ? "" : level < 0.34 ? "" : level < 0.67 ? "" : "";

    // Cable, Wi-Fi or offline, from the active interface with a gateway.
    static string NetGlyph()
    {
        var up = NetworkInterface.GetAllNetworkInterfaces().Where(n => n.OperationalStatus == OperationalStatus.Up
            && n.NetworkInterfaceType is not (NetworkInterfaceType.Loopback or NetworkInterfaceType.Tunnel)
            && n.GetIPProperties().GatewayAddresses.Count > 0).ToList();
        if (up.Any(n => n.NetworkInterfaceType != NetworkInterfaceType.Wireless80211)) return "";
        return up.Count > 0 ? "" : "";
    }

    async Task RefreshBadge() => badge.Visibility = (await Notifications.Get()).Count > 0 ? Visibility.Visible : Visibility.Collapsed;

    async Task RefreshMedia()
    {
        if (busy) return;
        busy = true;
        try
        {
            session = await Media.Current();
            GlobalSystemMediaTransportControlsSessionMediaProperties? props = null;
            try { if (session != null) props = await session.TryGetMediaPropertiesAsync(); } catch { }
            bool has = props != null && !string.IsNullOrWhiteSpace(props.Title);
            media.Visibility = has ? Visibility.Visible : Visibility.Collapsed;
            if (!has) return;
            song.Text = props!.Title;
            media.ToolTip = string.IsNullOrWhiteSpace(props.Artist) ? props.Title : $"{props.Title} · {props.Artist}";
            var info = session!.GetPlaybackInfo();
            play.Content = info?.PlaybackStatus == GlobalSystemMediaTransportControlsSessionPlaybackStatus.Playing ? "" : "";
            prev.Visibility = info?.Controls.IsPreviousEnabled == true ? Visibility.Visible : Visibility.Collapsed;
            next.Visibility = info?.Controls.IsNextEnabled == true ? Visibility.Visible : Visibility.Collapsed;
        }
        finally { busy = false; }
    }

    async void Control(Func<GlobalSystemMediaTransportControlsSession, Windows.Foundation.IAsyncOperation<bool>> action)
    {
        if (session == null) return;
        try { await action(session); } catch { }
        await Task.Delay(250);
        await RefreshMedia();
    }
}
