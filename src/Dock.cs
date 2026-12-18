using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Threading;
using Forms = System.Windows.Forms;

namespace Vitral;

sealed class Dock : ShellWindow
{
    const double DockHeight = 60, Gap = 8;
    static readonly StringComparer Ci = StringComparer.OrdinalIgnoreCase;

    readonly StackPanel items = new() { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(6, 0, 6, 0) };
    readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromSeconds(1) };
    Native.RECT reserved;
    string signature = "";

    // Auto-hide: the dock floats over windows and slides up when the mouse touches the bottom edge.
    readonly DispatcherTimer hover = new() { Interval = TimeSpan.FromMilliseconds(80) };
    readonly DispatcherTimer anim = new() { Interval = TimeSpan.FromMilliseconds(15) };
    const int Frames = 10;
    bool shown = true;
    int dockX, dockW, dockH, shownY, hiddenY, curY, fromY, toY, frame;
    DateTime lastNear = DateTime.Now;

    public Dock(Forms.Screen screen) : base(screen)
    {
        Content = Surface(items);
        // ponytail: 1s polling of the window list; SetWinEventHook would make it instant.
        timer.Tick += (_, _) => Refresh();
        timer.Start();
        // ponytail: 80 ms cursor polling (one GetCursorPos) drives auto-hide; a low-level mouse hook would be event-driven.
        hover.Tick += (_, _) => Hover();
        anim.Tick += (_, _) => Step();
        Loaded += (_, _) => hover.Start(); // shows briefly at start, then tucks away
        Closed += (_, _) => { timer.Stop(); hover.Stop(); anim.Stop(); };
    }

    protected override uint Edge => Native.ABE_BOTTOM;
    protected override double ThicknessDip => DockHeight + Gap * 2;
    protected override bool ReservesSpace => false;
    protected override void Place(Native.RECT r) { reserved = r; Refresh(force: true); }

    void Hover()
    {
        var p = Forms.Cursor.Position;
        var b = Screen.Bounds;
        bool onScreen = p.X >= b.Left && p.X < b.Right && p.Y >= b.Top && p.Y < b.Bottom;
        bool atEdge = onScreen && p.Y >= b.Bottom - 2;
        bool overDock = onScreen && shown && p.X >= dockX - 24 && p.X <= dockX + dockW + 24 && p.Y >= shownY - 24;
        bool menuOpen = items.Children.OfType<Button>().Any(x => x.ContextMenu?.IsOpen == true);
        if (atEdge || overDock || menuOpen) lastNear = DateTime.Now;

        if (!shown && atEdge) Slide(true);
        else if (shown && (DateTime.Now - lastNear).TotalMilliseconds > 700) Slide(false);
    }

    void Slide(bool show)
    {
        shown = show;
        fromY = curY;
        toY = show ? shownY : hiddenY;
        frame = 0;
        if (show) Native.ShowWindow(Hwnd, 4); // SW_SHOWNOACTIVATE
        anim.Start();
    }

    void Step()
    {
        frame++;
        double t = 1 - Math.Pow(1 - frame / (double)Frames, 3); // ease-out
        curY = (int)Math.Round(fromY + (toY - fromY) * t);
        MoveTo(dockX, curY, dockW, dockH);
        if (frame < Frames) return;
        anim.Stop();
        if (!shown) Native.ShowWindow(Hwnd, Native.SW_HIDE);
    }

    /// Pinned apps first (in pin order), then running apps that aren't pinned, each exe once.
    public static List<(string Exe, bool Pinned)> Groups(IList<string> pinned, IEnumerable<string> runningExes) =>
        pinned.Distinct(Ci).Select(p => (p, true))
            .Concat(runningExes.Where(e => !pinned.Contains(e, Ci)).Distinct(Ci).Select(e => (e, false)))
            .ToList();

    void Refresh(bool force = false)
    {
        if (Hwnd == IntPtr.Zero) return;
        var key = Settings.Key(Screen);
        var wins = WindowList.Get().Where(w => w.Monitor == key).ToList();
        var groups = Groups(App.Config.Pinned, wins.Select(w => w.Exe));
        var fg = Native.GetForegroundWindow();

        var sig = string.Join("|", groups.Select(g => g.Exe)) + "#" + string.Join(",", wins.Select(w => w.Hwnd)) + "#" + fg;
        if (!force && sig == signature) return;
        signature = sig;

        items.Children.Clear();
        foreach (var (exe, pinned) in groups)
            items.Children.Add(Item(exe, pinned, wins.Where(w => Ci.Equals(w.Exe, exe)).ToList(), fg));

        items.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
        dockW = (int)Math.Ceiling((items.DesiredSize.Width + 12) * Scale);
        dockH = (int)Math.Round(DockHeight * Scale);
        dockX = (reserved.Left + reserved.Right - dockW) / 2;
        shownY = reserved.Bottom - dockH - (int)Math.Round(Gap * Scale);
        hiddenY = reserved.Bottom; // just below this screen's edge, then the window is hidden
        if (anim.IsEnabled) return;
        curY = shown ? shownY : hiddenY;
        MoveTo(dockX, curY, dockW, dockH);
    }

    UIElement Item(string exe, bool pinned, List<AppWindow> wins, IntPtr fg)
    {
        bool active = wins.Any(x => x.Hwnd == fg);
        var name = File.Exists(exe) ? Path.GetFileNameWithoutExtension(exe) : exe;
        var stack = new StackPanel();
        stack.Children.Add(new Image { Source = Icons.For(exe), Width = 32, Height = 32 });
        stack.Children.Add(new Border
        {
            Width = active ? 16 : 5, Height = 4, CornerRadius = new CornerRadius(2), Margin = new Thickness(0, 4, 0, 0),
            Background = App.Config.AccentBrush, Opacity = wins.Count > 0 ? 1 : 0,
        });

        var btn = new Button
        {
            Content = stack, Padding = new Thickness(8, 6, 8, 2), Margin = new Thickness(2, 0, 2, 0),
            ToolTip = wins.FirstOrDefault()?.Title ?? name,
            Style = (Style)Application.Current.Resources["Glass"],
        };
        btn.Click += (_, _) => Activate(exe, wins);

        var menu = new ContextMenu();
        menu.Items.Add(MenuItem(pinned ? "Desafixar do dock" : "Fixar no dock", () => TogglePin(exe, pinned)));
        if (File.Exists(exe)) menu.Items.Add(MenuItem("Nova janela", () => Launch(exe)));
        if (wins.Count > 0) menu.Items.Add(MenuItem(wins.Count > 1 ? $"Fechar {wins.Count} janelas" : "Fechar janela",
            () => wins.ForEach(x => Native.PostMessage(x.Hwnd, Native.WM_CLOSE, IntPtr.Zero, IntPtr.Zero))));
        btn.ContextMenu = menu;
        return btn;
    }

    static void Activate(string exe, List<AppWindow> wins)
    {
        if (wins.Count == 0) { Launch(exe); return; }
        var fg = Native.GetForegroundWindow();
        int i = wins.FindIndex(x => x.Hwnd == fg);
        if (i >= 0 && wins.Count == 1) { Native.ShowWindow(fg, Native.SW_MINIMIZE); return; }
        var next = wins[(i + 1) % wins.Count].Hwnd; // not focused â†’ first window; focused â†’ cycle
        if (Native.IsIconic(next)) Native.ShowWindow(next, Native.SW_RESTORE);
        Native.SetForegroundWindow(next);
    }

    static void Launch(string exe)
    {
        try { Process.Start(new ProcessStartInfo(exe) { UseShellExecute = true }); }
        catch { /* app gone or blocked; nothing useful to do */ }
    }

    static void TogglePin(string exe, bool pinned)
    {
        var cfg = App.Config;
        if (pinned) cfg.Pinned.RemoveAll(p => Ci.Equals(p, exe)); else cfg.Pinned.Add(exe);
        App.Current.Save(cfg);
    }

    static MenuItem MenuItem(string header, Action click)
    {
        var m = new MenuItem { Header = header };
        m.Click += (_, _) => click();
        return m;
    }
}
