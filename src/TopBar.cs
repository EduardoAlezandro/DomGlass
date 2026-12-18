using System.Globalization;
using System.Net.NetworkInformation;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using Windows.Media.Control;
using System.Windows.Threading;
using Forms = System.Windows.Forms;

namespace DomGlass;

sealed class TopBar : ShellWindow
{
    static readonly CultureInfo Br = new("pt-BR");
    readonly TextBlock title = new() { FontWeight = FontWeights.SemiBold, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(6, 0, 0, 0), TextTrimming = TextTrimming.CharacterEllipsis, MaxWidth = 520 };
    readonly TextBlock clock = new() { FontWeight = FontWeights.SemiBold, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
    readonly TextBlock battery = new() { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 6, 0) };
    readonly Button net;
    readonly System.Windows.Shapes.Ellipse badge = new() { Width = 7, Height = 7, HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Top, Margin = new Thickness(0, 6, 6, 0), IsHitTestVisible = false, Visibility = Visibility.Collapsed };
    readonly Border media;
    readonly TextBlock song = new() { MaxWidth = 260, TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(6, 0, 2, 0) };
    readonly Button play;
    GlobalSystemMediaTransportControlsSession? session;
    bool busy;
    int netTick;
    readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromMilliseconds(500) };

    public TopBar(Forms.Screen screen) : base(screen)
    {
        var left = Row(HorizontalAlignment.Left,
            IconButton("", "Iniciar", Launcher.Toggle),
            title);
        badge.Fill = App.Config.AccentBrush;
        var bell = new Grid { Children = { IconButton("", "Notificações", NotificationCenter.Toggle), badge } };

        // Now-playing pill: whatever app owns the Windows media session (Spotify, browser, player).
        play = IconButton("", "Tocar/pausar", () => Control(m => m.TryTogglePlayPauseAsync()));
        media = new Border
        {
            CornerRadius = new CornerRadius(12), Height = 26, Padding = new Thickness(10, 0, 2, 0), Margin = new Thickness(0, 0, 8, 0),
            Background = new SolidColorBrush(Color.FromArgb(0x1C, 255, 255, 255)), BorderBrush = new SolidColorBrush(Color.FromArgb(0x22, 255, 255, 255)), BorderThickness = new Thickness(1),
            VerticalAlignment = VerticalAlignment.Center, Visibility = Visibility.Collapsed,
            Child = Row(HorizontalAlignment.Left,
                new TextBlock { Text = "", FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"), FontSize = 12, Opacity = 0.8, VerticalAlignment = VerticalAlignment.Center },
                song,
                IconButton("", "Anterior", () => Control(m => m.TrySkipPreviousAsync())),
                play,
                IconButton("", "Próxima", () => Control(m => m.TrySkipNextAsync()))),
        };

        // Chevron points down to the flyout and turns over while it is open.
        var chevron = IconButton("", "Apps em segundo plano", TrayFlyout.Toggle);
        var turn = new RotateTransform();
        chevron.RenderTransformOrigin = new Point(0.5, 0.5);
        chevron.RenderTransform = turn;
        TrayFlyout.OpenChanged += open => turn.BeginAnimation(RotateTransform.AngleProperty,
            new System.Windows.Media.Animation.DoubleAnimation(open ? 180 : 0, TimeSpan.FromMilliseconds(220)) { EasingFunction = new System.Windows.Media.Animation.CubicEase() });

        var right = Row(HorizontalAlignment.Right,
            chevron,
            media,
            battery,
            net = IconButton("", "Central de controle", ControlCenter.Toggle),
            bell,
            IconButton("", "Configurações do DomGlass", SettingsWindow.Open));

        var grid = new Grid();
        grid.Children.Add(left);
        grid.Children.Add(clock);
        grid.Children.Add(right);
        var surface = Surface(grid);
        surface.Padding = new Thickness(6, 0, 6, 0);
        Content = surface;

        timer.Tick += (_, _) => Tick();
        timer.Start();
        Closed += (_, _) => timer.Stop();
        Tick();
    }

    protected override uint Edge => Native.ABE_TOP;
    protected override double ThicknessDip => 34;
    protected override void Place(Native.RECT r) => MoveTo(r.Left, r.Top, r.Right - r.Left, r.Bottom - r.Top);

    void Tick()
    {
        if (netTick++ % 10 == 0) { net.Content = NetGlyph(); _ = RefreshBadge(); }
        if (netTick % 2 == 0) _ = RefreshMedia();
        clock.Text = DateTime.Now.ToString("ddd d 'de' MMM   HH:mm", Br);

        var fg = Native.GetForegroundWindow();
        title.Text = WindowList.IsAppWindow(fg) && WindowList.IsOn(fg, Screen) ? WindowList.Title(fg) : "";

        var p = Forms.SystemInformation.PowerStatus;
        battery.Text = p.BatteryChargeStatus.HasFlag(Forms.BatteryChargeStatus.NoSystemBattery)
            ? ""
            : $"{(int)(p.BatteryLifePercent * 100)}%{(p.PowerLineStatus == Forms.PowerLineStatus.Online ? " ⚡" : "")}";
    }

    // Cabo, Wi-Fi ou sem rede, pela interface ativa com gateway.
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
            GlobalSystemMediaTransportControlsSessionMediaProperties? p = null;
            try { if (session != null) p = await session.TryGetMediaPropertiesAsync(); } catch { }
            bool has = p != null && !string.IsNullOrWhiteSpace(p.Title);
            media.Visibility = has ? Visibility.Visible : Visibility.Collapsed;
            if (!has) return;
            song.Text = string.IsNullOrWhiteSpace(p!.Artist) ? p.Title : $"{p.Title} · {p.Artist}";
            media.ToolTip = song.Text;
            bool playing = session!.GetPlaybackInfo()?.PlaybackStatus == GlobalSystemMediaTransportControlsSessionPlaybackStatus.Playing;
            play.Content = playing ? "" : "";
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
