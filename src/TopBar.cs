using System.Globalization;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Threading;
using Forms = System.Windows.Forms;

namespace Vitral;

sealed class TopBar : ShellWindow
{
    static readonly CultureInfo Br = new("pt-BR");
    readonly TextBlock title = new() { FontWeight = FontWeights.SemiBold, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(6, 0, 0, 0), TextTrimming = TextTrimming.CharacterEllipsis, MaxWidth = 520 };
    readonly TextBlock clock = new() { FontWeight = FontWeights.SemiBold, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
    readonly TextBlock battery = new() { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 6, 0) };
    readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromMilliseconds(500) };

    public TopBar(Forms.Screen screen) : base(screen)
    {
        var left = Row(HorizontalAlignment.Left,
            IconButton("", "Iniciar", () => Native.SendKeys(Native.VK_LWIN)),
            title);
        var right = Row(HorizontalAlignment.Right,
            battery,
            IconButton("", "Wi-Fi, som e bateria", () => Native.SendKeys(Native.VK_LWIN, (byte)'A')),
            IconButton("", "Notificações", () => Native.SendKeys(Native.VK_LWIN, (byte)'N')),
            IconButton("", "Configurações do Vitral", SettingsWindow.Open));

        var grid = new Grid();
        grid.Children.Add(left);
        grid.Children.Add(clock);
        grid.Children.Add(right);
        Content = new Border { Background = Tint, Padding = new Thickness(6, 0, 6, 0), Child = grid };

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
        clock.Text = DateTime.Now.ToString("ddd d 'de' MMM   HH:mm", Br);

        var fg = Native.GetForegroundWindow();
        title.Text = WindowList.IsAppWindow(fg) && WindowList.IsOn(fg, Screen) ? WindowList.Title(fg) : "";

        var p = Forms.SystemInformation.PowerStatus;
        battery.Text = p.BatteryChargeStatus.HasFlag(Forms.BatteryChargeStatus.NoSystemBattery)
            ? ""
            : $"{(int)(p.BatteryLifePercent * 100)}%{(p.PowerLineStatus == Forms.PowerLineStatus.Online ? " ⚡" : "")}";
    }
}
