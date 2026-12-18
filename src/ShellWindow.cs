using System.Windows;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Shell;
using Forms = System.Windows.Forms;

namespace DomGlass;

/// A glass window docked to one screen edge as an AppBar, so maximized windows stop at it.
abstract class ShellWindow : Window
{
    protected readonly Forms.Screen Screen;
    protected IntPtr Hwnd;
    protected double Scale = 1;
    uint callbackMsg;

    // Frosted glass, iOS style, over the blurred backdrop:
    static readonly Brush Frost = White(0x12, 0x03, diagonal: true);   // barely-there frost: the blur does the work
    static readonly Brush Rim = White(0x70, 0x0A, diagonal: true);     // specular edge: bright top-left, fading bottom-right
    static readonly Brush Highlight = White(0x10, 0x00, diagonal: false, end: 0.5); // soft light on the upper half

    /// The glass surface. Radius 8 matches DWM's rounded window corners so no backdrop leaks past the rim.
    /// clear: no milky fill or top sheen, just the blur and the rim.
    internal static Border Surface(UIElement child, double radius = 8, bool clear = false)
    {
        var layers = new Grid();
        if (!clear) layers.Children.Add(new Border { CornerRadius = new CornerRadius(radius - 1), Background = Highlight });
        layers.Children.Add(child);
        return new Border
        {
            Child = layers, CornerRadius = new CornerRadius(radius), BorderThickness = new Thickness(1),
            Background = clear ? Brushes.Transparent : Frost, BorderBrush = Rim,
        };
    }

    static Brush White(byte from, byte to, bool diagonal, double end = 1)
    {
        var b = new LinearGradientBrush
        {
            StartPoint = new Point(0, 0),
            EndPoint = diagonal ? new Point(1, 1) : new Point(0, 1),
            GradientStops = { new(Color.FromArgb(from, 255, 255, 255), 0), new(Color.FromArgb(to, 255, 255, 255), end) },
        };
        b.Freeze();
        return b;
    }

    protected ShellWindow(Forms.Screen screen)
    {
        Screen = screen;
        WindowStyle = WindowStyle.None;
        ResizeMode = ResizeMode.NoResize;
        ShowInTaskbar = false;
        Topmost = true;
        ShowActivated = false;
        Background = Brushes.Transparent;
        Foreground = Brushes.White;
        FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI");
        FontSize = 13;
        WindowChrome.SetWindowChrome(this, new WindowChrome
        {
            CaptionHeight = 0,
            GlassFrameThickness = new Thickness(-1),
            ResizeBorderThickness = new Thickness(0),
            UseAeroCaptionButtons = false,
        });
    }

    protected abstract uint Edge { get; }
    protected abstract double ThicknessDip { get; }
    /// Put the window inside the strip the shell reserved for us (physical pixels).
    protected abstract void Place(Native.RECT reserved);

    protected override void OnSourceInitialized(EventArgs e)
    {
        base.OnSourceInitialized(e);
        Hwnd = new WindowInteropHelper(this).Handle;
        var ex = (long)Native.GetWindowLongPtr(Hwnd, Native.GWL_EXSTYLE);
        Native.SetWindowLongPtr(Hwnd, Native.GWL_EXSTYLE, (IntPtr)(ex | Native.WS_EX_TOOLWINDOW | Native.WS_EX_NOACTIVATE));

        // Move onto the target screen first so the DPI we read is that screen's.
        var b = Screen.Bounds;
        Native.SetWindowPos(Hwnd, IntPtr.Zero, b.X, b.Y, 100, 100, Native.SWP_NOZORDER | Native.SWP_NOACTIVATE);
        Scale = Native.GetDpiForWindow(Hwnd) / 96.0;

        var src = HwndSource.FromHwnd(Hwnd);
        src.CompositionTarget.BackgroundColor = Colors.Transparent;
        src.AddHook(WndProc);
        Native.ApplyGlass(Hwnd);

        if (!ReservesSpace)
        {
            Place(Strip());
            return;
        }
        callbackMsg = Native.RegisterWindowMessage("DomGlass.AppBar");
        var abd = Native.NewAbd(Hwnd);
        abd.uCallbackMessage = callbackMsg;
        Native.SHAppBarMessage(Native.ABM_NEW, ref abd);
        Reposition();
    }

    /// false = floats over windows (auto-hide dock) instead of pushing maximized windows away.
    protected virtual bool ReservesSpace => true;

    /// The edge strip this window lives in, in physical pixels.
    Native.RECT Strip()
    {
        var b = Screen.Bounds;
        int t = (int)Math.Round(ThicknessDip * Scale);
        bool top = Edge == Native.ABE_TOP;
        return new Native.RECT { Left = b.Left, Right = b.Right, Top = top ? b.Top : b.Bottom - t, Bottom = top ? b.Top + t : b.Bottom };
    }

    void Reposition()
    {
        var b = Screen.Bounds;
        int t = (int)Math.Round(ThicknessDip * Scale);
        bool top = Edge == Native.ABE_TOP;
        var abd = Native.NewAbd(Hwnd);
        abd.uEdge = Edge;
        abd.rc = new Native.RECT { Left = b.Left, Right = b.Right, Top = top ? b.Top : b.Bottom - t, Bottom = top ? b.Top + t : b.Bottom };
        Native.SHAppBarMessage(Native.ABM_QUERYPOS, ref abd);
        if (top) abd.rc.Bottom = abd.rc.Top + t; else abd.rc.Top = abd.rc.Bottom - t;
        Native.SHAppBarMessage(Native.ABM_SETPOS, ref abd);
        Place(abd.rc);
    }

    IntPtr WndProc(IntPtr h, int msg, IntPtr w, IntPtr l, ref bool handled)
    {
        if ((uint)msg == callbackMsg && (int)w == Native.ABN_POSCHANGED) Reposition();
        return IntPtr.Zero;
    }

    protected override void OnClosed(EventArgs e)
    {
        if (Hwnd != IntPtr.Zero && ReservesSpace)
        {
            var abd = Native.NewAbd(Hwnd);
            Native.SHAppBarMessage(Native.ABM_REMOVE, ref abd);
        }
        base.OnClosed(e);
    }

    protected void MoveTo(int x, int y, int w, int h) =>
        Native.SetWindowPos(Hwnd, Native.HWND_TOPMOST, x, y, w, h, Native.SWP_NOACTIVATE);

    protected static Button IconButton(string glyph, string tip, Action click)
    {
        var b = new Button { Content = glyph, ToolTip = tip, Style = (Style)Application.Current.Resources["Glass"] };
        b.Click += (_, _) => click();
        return b;
    }

    /// Right click on the bar or the dock (and the ≡ button): the standard options, Task Manager included.
    internal static ContextMenu StandardMenu()
    {
        var m = new ContextMenu();
        m.Items.Add(Item("Gerenciador de Tarefas", "", () => Start("taskmgr.exe")));
        m.Items.Add(Item("Pesquisar", "", Launcher.Toggle));
        m.Items.Add(Item("Launchpad", "", Launchpad.Toggle));
        m.Items.Add(new Separator());
        m.Items.Add(Item("Configurações do Windows", "", () => Start("ms-settings:")));
        m.Items.Add(Item("Configurações do DomGlass", "", SettingsWindow.Open));
        m.Items.Add(Item("Sair do DomGlass", "", () => App.Current.Shutdown()));
        return m;

        static MenuItem Item(string text, string glyph, Action click)
        {
            var i = new MenuItem { Header = text, Icon = new TextBlock { Text = glyph, FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets") } };
            i.Click += (_, _) => click();
            return i;
        }
        static void Start(string target)
        {
            try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(target) { UseShellExecute = true }); }
            catch { /* blocked by policy or cancelled at the UAC prompt */ }
        }
    }

    protected static StackPanel Row(HorizontalAlignment align, params UIElement[] items)
    {
        var p = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = align, VerticalAlignment = VerticalAlignment.Center };
        foreach (var i in items) p.Children.Add(i);
        return p;
    }

}

/// Floating glass panel (search, control center): created once, shown on demand, hides when it loses focus.
abstract class GlassPopup : Window
{
    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)] struct POINT { public int X, Y; }
    [System.Runtime.InteropServices.DllImport("user32.dll")] static extern IntPtr MonitorFromPoint(POINT pt, uint flags);
    [System.Runtime.InteropServices.DllImport("shcore.dll")] static extern int GetDpiForMonitor(IntPtr mon, int type, out uint dpiX, out uint dpiY);

    protected IntPtr Hwnd;
    /// Popups that hand focus to another app's menu (tray) close by their own rule instead.
    protected bool StayOnDeactivate;
    /// Per-popup glass tint (null = user setting, 0 = fully clear).
    protected int? GlassTint;

    protected GlassPopup()
    {
        WindowStyle = WindowStyle.None;
        ResizeMode = ResizeMode.NoResize;
        ShowInTaskbar = false;
        Topmost = true;
        Background = Brushes.Transparent;
        Foreground = Brushes.White;
        FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI");
        FontSize = 13;
        WindowChrome.SetWindowChrome(this, new WindowChrome { CaptionHeight = 0, GlassFrameThickness = new Thickness(-1), ResizeBorderThickness = new Thickness(0), UseAeroCaptionButtons = false });
        Deactivated += (_, _) => { if (!StayOnDeactivate) Dismiss(); };
        SourceInitialized += (_, _) =>
        {
            Hwnd = new WindowInteropHelper(this).Handle;
            HwndSource.FromHwnd(Hwnd).CompositionTarget.BackgroundColor = Colors.Transparent;
            var ex = (long)Native.GetWindowLongPtr(Hwnd, Native.GWL_EXSTYLE);
            Native.SetWindowLongPtr(Hwnd, Native.GWL_EXSTYLE, (IntPtr)(ex | Native.WS_EX_TOOLWINDOW));
            Native.ApplyGlass(Hwnd, GlassTint);
        };
        new WindowInteropHelper(this).EnsureHandle();
    }

    /// The monitor under the mouse: its work area (physical px) and DPI scale.
    protected static (System.Drawing.Rectangle Work, double Scale) UnderMouse()
    {
        var pt = Forms.Cursor.Position;
        GetDpiForMonitor(MonitorFromPoint(new POINT { X = pt.X, Y = pt.Y }, 2), 0, out uint dpi, out _);
        return (Forms.Screen.FromPoint(pt).WorkingArea, dpi / 96.0);
    }

    /// Show at a physical-pixel rect and take keyboard focus.
    protected void ShowAt(int x, int y, int w, int h)
    {
        Native.ApplyGlass(Hwnd, GlassTint); // picks up a changed glass strength
        Native.SetWindowPos(Hwnd, IntPtr.Zero, x, y, w, h, Native.SWP_NOZORDER | Native.SWP_NOACTIVATE);
        Show();
        Activate();
        Native.SetForegroundWindow(Hwnd);
        AnimateIn();
    }

    bool dismissing;

    /// Content fades in and settles from 96 % scale, anchored at the top: a quick, soft "pop".
    void AnimateIn()
    {
        if (Content is not FrameworkElement c) return;
        dismissing = false;
        var ease = new System.Windows.Media.Animation.QuinticEase { EasingMode = System.Windows.Media.Animation.EasingMode.EaseOut };
        var d = TimeSpan.FromMilliseconds(320);
        var scale = new ScaleTransform(0.95, 0.95);
        var slide = new TranslateTransform(0, -10);
        c.RenderTransformOrigin = new Point(0.5, 0);
        c.RenderTransform = new TransformGroup { Children = { scale, slide } };
        c.BeginAnimation(OpacityProperty, new System.Windows.Media.Animation.DoubleAnimation(0, 1, TimeSpan.FromMilliseconds(200)));
        scale.BeginAnimation(ScaleTransform.ScaleXProperty, new System.Windows.Media.Animation.DoubleAnimation(0.95, 1, d) { EasingFunction = ease });
        scale.BeginAnimation(ScaleTransform.ScaleYProperty, new System.Windows.Media.Animation.DoubleAnimation(0.95, 1, d) { EasingFunction = ease });
        slide.BeginAnimation(TranslateTransform.YProperty, new System.Windows.Media.Animation.DoubleAnimation(-10, 0, d) { EasingFunction = ease });
    }

    /// Fade out, then hide. Use Hide() directly when something is about to take the screen (launching an app).
    public void Dismiss()
    {
        if (!IsVisible || dismissing || Content is not UIElement c) return;
        dismissing = true;
        var fade = new System.Windows.Media.Animation.DoubleAnimation(0, TimeSpan.FromMilliseconds(120));
        fade.Completed += (_, _) => { if (dismissing) Hide(); dismissing = false; };
        c.BeginAnimation(OpacityProperty, fade);
    }
}

/// Phone-like wheel scrolling: the wheel sets a target, every display frame (vsync, 120/144 Hz included) eases toward it
/// with a speed cap, so a big flick glides instead of jumping.
static class SmoothScroll
{
    public static void Attach(ScrollViewer sv)
    {
        double target = 0;
        bool gliding = false;
        TimeSpan last = TimeSpan.Zero;

        void Frame(object? sender, EventArgs e)
        {
            var now = ((RenderingEventArgs)e).RenderingTime;
            if (now == last) return; // same frame reported twice
            double dt = last == TimeSpan.Zero ? 1 / 120.0 : Math.Min(0.05, (now - last).TotalSeconds);
            last = now;
            double cur = sv.VerticalOffset, step = (target - cur) * (1 - Math.Exp(-dt * 9));
            step = Math.Clamp(step, -3600 * dt, 3600 * dt);
            double next = cur + step;
            if (Math.Abs(target - next) < 0.4) { next = target; gliding = false; CompositionTarget.Rendering -= Frame; }
            sv.ScrollToVerticalOffset(next);
        }

        sv.PreviewMouseWheel += (_, e) =>
        {
            e.Handled = true;
            target = Math.Clamp((gliding ? target : sv.VerticalOffset) - e.Delta * 1.2, 0, sv.ScrollableHeight);
            if (!gliding) { gliding = true; last = TimeSpan.Zero; CompositionTarget.Rendering += Frame; }
        };
    }

    /// ScrollViewer inside a ListBox/ItemsControl template.
    public static void AttachTo(Control host) => host.Loaded += (_, _) =>
    {
        if (Find(host) is ScrollViewer sv) Attach(sv);
    };

    static ScrollViewer? Find(DependencyObject d)
    {
        for (int i = 0; i < VisualTreeHelper.GetChildrenCount(d); i++)
        {
            var c = VisualTreeHelper.GetChild(d, i);
            if (c is ScrollViewer sv) return sv;
            if (Find(c) is ScrollViewer deep) return deep;
        }
        return null;
    }
}
