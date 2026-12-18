using System.Diagnostics;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using Windows.Devices.Radios;
using Windows.Media.Control;
using Forms = System.Windows.Forms;

namespace DomGlass;

/// Control center under the top bar: Wi-Fi, Bluetooth, dark mode, volume, brightness, media and power.
sealed class ControlCenter : GlassPopup
{
    static ControlCenter? instance;
    public static void Warm() => instance ??= new ControlCenter();
    public static void Toggle()
    {
        Warm();
        if (instance!.IsVisible) instance.Dismiss(); else instance.Open();
    }

    const double W = 360;
    static readonly FontFamily IconFont = new("Segoe Fluent Icons, Segoe MDL2 Assets");
    static readonly Brush CardFill = Frozen(0x0F), CardRim = Frozen(0x1C), OffFill = Frozen(0x24);
    static readonly Color OffColor = Color.FromArgb(0x24, 0xFF, 0xFF, 0xFF);

    readonly StackPanel root = new() { Margin = new Thickness(8) };
    readonly Tile wifi, bluetooth, dark;
    readonly Slider volume = new() { Minimum = 0, Maximum = 100, IsMoveToPointEnabled = true, VerticalAlignment = VerticalAlignment.Center };
    readonly Slider bright = new() { Minimum = 0, Maximum = 100, IsMoveToPointEnabled = true, VerticalAlignment = VerticalAlignment.Center };
    readonly Button mute;
    readonly Border brightCard, mediaCard;
    readonly TextBlock mediaTitle = new() { FontWeight = FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis };
    readonly TextBlock mediaArtist = new() { Opacity = 0.7, FontSize = 12, TextTrimming = TextTrimming.CharacterEllipsis };
    readonly Button playPause;
    readonly TextBlock battery = new() { Opacity = 0.8, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(8, 0, 0, 0) };

    readonly System.Windows.Threading.DispatcherTimer poll = new() { Interval = TimeSpan.FromMilliseconds(250) };
    bool darkOn;
    int syncTick;
    Radio? wifiRadio, btRadio;
    GlobalSystemMediaTransportControlsSession? media;
    bool loading;
    double brightTarget = -1;
    int brightWorker;

    ControlCenter()
    {
        // Without a radio (desktop on cable) the tile shows the wired connection and opens its settings.
        wifi = new Tile("", "Wi-Fi", async () =>
        {
            if (wifiRadio != null) { await Wireless.Toggle(wifiRadio); await RefreshRadios(); }
            else { Hide(); Open("ms-settings:network"); }
        });
        bluetooth = new Tile("", "Bluetooth", async () =>
        {
            if (btRadio != null) { await Wireless.Toggle(btRadio); await RefreshRadios(); }
            else { Hide(); Open("ms-settings:bluetooth"); }
        });
        SizeToContent = SizeToContent.Height; // rows that appear later (media, brightness) grow the panel downward
        Width = W;
        // Volume keys on the keyboard change the level behind our back: follow it while the panel is open.
        poll.Tick += (_, _) => SyncVolume();
        IsVisibleChanged += (_, _) => { if (IsVisible) poll.Start(); else poll.Stop(); };
        // The tile flips instantly; writing the theme and notifying every open window (slow) happens off the UI thread.
        dark = new Tile("", "Modo escuro", () =>
        {
            darkOn = !darkOn;
            dark!.Set(darkOn, darkOn ? "Ligado" : "Desligado");
            bool value = darkOn;
            return Task.Run(() => DarkMode.On = value);
        });
        var settings = new Tile("", "Ajustes", () => { Dismiss(); Open("ms-settings:"); return Task.CompletedTask; });
        settings.Set(false, "Windows");

        root.Children.Add(Pair(wifi.Button, bluetooth.Button));
        root.Children.Add(Pair(dark.Button, settings.Button));

        mute = IconButton("", "Mudo", () => { Volume.Muted = !Volume.Muted; ShowMute(); });
        volume.ValueChanged += (_, e) => { if (!loading) { Volume.Level = e.NewValue / 100; if (Volume.Muted) { Volume.Muted = false; ShowMute(); } } };
        root.Children.Add(Card(SliderRow(mute, volume), "Som"));

        bright.ValueChanged += (_, e) => { if (!loading) SetBrightness(e.NewValue / 100); };
        brightCard = Card(SliderRow(Glyph(""), bright), "Brilho");
        brightCard.Visibility = Visibility.Collapsed;
        root.Children.Add(brightCard);

        playPause = IconButton("", "Tocar/pausar", async () => { if (media != null) { await media.TryTogglePlayPauseAsync(); await Task.Delay(300); await RefreshMedia(); } });
        var controls = Row(
            IconButton("", "Anterior", async () => { if (media != null) { await media.TrySkipPreviousAsync(); await Task.Delay(400); await RefreshMedia(); } }),
            playPause,
            IconButton("", "Próxima", async () => { if (media != null) { await media.TrySkipNextAsync(); await Task.Delay(400); await RefreshMedia(); } }));
        var info = new StackPanel { VerticalAlignment = VerticalAlignment.Center, Children = { mediaTitle, mediaArtist } };
        var mediaRow = new DockPanel();
        DockPanel.SetDock(controls, System.Windows.Controls.Dock.Right);
        mediaRow.Children.Add(controls);
        mediaRow.Children.Add(info);
        mediaCard = Card(mediaRow, "Tocando agora");
        mediaCard.Visibility = Visibility.Collapsed;
        root.Children.Add(mediaCard);

        var power = Row(
            IconButton("", "Bloquear", () => { Hide(); Power.Lock(); }),
            IconButton("", "Suspender", () => { Hide(); Power.Sleep(); }),
            IconButton("", "Reiniciar", () => { Hide(); Power.Restart(); }),
            IconButton("", "Desligar", () => { Hide(); Power.Off(); }));
        var footer = new DockPanel { Margin = new Thickness(4, 6, 4, 0) };
        DockPanel.SetDock(power, System.Windows.Controls.Dock.Right);
        footer.Children.Add(power);
        footer.Children.Add(battery);
        root.Children.Add(footer);

        Content = ShellWindow.Surface(root, 8);
    }

    void Open()
    {
        loading = true;
        Volume.Reload();
        volume.Value = Volume.Level * 100;
        ShowMute();
        darkOn = DarkMode.On;
        dark.Set(darkOn, darkOn ? "Ligado" : "Desligado");
        var p = Forms.SystemInformation.PowerStatus;
        battery.Text = p.BatteryChargeStatus.HasFlag(Forms.BatteryChargeStatus.NoSystemBattery) ? "" : $"Bateria {(int)(p.BatteryLifePercent * 100)}%";
        loading = false;

        var (wa, s) = UnderMouse();
        var (w, h) = Size(s);
        ShowAt(wa.Right - w - (int)(8 * s), wa.Top + (int)(8 * s), w, h);

        // Slow sources fill in after the panel is already on screen.
        _ = RefreshRadios();
        _ = RefreshMedia();
        _ = RefreshBrightness();
    }

    (int W, int H) Size(double s)
    {
        var c = (UIElement)Content;
        c.Measure(new Size(W, double.PositiveInfinity));
        return ((int)(W * s), (int)Math.Ceiling(c.DesiredSize.Height * s));
    }

    async Task RefreshRadios()
    {
        wifiRadio ??= await Wireless.Find(RadioKind.WiFi);
        btRadio ??= await Wireless.Find(RadioKind.Bluetooth);
        bool wOn = wifiRadio?.State == RadioState.On, bOn = btRadio?.State == RadioState.On;
        if (wifiRadio == null)
        {
            var net = Wireless.NetworkName();
            wifi.Set(net != null, net ?? "Sem conexão", title: "Rede", glyph: "");
        }
        else wifi.Set(wOn, wOn ? Wireless.NetworkName() ?? "Ligado" : "Desligado");
        bluetooth.Set(bOn, btRadio == null ? "Sem adaptador" : bOn ? "Ligado" : "Desligado");
    }

    async Task RefreshMedia()
    {
        media = await Media.Current();
        GlobalSystemMediaTransportControlsSessionMediaProperties? props = null;
        try { if (media != null) props = await media.TryGetMediaPropertiesAsync(); } catch { }
        bool has = props != null && !string.IsNullOrWhiteSpace(props.Title);
        mediaCard.Visibility = has ? Visibility.Visible : Visibility.Collapsed;
        if (has)
        {
            mediaTitle.Text = props!.Title;
            mediaArtist.Text = props.Artist;
            bool playing = media!.GetPlaybackInfo()?.PlaybackStatus == GlobalSystemMediaTransportControlsSessionPlaybackStatus.Playing;
            playPause.Content = playing ? "" : "";
        }
    }

    async Task RefreshBrightness()
    {
        var level = await Task.Run(Brightness.Load);
        brightCard.Visibility = level is null ? Visibility.Collapsed : Visibility.Visible;
        if (level is double v) { loading = true; bright.Value = v * 100; loading = false; }
    }

    /// DDC/CI is slow: one background worker applies only the latest slider value.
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

    void ShowMute() => mute.Content = Volume.Muted ? "" : "";

    void SyncVolume()
    {
        if (volume.IsMouseCaptureWithin) return; // the user is dragging it
        if (syncTick++ % 4 == 0) Volume.Reload(); // a different default output (headset, USB) would otherwise freeze the slider
        var level = Volume.Level * 100;
        if (Math.Abs(level - volume.Value) > 0.5) { loading = true; volume.Value = level; loading = false; }
        ShowMute();
    }

    static void Open(string target)
    {
        try { Process.Start(new ProcessStartInfo(target) { UseShellExecute = true }); } catch { }
    }

    // ---- small building blocks ----

    static Brush Frozen(byte alpha) { var b = new SolidColorBrush(Color.FromArgb(alpha, 255, 255, 255)); b.Freeze(); return b; }

    static Border Card(UIElement child, string? title = null)
    {
        var body = new StackPanel();
        if (title != null) body.Children.Add(new TextBlock { Text = title, FontWeight = FontWeights.SemiBold, FontSize = 12, Opacity = 0.75, Margin = new Thickness(2, 0, 0, 6) });
        body.Children.Add(child);
        return new Border { Child = body, Background = CardFill, BorderBrush = CardRim, BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(12), Padding = new Thickness(12, 10, 12, 10), Margin = new Thickness(4) };
    }

    static Grid Pair(UIElement a, UIElement b)
    {
        var g = new Grid { ColumnDefinitions = { new ColumnDefinition(), new ColumnDefinition() } };
        Grid.SetColumn(b, 1);
        g.Children.Add(a);
        g.Children.Add(b);
        return g;
    }

    static DockPanel SliderRow(UIElement icon, Slider slider)
    {
        var row = new DockPanel();
        DockPanel.SetDock(icon, System.Windows.Controls.Dock.Left);
        row.Children.Add(icon);
        slider.Margin = new Thickness(8, 0, 4, 0);
        row.Children.Add(slider);
        return row;
    }

    static StackPanel Row(params UIElement[] items)
    {
        var p = new StackPanel { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center };
        foreach (var i in items) p.Children.Add(i);
        return p;
    }

    static TextBlock Glyph(string g) => new() { Text = g, FontFamily = IconFont, FontSize = 16, Width = 32, TextAlignment = TextAlignment.Center, VerticalAlignment = VerticalAlignment.Center };

    static Button IconButton(string glyph, string tip, Action click) => IconButton(glyph, tip, () => { click(); return Task.CompletedTask; });
    static Button IconButton(string glyph, string tip, Func<Task> click)
    {
        var b = new Button { Content = glyph, ToolTip = tip, Style = (Style)Application.Current.Resources["Glass"], FontSize = 15 };
        b.Click += async (_, _) => await click();
        return b;
    }

    /// Big round-icon toggle like the macOS/iOS control center.
    sealed class Tile
    {
        public readonly Button Button;
        readonly Border circle;
        readonly TextBlock icon, name;
        readonly TextBlock sub = new() { FontSize = 11.5, Opacity = 0.7, TextTrimming = TextTrimming.CharacterEllipsis };

        public Tile(string glyph, string title, Func<Task> click)
        {
            icon = new TextBlock { Text = glyph, FontFamily = IconFont, FontSize = 15, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
            circle = new Border { Width = 36, Height = 36, CornerRadius = new CornerRadius(18), Background = fill, Child = icon };
            name = new TextBlock { Text = title, FontWeight = FontWeights.SemiBold, FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI"), FontSize = 13 };
            var text = new StackPanel { VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(10, 0, 0, 0) };
            text.Children.Add(name);
            text.Children.Add(sub);
            var row = new DockPanel { Width = 128 };
            DockPanel.SetDock(circle, System.Windows.Controls.Dock.Left);
            row.Children.Add(circle);
            row.Children.Add(text);
            Button = new Button
            {
                Content = row, Style = (Style)Application.Current.Resources["Glass"], Padding = new Thickness(10),
                Margin = new Thickness(4), Background = CardFill, FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI"),
            };
            Button.Click += async (_, _) => await click();
        }

        readonly SolidColorBrush fill = new(OffColor);

        /// On: the circle eases into the accent color and glows; off: back to frosted white.
        public void Set(bool on, string subtitle, string? title = null, string? glyph = null)
        {
            var accent = (App.Config.AccentBrush as SolidColorBrush)?.Color ?? Colors.MediumPurple;
            fill.BeginAnimation(SolidColorBrush.ColorProperty, new System.Windows.Media.Animation.ColorAnimation(on ? accent : OffColor, TimeSpan.FromMilliseconds(260)));
            circle.Effect = on ? new System.Windows.Media.Effects.DropShadowEffect { Color = accent, BlurRadius = 16, ShadowDepth = 0, Opacity = 0.75 } : null;
            sub.Text = subtitle;
            if (title != null) name.Text = title;
            if (glyph != null) icon.Text = glyph;
        }
    }
}
