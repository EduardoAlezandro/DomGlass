using System.Windows;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Shell;
using Forms = System.Windows.Forms;

namespace Vitral;

/// A glass window docked to one screen edge as an AppBar, so maximized windows stop at it.
abstract class ShellWindow : Window
{
    protected readonly Forms.Screen Screen;
    protected IntPtr Hwnd;
    protected double Scale = 1;
    uint callbackMsg;

    static readonly Brush Sheen = WhiteFade(0x22, 0x06);    // light catching the top of the glass
    static readonly Brush EdgeLight = WhiteFade(0x55, 0x10); // thin bright rim, strongest on top

    /// The glass surface laid over the blurred backdrop: faint sheen + bright rim, no grey fill.
    internal static Border Surface(UIElement child, double radius = 8) => new()
    {
        Child = child, CornerRadius = new CornerRadius(radius), BorderThickness = new Thickness(1),
        Background = Sheen, BorderBrush = EdgeLight,
    };

    static Brush WhiteFade(byte top, byte bottom)
    {
        var b = new LinearGradientBrush(Color.FromArgb(top, 255, 255, 255), Color.FromArgb(bottom, 255, 255, 255), 90);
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

        callbackMsg = Native.RegisterWindowMessage("Vitral.AppBar");
        var abd = Native.NewAbd(Hwnd);
        abd.uCallbackMessage = callbackMsg;
        Native.SHAppBarMessage(Native.ABM_NEW, ref abd);
        Reposition();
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
        if (Hwnd != IntPtr.Zero)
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

    protected static StackPanel Row(HorizontalAlignment align, params UIElement[] items)
    {
        var p = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = align, VerticalAlignment = VerticalAlignment.Center };
        foreach (var i in items) p.Children.Add(i);
        return p;
    }

}
