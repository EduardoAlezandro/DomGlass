using System.Diagnostics;
using System.Net.NetworkInformation;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Shapes;
using System.Windows.Threading;
using Windows.Devices.Radios;
using Windows.Media.Control;
using Forms = System.Windows.Forms;

namespace DomGlass;

/// Control center under the top bar, one clean glass sheet: network, Bluetooth, sound, brightness,
/// quick toggles, now playing, system load and power.
sealed class ControlCenter : GlassPopup
{
    static ControlCenter? instance;
    public static void Warm() => instance ??= new ControlCenter();
    public static void Toggle()
    {
        Warm();
        if (instance!.IsVisible) instance.Dismiss(); else instance.Open();
    }

    const double W = 430;
    static readonly FontFamily IconFont = new("Segoe Fluent Icons, Segoe MDL2 Assets");
    static readonly Brush Divider = Frozen(0x1E);

    readonly StackPanel root = new() { Margin = new Thickness(18, 14, 18, 12) };
    readonly Switch wifiSwitch, btSwitch;
    readonly TextBlock netGlyph = Glyph("", 18), netName = Title(""), netSub = Sub("");
    readonly TextBlock btSub = Sub("");
    readonly Meter volume, bright;
    readonly TextBlock soundGlyph = Glyph("", 18), device = Sub("Saída de áudio"), volumePct = Pct(), brightPct = Pct();
    readonly FrameworkElement brightRow, mediaRow;
    readonly QuickToggle dark, awake, airplane, mute;
    readonly TextBlock mediaTitle = new() { FontWeight = FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis };
    readonly TextBlock mediaArtist = Sub("");
    readonly Button playPause;
    readonly Stat cpu = new("Processador"), mem = new("Memória"), gpu = new("Gráficos");
    readonly TextBlock battery = Sub("");

    readonly DispatcherTimer poll = new() { Interval = TimeSpan.FromMilliseconds(250) };
    Radio? wifiRadio, btRadio;
    GlobalSystemMediaTransportControlsSession? media;
    bool darkOn, awakeOn;
    int tick;
    double brightTarget = -1;
    int brightWorker;

    ControlCenter()
    {
        Width = W;
        SizeToContent = SizeToContent.Height;

        // Header
        var header = new DockPanel { Margin = new Thickness(0, 0, 0, 12) };
        var headIcons = new StackPanel { Orientation = Orientation.Horizontal };
        headIcons.Children.Add(Flat("", "Configurações do Windows", () => Launch("ms-settings:")));
        headIcons.Children.Add(Flat("", "Tela", () => Launch("ms-settings:display")));
        DockPanel.SetDock(headIcons, System.Windows.Controls.Dock.Right);
        header.Children.Add(headIcons);
        header.Children.Add(new TextBlock { Text = "Controles", FontSize = 17, FontWeight = FontWeights.SemiBold, VerticalAlignment = VerticalAlignment.Center });
        root.Children.Add(header);

        // Network | Bluetooth
        wifiSwitch = new Switch(async on => { if (wifiRadio != null) { await Wireless.Toggle(wifiRadio); await RefreshRadios(); } });
        btSwitch = new Switch(async on => { if (btRadio != null) { await Wireless.Toggle(btRadio); await RefreshRadios(); } });
        var net = Half(netGlyph, netName, netSub, wifiSwitch, () => Launch("ms-settings:network"));
        var bt = Half(Glyph("", 18), Title("Bluetooth"), btSub, btSwitch, () => Launch("ms-settings:bluetooth"));
        var pair = new Grid { ColumnDefinitions = { new(), new() { Width = new GridLength(14) }, new() } };
        Grid.SetColumn(bt, 2);
        pair.Children.Add(net);
        pair.Children.Add(bt);
        root.Children.Add(pair);
        root.Children.Add(Line());

        // Sound
        volume = new Meter(v => { Volume.Level = v; if (Volume.Muted) Volume.Muted = false; ShowVolume(); });
        soundGlyph.Cursor = Cursors.Hand;
        soundGlyph.MouseLeftButtonUp += (_, _) => { Volume.Muted = !Volume.Muted; ShowVolume(); };
        root.Children.Add(SliderRow(soundGlyph, Title("Som"), device, volume, volumePct));

        bright = new Meter(v => { brightPct.Text = $"{(int)Math.Round(v * 100)}%"; SetBrightness(v); });
        brightRow = SliderRow(Glyph("", 18), Title("Brilho"), Sub("Monitor"), bright, brightPct);
        brightRow.Visibility = Visibility.Collapsed;
        root.Children.Add(brightRow);
        root.Children.Add(Line());

        // Quick toggles, two columns
        dark = new QuickToggle("", "Modo escuro", () => { darkOn = !darkOn; dark!.Set(darkOn); bool v = darkOn; _ = Task.Run(() => DarkMode.On = v); });
        awake = new QuickToggle("", "Manter acordado", () => { awakeOn = !awakeOn; KeepAwake(awakeOn); awake!.Set(awakeOn); });
        airplane = new QuickToggle("", "Modo avião", async () =>
        {
            bool on = wifiRadio?.State == RadioState.On || btRadio?.State == RadioState.On;
            foreach (var r in new[] { wifiRadio, btRadio }) if (r != null && (r.State == RadioState.On) == on) await Wireless.Toggle(r);
            await RefreshRadios();
        });
        mute = new QuickToggle("", "Mudo", () => { Volume.Muted = !Volume.Muted; ShowVolume(); });
        var toggles = new UniformGrid { Columns = 2, Margin = new Thickness(0, 2, 0, 2) };
        foreach (var t in new[] { dark, awake, airplane, mute }) toggles.Children.Add(t.Row);
        root.Children.Add(toggles);

        // Now playing (only when something plays)
        playPause = Flat("", "Tocar/pausar", async () => { if (media != null) { await media.TryTogglePlayPauseAsync(); await Task.Delay(300); await RefreshMedia(); } });
        var controls = new StackPanel { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center };
        controls.Children.Add(Flat("", "Anterior", async () => { if (media != null) { await media.TrySkipPreviousAsync(); await Task.Delay(400); await RefreshMedia(); } }));
        controls.Children.Add(playPause);
        controls.Children.Add(Flat("", "Próxima", async () => { if (media != null) { await media.TrySkipNextAsync(); await Task.Delay(400); await RefreshMedia(); } }));
        var mediaDock = new DockPanel();
        DockPanel.SetDock(controls, System.Windows.Controls.Dock.Right);
        mediaDock.Children.Add(controls);
        mediaDock.Children.Add(new StackPanel { VerticalAlignment = VerticalAlignment.Center, Children = { mediaTitle, mediaArtist } });
        mediaRow = new StackPanel { Children = { Line(), mediaDock } };
        mediaRow.Visibility = Visibility.Collapsed;
        root.Children.Add(mediaRow);
        root.Children.Add(Line());

        // System load
        var stats = new UniformGrid { Columns = 3, Margin = new Thickness(30, 2, 30, 2) };
        foreach (var s in new[] { cpu, mem, gpu }) stats.Children.Add(s.Panel);
        root.Children.Add(stats);
        root.Children.Add(Line());

        // Footer: battery + power
        var power = new StackPanel { Orientation = Orientation.Horizontal };
        power.Children.Add(Flat("", "Bloquear", () => { Hide(); Power.Lock(); }));
        power.Children.Add(Flat("", "Suspender", () => { Hide(); Power.Sleep(); }));
        power.Children.Add(Flat("", "Reiniciar", () => { Hide(); Power.Restart(); }));
        power.Children.Add(Flat("", "Desligar", () => { Hide(); Power.Off(); }));
        var footer = new DockPanel();
        DockPanel.SetDock(power, System.Windows.Controls.Dock.Right);
        footer.Children.Add(power);
        battery.VerticalAlignment = VerticalAlignment.Center;
        footer.Children.Add(battery);
        root.Children.Add(footer);

        Content = ShellWindow.Surface(root, 18);

        // Keyboard volume keys, CPU/memory: followed while the panel is open.
        poll.Tick += (_, _) =>
        {
            if (tick % 4 == 0) Volume.Reload(); // default output may have changed
            if (!volume.Dragging) ShowVolume();
            if (tick % 4 == 0) _ = RefreshStats();
            tick++;
        };
        IsVisibleChanged += (_, _) => { if (IsVisible) { tick = 0; poll.Start(); } else poll.Stop(); };
    }

    void Open()
    {
        Volume.Reload();
        ShowVolume();
        darkOn = DarkMode.On;
        dark.Set(darkOn);
        awake.Set(awakeOn);
        var p = Forms.SystemInformation.PowerStatus;
        battery.Text = p.BatteryChargeStatus.HasFlag(Forms.BatteryChargeStatus.NoSystemBattery) ? "Na tomada" : $"Bateria {(int)(p.BatteryLifePercent * 100)}%";
        ShowWiredNetwork();

        var (wa, s) = UnderMouse();
        var c = (UIElement)Content;
        c.Measure(new Size(W, double.PositiveInfinity));
        int w = (int)(W * s);
        ShowAt(wa.Right - w - (int)(8 * s), wa.Top + (int)(8 * s), w, (int)Math.Ceiling(c.DesiredSize.Height * s));

        // Slow sources fill in after the panel is on screen.
        _ = RefreshRadios();
        _ = RefreshMedia();
        _ = RefreshBrightness();
        _ = RefreshDevice();
        _ = RefreshStats();
    }

    void ShowVolume()
    {
        bool muted = Volume.Muted;
        double level = Volume.Level;
        volume.Value = muted ? 0 : level;
        volumePct.Text = muted ? "Mudo" : $"{(int)Math.Round(level * 100)}%";
        soundGlyph.Text = TopBar.SoundGlyph(muted ? 0 : level);
        mute.Set(muted);
    }

    void ShowWiredNetwork()
    {
        var up = NetworkInterface.GetAllNetworkInterfaces().FirstOrDefault(n => n.OperationalStatus == OperationalStatus.Up
            && n.NetworkInterfaceType is not (NetworkInterfaceType.Loopback or NetworkInterfaceType.Tunnel)
            && n.GetIPProperties().GatewayAddresses.Count > 0);
        bool wifi = up?.NetworkInterfaceType == NetworkInterfaceType.Wireless80211;
        netGlyph.Text = up == null ? "" : wifi ? "" : "";
        netName.Text = wifi ? "Wi-Fi" : "Ethernet";
        netSub.Text = up == null ? "Sem conexão" : wifi ? Wireless.NetworkName() ?? "Conectado" : "Conectado";
    }

    async Task RefreshRadios()
    {
        wifiRadio ??= await Wireless.Find(RadioKind.WiFi);
        btRadio ??= await Wireless.Find(RadioKind.Bluetooth);
        bool wOn = wifiRadio?.State == RadioState.On, bOn = btRadio?.State == RadioState.On;
        ShowWiredNetwork();
        // Desktop on cable: the switch shows the wired link and can't be flipped.
        wifiSwitch.Set(wifiRadio == null ? netSub.Text != "Sem conexão" : wOn, enabled: wifiRadio != null);
        btSwitch.Set(bOn, enabled: btRadio != null);
        btSub.Text = btRadio == null ? "Indisponível" : bOn ? "Ligado" : "Desligado";
        bool anyRadio = wifiRadio != null || btRadio != null;
        airplane.Set(anyRadio && !wOn && !bOn, enabled: anyRadio);
    }

    async Task RefreshDevice()
    {
        try
        {
            var id = Windows.Media.Devices.MediaDevice.GetDefaultAudioRenderId(Windows.Media.Devices.AudioDeviceRole.Default);
            device.Text = (await Windows.Devices.Enumeration.DeviceInformation.CreateFromIdAsync(id)).Name;
        }
        catch { device.Text = "Saída de áudio"; }
    }

    async Task RefreshMedia()
    {
        media = await Media.Current();
        GlobalSystemMediaTransportControlsSessionMediaProperties? props = null;
        try { if (media != null) props = await media.TryGetMediaPropertiesAsync(); } catch { }
        bool has = props != null && !string.IsNullOrWhiteSpace(props.Title);
        mediaRow.Visibility = has ? Visibility.Visible : Visibility.Collapsed;
        if (!has) return;
        mediaTitle.Text = props!.Title;
        mediaArtist.Text = props.Artist;
        bool playing = media!.GetPlaybackInfo()?.PlaybackStatus == GlobalSystemMediaTransportControlsSessionPlaybackStatus.Playing;
        playPause.Content = playing ? "" : "";
    }

    async Task RefreshBrightness()
    {
        var level = await Task.Run(Brightness.Load);
        brightRow.Visibility = level is null ? Visibility.Collapsed : Visibility.Visible;
        if (level is double v) { bright.Value = v; brightPct.Text = $"{(int)Math.Round(v * 100)}%"; }
    }

    async Task RefreshStats()
    {
        var (c, used, total, g) = await Task.Run(() => (SystemStats.Cpu(), SystemStats.MemoryUsedGb(out var t), SystemStats.TotalGb, SystemStats.Gpu()));
        cpu.Set($"{c:0}%", c / 100);
        mem.Set($"{used:0.0} GB", total > 0 ? used / total : 0);
        gpu.Set(g is double gv ? $"{gv:0}%" : "—", (g ?? 0) / 100);
    }

    /// DDC/CI is slow: one background worker applies only the latest value.
    void SetBrightness(double v)
    {
        Volatile.Write(ref brightTarget, v);
        if (Interlocked.Exchange(ref brightWorker, 1) == 1) return;
        Task.Run(() =>
        {
            double applied = -1;
            while (true)
            {
                var t = Volatile.Read(ref brightTarget);
                if (t == applied) break;
                Brightness.Set(t);
                applied = t;
            }
            brightWorker = 0;
        });
    }

    [DllImport("kernel32.dll")] static extern uint SetThreadExecutionState(uint flags);
    /// Keeps the PC and screen awake while on (ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED), on the UI thread.
    static void KeepAwake(bool on) => SetThreadExecutionState(on ? 0x80000003 : 0x80000000);

    void Launch(string target)
    {
        Dismiss();
        try { Process.Start(new ProcessStartInfo(target) { UseShellExecute = true }); } catch { }
    }

    // ---------- building blocks ----------

    static Brush Frozen(byte alpha) { var b = new SolidColorBrush(Color.FromArgb(alpha, 255, 255, 255)); b.Freeze(); return b; }
    static TextBlock Glyph(string g, double size) => new() { Text = g, FontFamily = IconFont, FontSize = size, Width = 26, VerticalAlignment = VerticalAlignment.Center, TextAlignment = TextAlignment.Center };
    static TextBlock Title(string t) => new() { Text = t, FontWeight = FontWeights.SemiBold, FontSize = 13.5, TextTrimming = TextTrimming.CharacterEllipsis };
    static TextBlock Sub(string t) => new() { Text = t, FontSize = 11.5, Opacity = 0.6, TextTrimming = TextTrimming.CharacterEllipsis };
    static TextBlock Pct() => new() { FontSize = 12.5, Opacity = 0.85, Width = 40, TextAlignment = TextAlignment.Right, VerticalAlignment = VerticalAlignment.Center };
    static Border Line() => new() { Height = 1, Background = Divider, Margin = new Thickness(0, 12, 0, 12) };

    static Button Flat(string glyph, string tip, Action click) => Flat(glyph, tip, () => { click(); return Task.CompletedTask; });
    static Button Flat(string glyph, string tip, Func<Task> click)
    {
        var b = new Button { Content = glyph, ToolTip = tip, Style = (Style)Application.Current.Resources["Glass"], FontSize = 15 };
        b.Click += async (_, _) => await click();
        return b;
    }

    /// Icon, title over subtitle, switch at the right. Clicking the text opens its settings page.
    static FrameworkElement Half(TextBlock glyph, TextBlock title, TextBlock sub, Switch sw, Action open)
    {
        var text = new StackPanel { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(8, 0, 8, 0), Children = { title, sub }, Cursor = Cursors.Hand, Background = Brushes.Transparent };
        text.MouseLeftButtonUp += (_, _) => open();
        var d = new DockPanel();
        DockPanel.SetDock(glyph, System.Windows.Controls.Dock.Left);
        DockPanel.SetDock(sw.View, System.Windows.Controls.Dock.Right);
        d.Children.Add(glyph);
        d.Children.Add(sw.View);
        d.Children.Add(text);
        return d;
    }

    static FrameworkElement SliderRow(TextBlock glyph, TextBlock title, TextBlock sub, Meter meter, TextBlock pct)
    {
        var label = new StackPanel { VerticalAlignment = VerticalAlignment.Center, Width = 112, Margin = new Thickness(8, 0, 10, 0), Children = { title, sub } };
        var d = new DockPanel { Margin = new Thickness(0, 4, 0, 4) };
        DockPanel.SetDock(glyph, System.Windows.Controls.Dock.Left);
        DockPanel.SetDock(label, System.Windows.Controls.Dock.Left);
        DockPanel.SetDock(pct, System.Windows.Controls.Dock.Right);
        d.Children.Add(glyph);
        d.Children.Add(label);
        d.Children.Add(pct);
        d.Children.Add(meter.View);
        return d;
    }

    /// iOS-style switch: pill track, sliding knob, accent when on.
    sealed class Switch
    {
        public readonly Border View;
        readonly TranslateTransform knob = new();
        readonly SolidColorBrush track = new(Color.FromArgb(0x38, 255, 255, 255));
        bool on;

        public Switch(Func<bool, Task> changed)
        {
            var dot = new Ellipse { Width = 16, Height = 16, Fill = Brushes.White, HorizontalAlignment = HorizontalAlignment.Left, Margin = new Thickness(2, 0, 0, 0), RenderTransform = knob };
            View = new Border { Width = 38, Height = 20, CornerRadius = new CornerRadius(10), Background = track, Child = dot, Cursor = Cursors.Hand, VerticalAlignment = VerticalAlignment.Center };
            View.MouseLeftButtonUp += async (_, _) => { if (View.IsEnabled) { Set(!on); await changed(on); } };
        }

        public void Set(bool value, bool enabled = true)
        {
            on = value;
            View.IsEnabled = enabled;
            View.Opacity = enabled ? 1 : 0.4;
            var ease = new CubicEase { EasingMode = EasingMode.EaseOut };
            knob.BeginAnimation(TranslateTransform.XProperty, new DoubleAnimation(on ? 18 : 0, TimeSpan.FromMilliseconds(200)) { EasingFunction = ease });
            var target = on ? ((SolidColorBrush)App.Config.AccentBrush).Color : Color.FromArgb(0x38, 255, 255, 255);
            track.BeginAnimation(SolidColorBrush.ColorProperty, new ColorAnimation(target, TimeSpan.FromMilliseconds(200)));
        }
    }

    /// Quick toggle row: icon + label + "Ligado/Desligado"; icon takes the accent when on.
    sealed class QuickToggle
    {
        public readonly Border Row;
        readonly TextBlock icon, state;

        public QuickToggle(string glyph, string label, Action click) : this(glyph, label, () => { click(); return Task.CompletedTask; }) { }
        public QuickToggle(string glyph, string label, Func<Task> click)
        {
            icon = Glyph(glyph, 17);
            state = new TextBlock { FontSize = 11.5, Opacity = 0.55, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(6, 0, 4, 0) };
            var d = new DockPanel();
            DockPanel.SetDock(icon, System.Windows.Controls.Dock.Left);
            DockPanel.SetDock(state, System.Windows.Controls.Dock.Right);
            d.Children.Add(icon);
            d.Children.Add(state);
            d.Children.Add(new TextBlock { Text = label, FontWeight = FontWeights.SemiBold, FontSize = 13, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(8, 0, 0, 0), TextTrimming = TextTrimming.CharacterEllipsis });
            Row = new Border { Child = d, Padding = new Thickness(4, 7, 4, 7), Margin = new Thickness(0, 0, 8, 0), CornerRadius = new CornerRadius(10), Background = Brushes.Transparent, Cursor = Cursors.Hand };
            Row.MouseEnter += (_, _) => Row.Background = Frozen(0x14);
            Row.MouseLeave += (_, _) => Row.Background = Brushes.Transparent;
            Row.MouseLeftButtonUp += async (_, _) => { if (Row.IsEnabled) await click(); };
        }

        public void Set(bool on, bool enabled = true)
        {
            state.Text = on ? "Ligado" : "Desligado";
            icon.Foreground = on ? App.Config.AccentBrush : Brushes.White;
            Row.IsEnabled = enabled;
            Row.Opacity = enabled ? 1 : 0.4;
        }
    }

    /// Segmented level meter (thin vertical ticks). Click or drag anywhere on it.
    sealed class Meter
    {
        const int Ticks = 26;
        public readonly Grid View = new() { Height = 22, Background = Brushes.Transparent, Cursor = Cursors.Hand, VerticalAlignment = VerticalAlignment.Center };
        readonly Rectangle[] bars = new Rectangle[Ticks];
        double value;
        public bool Dragging { get; private set; }

        public Meter(Action<double> changed)
        {
            var row = new UniformGrid { Rows = 1, Columns = Ticks, IsHitTestVisible = false };
            for (int i = 0; i < Ticks; i++) row.Children.Add(bars[i] = new Rectangle { Width = 3, Height = 18, RadiusX = 1.5, RadiusY = 1.5, Fill = Brushes.White });
            View.Children.Add(row);
            void Pick(MouseEventArgs e)
            {
                var v = Math.Clamp(e.GetPosition(View).X / Math.Max(1, View.ActualWidth), 0, 1);
                Value = v;
                changed(v);
            }
            View.MouseLeftButtonDown += (_, e) => { Dragging = true; View.CaptureMouse(); Pick(e); };
            View.MouseMove += (_, e) => { if (Dragging) Pick(e); };
            View.MouseLeftButtonUp += (_, _) => { Dragging = false; View.ReleaseMouseCapture(); };
        }

        public double Value
        {
            get => value;
            set
            {
                this.value = value;
                int lit = (int)Math.Round(value * Ticks);
                for (int i = 0; i < Ticks; i++) bars[i].Opacity = i < lit ? 0.95 : 0.22;
            }
        }
    }

    /// Value over a dot meter over a caption (CPU, memory, GPU).
    sealed class Stat
    {
        public readonly StackPanel Panel = new() { HorizontalAlignment = HorizontalAlignment.Center };
        readonly TextBlock value = new() { FontWeight = FontWeights.SemiBold, FontSize = 13.5, HorizontalAlignment = HorizontalAlignment.Center, Text = "—" };
        readonly Ellipse[] dots = new Ellipse[6];

        public Stat(string caption)
        {
            var grid = new UniformGrid { Rows = 2, Columns = 3, Width = 24, Height = 14, Margin = new Thickness(0, 5, 0, 5), HorizontalAlignment = HorizontalAlignment.Center };
            for (int i = 0; i < 6; i++) grid.Children.Add(dots[i] = new Ellipse { Width = 4, Height = 4, Fill = Brushes.White, Opacity = 0.22 });
            Panel.Children.Add(value);
            Panel.Children.Add(grid);
            Panel.Children.Add(new TextBlock { Text = caption, FontSize = 11.5, Opacity = 0.6, HorizontalAlignment = HorizontalAlignment.Center });
        }

        public void Set(string text, double fraction)
        {
            value.Text = text;
            int lit = (int)Math.Ceiling(Math.Clamp(fraction, 0, 1) * 6);
            for (int i = 0; i < 6; i++) dots[i].Opacity = i < lit ? 0.95 : 0.22;
        }
    }
}

/// CPU (GetSystemTimes deltas), memory (GlobalMemoryStatusEx) and GPU 3D engine load (performance counters).
static class SystemStats
{
    [DllImport("kernel32.dll")] static extern bool GetSystemTimes(out long idle, out long kernel, out long user);
    [StructLayout(LayoutKind.Sequential)]
    struct MEMORYSTATUSEX { public uint Length, Load; public ulong Total, Avail, TotalPage, AvailPage, TotalVirtual, AvailVirtual, AvailExtended; }
    [DllImport("kernel32.dll")] static extern bool GlobalMemoryStatusEx(ref MEMORYSTATUSEX m);

    static long lastIdle, lastTotal;
    public static double TotalGb { get; private set; }

    public static double Cpu()
    {
        if (!GetSystemTimes(out var idle, out var kernel, out var user)) return 0;
        long total = kernel + user; // kernel time includes idle
        long dTotal = total - lastTotal, dIdle = idle - lastIdle;
        lastTotal = total; lastIdle = idle;
        return dTotal <= 0 ? 0 : Math.Clamp(100.0 * (dTotal - dIdle) / dTotal, 0, 100);
    }

    public static double MemoryUsedGb(out double total)
    {
        var m = new MEMORYSTATUSEX { Length = (uint)Marshal.SizeOf<MEMORYSTATUSEX>() };
        GlobalMemoryStatusEx(ref m);
        total = TotalGb = m.Total / 1073741824.0;
        return (m.Total - m.Avail) / 1073741824.0;
    }

    static PerformanceCounter[]? gpu;
    static DateTime gpuBuilt;

    // ponytail: counters for "engtype_3D" instances rebuilt every 10 s (apps come and go); ETW would be exact but heavy.
    public static double? Gpu()
    {
        try
        {
            if (gpu == null || DateTime.Now - gpuBuilt > TimeSpan.FromSeconds(10))
            {
                gpu = new PerformanceCounterCategory("GPU Engine").GetInstanceNames()
                    .Where(n => n.EndsWith("engtype_3D", StringComparison.OrdinalIgnoreCase))
                    .Select(n => new PerformanceCounter("GPU Engine", "Utilization Percentage", n, true)).ToArray();
                gpuBuilt = DateTime.Now;
                foreach (var c in gpu) c.NextValue(); // first sample is always 0
            }
            double sum = 0;
            foreach (var c in gpu) { try { sum += c.NextValue(); } catch { } }
            return Math.Clamp(sum, 0, 100);
        }
        catch { return null; }
    }
}
