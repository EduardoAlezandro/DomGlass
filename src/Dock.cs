using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;
using System.Windows.Threading;
using Forms = System.Windows.Forms;

namespace DomGlass;

sealed class Dock : ShellWindow
{
    const double DockHeight = 64, Gap = 8;
    static readonly StringComparer Ci = StringComparer.OrdinalIgnoreCase;

    readonly StackPanel items = new() { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(6, 0, 6, 0) };
    readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromSeconds(1) };
    Native.RECT reserved;
    string signature = "";

    // Auto-hide: the dock floats over windows and slides up when the mouse touches the bottom edge.
    readonly DispatcherTimer hover = new() { Interval = TimeSpan.FromMilliseconds(80) };
    const double SlideMs = 230;
    bool animating;
    DateTime slideStart;
    bool shown = true;
    /// Search or Launchpad open: every dock stays up.
    public static bool Held;
    int dockX, dockW, dockH, shownY, hiddenY, curY, fromY, toY;
    DateTime lastNear = DateTime.Now;
    static readonly List<Dock> All = new();
    // Thumbnails show after resting on an icon; once open, moving to another icon switches at once.
    readonly DispatcherTimer peek = new() { Interval = TimeSpan.FromMilliseconds(450) };
    Button? peekAt;

    public Dock(Forms.Screen screen) : base(screen)
    {
        var surface = Surface(items);
        surface.ContextMenu = StandardMenu(); // right click on the dock's free space; app icons keep their own menu
        Content = surface;
        All.Add(this);
        items.AllowDrop = true;
        items.Background = System.Windows.Media.Brushes.Transparent; // drops land between icons too
        items.DragOver += (_, e) => { e.Effects = e.Data.GetDataPresent(DataFormats.StringFormat) ? DragDropEffects.Move : DragDropEffects.None; lastNear = DateTime.Now; e.Handled = true; };
        items.Drop += OnDrop;
        peek.Tick += (_, _) => { peek.Stop(); if (peekAt?.IsMouseOver == true) ShowPreview(peekAt); };
        Closed += (_, _) => { All.Remove(this); peek.Stop(); Previews.Dismiss(); };
        // ponytail: 1s polling of the window list; SetWinEventHook would make it instant.
        timer.Tick += (_, _) => Refresh();
        timer.Start();
        // ponytail: 80 ms cursor polling (one GetCursorPos) drives auto-hide; a low-level mouse hook would be event-driven.
        hover.Tick += (_, _) => Hover();
        Loaded += (_, _) => hover.Start(); // shows briefly at start, then tucks away
        Closed += (_, _) => { timer.Stop(); hover.Stop(); if (animating) CompositionTarget.Rendering -= Step; };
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
        bool menuOpen = ((FrameworkElement)Content).ContextMenu?.IsOpen == true || items.Children.OfType<Button>().Any(x => x.ContextMenu?.IsOpen == true);
        if (atEdge || overDock || menuOpen || Held || Previews.Open) lastNear = DateTime.Now;

        if (!shown && (atEdge || Held)) Slide(true);
        else if (shown && (DateTime.Now - lastNear).TotalMilliseconds > 700) Slide(false);
    }

    void Slide(bool show)
    {
        shown = show;
        fromY = curY;
        toY = show ? shownY : hiddenY;
        slideStart = DateTime.Now;
        if (show) Native.ShowWindow(Hwnd, 4); // SW_SHOWNOACTIVATE
        if (!animating) { animating = true; CompositionTarget.Rendering += Step; }
    }

    // Driven by the display's own frames (vsync), time-based: same speed at 60 or 144 Hz.
    void Step(object? sender, EventArgs e)
    {
        double p = Math.Min(1, (DateTime.Now - slideStart).TotalMilliseconds / SlideMs);
        double t = 1 - Math.Pow(1 - p, 3); // ease-out
        curY = (int)Math.Round(fromY + (toY - fromY) * t);
        MoveTo(dockX, curY, dockW, dockH);
        if (p < 1) return;
        animating = false;
        CompositionTarget.Rendering -= Step;
        if (!shown) Native.ShowWindow(Hwnd, Native.SW_HIDE);
    }

    /// Pinned apps, then running apps that aren't pinned, each exe once, then placed by `order`:
    /// listed exes go in that order, the rest keep their place after them. Never by window focus,
    /// so icons don't jump around when you switch windows.
    public static List<(string Exe, bool Pinned)> Groups(IList<string> pinned, IEnumerable<string> runningExes, IList<string>? order = null)
    {
        var all = pinned.Distinct(Ci).Select(p => (p, true))
            .Concat(runningExes.Where(e => !pinned.Contains(e, Ci)).Distinct(Ci).Select(e => (e, false)))
            .ToList();
        if (order == null) return all;
        int Rank(string exe) { for (int i = 0; i < order.Count; i++) if (Ci.Equals(order[i], exe)) return i; return int.MaxValue; }
        return all.Select((g, i) => (g, i)).OrderBy(x => Rank(x.g.Item1)).ThenBy(x => x.i).Select(x => x.g).ToList();
    }

    /// Shared by every dock: the saved order plus apps as they first open this session (closing one keeps its slot).
    static readonly List<string> Order = new(App.Config.DockOrder);

    void Refresh(bool force = false)
    {
        if (Hwnd == IntPtr.Zero) return;
        var wins = WindowList.Get(); // apps open on every monitor, not just this one
        var pins = Pins.All();
        foreach (var e in pins.Select(p => p.Exe).Concat(wins.Select(w => w.Exe)))
            if (!Order.Contains(e, Ci)) Order.Add(e);
        var groups = Groups(pins.Select(p => p.Exe).ToList(), wins.Select(w => w.Exe), Order);
        var fg = Native.GetForegroundWindow();

        var sig = string.Join("|", groups.Select(g => g.Exe)) + "#" + string.Join(",", wins.Select(w => w.Hwnd)) + "#" + fg;
        if (!force && sig == signature) return;
        signature = sig;

        items.Children.Clear();
        foreach (var (exe, pinned) in groups)
            items.Children.Add(Item(exe, pins.FirstOrDefault(p => Ci.Equals(p.Exe, exe)), wins.Where(w => Ci.Equals(w.Exe, exe)).ToList(), fg));
        items.Children.Add(new Border { Width = 1, Height = 36, Margin = new Thickness(6, 0, 6, 0), Background = new System.Windows.Media.SolidColorBrush(System.Windows.Media.Color.FromArgb(0x40, 255, 255, 255)) });
        items.Children.Add(LaunchpadItem());

        items.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
        var surface = (UIElement)Content; // measure the whole glass (padding + rim), not just the icons, so it centers exactly
        surface.Measure(new Size(double.PositiveInfinity, DockHeight));
        dockW = (int)Math.Ceiling(surface.DesiredSize.Width * Scale);
        dockH = (int)Math.Round(DockHeight * Scale);
        dockX = (reserved.Left + reserved.Right - dockW) / 2;
        shownY = reserved.Bottom - dockH - (int)Math.Round(Gap * Scale);
        hiddenY = reserved.Bottom; // just below this screen's edge, then the window is hidden
        if (animating) return;
        curY = shown ? shownY : hiddenY;
        MoveTo(dockX, curY, dockW, dockH);
    }

    UIElement Item(string exe, Pin? pin, List<AppWindow> wins, IntPtr fg)
    {
        bool active = wins.Any(x => x.Hwnd == fg);
        var launch = pin?.Launch ?? exe; // taskbar pins launch their .lnk, keeping its arguments
        var name = File.Exists(exe) ? Path.GetFileNameWithoutExtension(exe) : exe;
        var stack = new StackPanel();
        stack.Children.Add(new Image { Source = Icons.For(exe), Width = 34, Height = 34 });
        // Running: small dot. Focused: a wider accent pill.
        stack.Children.Add(new Border
        {
            Width = active ? 14 : 4, Height = 4, CornerRadius = new CornerRadius(2), Margin = new Thickness(0, 4, 0, 0),
            Background = active ? App.Config.AccentBrush : System.Windows.Media.Brushes.White,
            Opacity = wins.Count == 0 ? 0 : active ? 1 : 0.6,
        });

        var btn = new Button
        {
            Content = stack, Padding = new Thickness(7, 6, 7, 3),
            ToolTip = wins.Count == 0 ? name : null, // open apps show thumbnails instead
            Style = (Style)Application.Current.Resources["DockItem"],
            Tag = wins,
            Uid = exe, // the app this icon is, for drag to reorder
        };
        DragSource(btn);
        btn.Click += (_, _) => { Previews.Dismiss(); Activate(launch, wins); };
        if (wins.Count > 0)
        {
            btn.MouseEnter += (_, _) =>
            {
                peekAt = btn;
                if (Previews.Open) ShowPreview(btn); else peek.Start();
            };
            btn.MouseLeave += (_, _) => peek.Stop();
            btn.ContextMenuOpening += (_, _) => Previews.Dismiss();
        }

        var menu = new ContextMenu();
        if (pin is not { FromTaskbar: true }) // taskbar pins are managed in Windows itself
            menu.Items.Add(MenuItem(pin != null ? "Desafixar do dock" : "Fixar no dock", () => TogglePin(exe, pin != null)));
        if (File.Exists(exe)) menu.Items.Add(MenuItem("Nova janela", () => Launch(launch)));
        if (wins.Count > 0) menu.Items.Add(MenuItem(wins.Count > 1 ? $"Fechar {wins.Count} janelas" : "Fechar janela",
            () => wins.ForEach(x => Native.PostMessage(x.Hwnd, Native.WM_CLOSE, IntPtr.Zero, IntPtr.Zero))));
        if (menu.Items.Count > 0) btn.ContextMenu = menu;
        return btn;
    }

    void ShowPreview(Button btn, bool sticky = false)
    {
        if (btn.Tag is not List<AppWindow> wins || wins.Count == 0 || PresentationSource.FromVisual(btn) == null) return;
        var at = btn.PointToScreen(new Point(0, 0));
        var anchor = new System.Drawing.Rectangle((int)at.X, (int)at.Y, (int)(btn.ActualWidth * Scale), (int)(btn.ActualHeight * Scale));
        Previews.ShowFor(wins, anchor, shownY - (int)Math.Round(Gap * Scale), Scale, sticky);
    }

    /// `--open previews`: thumbnails of the first open app on the dock under the mouse, without touching the mouse.
    public static void Peek()
    {
        var d = All.FirstOrDefault(x => x.Screen.Bounds.Contains(Forms.Cursor.Position)) ?? All.FirstOrDefault();
        var btn = d?.items.Children.OfType<Button>().FirstOrDefault(b => b.Tag is List<AppWindow> { Count: > 0 });
        if (d == null || btn == null) return;
        d.lastNear = DateTime.Now.AddSeconds(6);
        if (!d.shown) d.Slide(true);
        var t = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(SlideMs + 50) };
        t.Tick += (_, _) => { t.Stop(); d.ShowPreview(btn, sticky: true); };
        t.Start();
    }

    /// `--open menu`: the right-click menu of the dock under the mouse, without touching the mouse.
    public static void ShowMenu()
    {
        var d = All.FirstOrDefault(x => x.Screen.Bounds.Contains(Forms.Cursor.Position)) ?? All.FirstOrDefault();
        if (d?.Content is not FrameworkElement { ContextMenu: { } m } surface) return;
        d.lastNear = DateTime.Now.AddSeconds(6);
        if (!d.shown) d.Slide(true);
        // Open once the dock has finished sliding up, or the menu is placed against where it was.
        var t = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(SlideMs + 50) };
        t.Tick += (_, _) => { t.Stop(); m.PlacementTarget = surface; m.Placement = PlacementMode.Top; m.IsOpen = true; };
        t.Start();
    }

    // Drag an icon sideways to move it; the new order is saved and shared by every dock.
    Point? pressAt;
    void DragSource(Button btn)
    {
        btn.PreviewMouseLeftButtonDown += (_, e) => pressAt = e.GetPosition(items);
        btn.PreviewMouseMove += (_, e) =>
        {
            if (pressAt is not Point p || e.LeftButton != System.Windows.Input.MouseButtonState.Pressed) return;
            var now = e.GetPosition(items);
            if (Math.Abs(now.X - p.X) < 8 && Math.Abs(now.Y - p.Y) < 8) return;
            pressAt = null;
            peek.Stop();
            Previews.Dismiss();
            btn.Opacity = 0.35;
            try { DragDrop.DoDragDrop(btn, btn.Uid, DragDropEffects.Move); }
            finally { btn.Opacity = 1; }
        };
        btn.PreviewMouseLeftButtonUp += (_, _) => pressAt = null;
    }

    void OnDrop(object sender, DragEventArgs e)
    {
        if (e.Data.GetData(DataFormats.StringFormat) is not string exe) return;
        var apps = items.Children.OfType<Button>().Where(b => !string.IsNullOrEmpty(b.Uid)).ToList();
        double x = e.GetPosition(items).X;
        var seq = apps.Select(b => b.Uid).Where(u => !Ci.Equals(u, exe)).ToList();
        int at = apps.Where(b => !Ci.Equals(b.Uid, exe)).Count(b => b.TranslatePoint(new Point(b.ActualWidth / 2, 0), items).X < x);
        seq.Insert(at, exe);
        Order.RemoveAll(o => seq.Contains(o, Ci));
        Order.InsertRange(0, seq);
        App.Config.DockOrder = new List<string>(Order);
        App.Config.Save();
        foreach (var d in All) d.Refresh(force: true);
    }

    /// Last item: rounded accent tile with a 3x3 grid, opens the Launchpad.
    static UIElement LaunchpadItem()
    {
        var accent = ((System.Windows.Media.SolidColorBrush)App.Config.AccentBrush).Color;
        var tile = new Border
        {
            Width = 34, Height = 34, CornerRadius = new CornerRadius(9),
            Background = new System.Windows.Media.LinearGradientBrush(
                System.Windows.Media.Color.FromArgb(0xFF, (byte)Math.Min(255, accent.R + 50), (byte)Math.Min(255, accent.G + 50), (byte)Math.Min(255, accent.B + 50)), accent, 90),
            Child = new UniformGrid
            {
                Rows = 3, Columns = 3, Margin = new Thickness(8),
                Children = { Dot(), Dot(), Dot(), Dot(), Dot(), Dot(), Dot(), Dot(), Dot() },
            },
        };
        var stack = new StackPanel { Children = { tile, new Border { Height = 4, Margin = new Thickness(0, 4, 0, 0) } } };
        var btn = new Button { Content = stack, Padding = new Thickness(7, 6, 7, 3), ToolTip = "Launchpad", Style = (Style)Application.Current.Resources["DockItem"] };
        btn.Click += (_, _) => Launchpad.Toggle();
        return btn;

        static UIElement Dot() => new Border { Width = 4, Height = 4, CornerRadius = new CornerRadius(2), Background = System.Windows.Media.Brushes.White };
    }

    static void Activate(string exe, List<AppWindow> wins)
    {
        if (wins.Count == 0) { Launch(exe); return; }
        var fg = Native.GetForegroundWindow();
        int i = wins.FindIndex(x => x.Hwnd == fg);
        if (i >= 0 && wins.Count == 1) { Native.ShowWindow(fg, Native.SW_MINIMIZE); return; }
        var next = wins[(i + 1) % wins.Count].Hwnd; // not focused → first window; focused → cycle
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
