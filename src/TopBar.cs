using System.Globalization;
using System.Net.NetworkInformation;
using System.Windows;
using System.Windows.Controls;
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
    int netTick;
    readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromMilliseconds(500) };

    public TopBar(Forms.Screen screen) : base(screen)
    {
        var left = Row(HorizontalAlignment.Left,
            IconButton("", "Iniciar", Launcher.Toggle),
            title);
        var right = Row(HorizontalAlignment.Right,
            battery,
            net = IconButton("", "Central de controle", ControlCenter.Toggle),
            IconButton("", "Notificações", () => Native.SendKeys(Native.VK_LWIN, (byte)'N')),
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
        if (netTick++ % 10 == 0) net.Content = NetGlyph();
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
}
