using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Shell;
using System.Windows.Threading;

namespace DomGlass;

/// Hovering a dock icon: live thumbnails of that app's windows (DWM, the same ones the Windows taskbar uses).
/// Click a card to bring the window up, ✕ closes it. Never takes focus.
sealed class Previews : Window
{
    [StructLayout(LayoutKind.Sequential)] struct SIZE { public int W, H; }
    [StructLayout(LayoutKind.Sequential)]
    struct THUMB_PROPS { public uint Flags; public Native.RECT Dest, Source; public byte Opacity; public bool Visible, ClientOnly; }
    [DllImport("dwmapi.dll")] static extern int DwmRegisterThumbnail(IntPtr dest, IntPtr src, out IntPtr thumb);
    [DllImport("dwmapi.dll")] static extern int DwmUnregisterThumbnail(IntPtr thumb);
    [DllImport("dwmapi.dll")] static extern int DwmUpdateThumbnailProperties(IntPtr thumb, ref THUMB_PROPS props);
    [DllImport("dwmapi.dll")] static extern int DwmQueryThumbnailSourceSize(IntPtr thumb, out SIZE size);

    const double CardW = 232, ThumbW = 216, ThumbH = 136, TitleH = 26, Pad = 8;
    static Previews? instance;
    public static bool Open => instance?.IsVisible == true;

    IntPtr hwnd;
    readonly List<IntPtr> thumbs = new();
    readonly DispatcherTimer watch = new() { Interval = TimeSpan.FromMilliseconds(100) };
    System.Drawing.Rectangle anchor, rect; // physical px: the dock icon and this window
    DateTime lastInside, stickyUntil;
    List<AppWindow> showing = new();
    double scale;
    int bottom;

    Previews()
    {
        WindowStyle = WindowStyle.None;
        ResizeMode = ResizeMode.NoResize;
        ShowInTaskbar = false;
        Topmost = true;
        ShowActivated = false;
        Background = Brushes.Transparent;
        Foreground = Brushes.White;
        FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI");
        FontSize = 12.5;
        WindowChrome.SetWindowChrome(this, new WindowChrome { CaptionHeight = 0, GlassFrameThickness = new Thickness(-1), ResizeBorderThickness = new Thickness(0), UseAeroCaptionButtons = false });
        SourceInitialized += (_, _) =>
        {
            hwnd = new WindowInteropHelper(this).Handle;
            HwndSource.FromHwnd(hwnd).CompositionTarget.BackgroundColor = Colors.Transparent;
            var ex = (long)Native.GetWindowLongPtr(hwnd, Native.GWL_EXSTYLE);
            Native.SetWindowLongPtr(hwnd, Native.GWL_EXSTYLE, (IntPtr)(ex | Native.WS_EX_TOOLWINDOW | Native.WS_EX_NOACTIVATE));
            Native.ApplyGlass(hwnd);
        };
        watch.Tick += (_, _) => Watch();
        new WindowInteropHelper(this).EnsureHandle();
    }

    /// anchor: the dock icon (physical px). bottom: y the panel sits on. sticky: stays a few seconds without the mouse (--open previews).
    public static void ShowFor(List<AppWindow> wins, System.Drawing.Rectangle anchor, int bottom, double scale, bool sticky = false)
    {
        instance ??= new Previews();
        instance.anchor = anchor;
        instance.lastInside = DateTime.Now;
        instance.stickyUntil = sticky ? DateTime.Now.AddSeconds(6) : DateTime.MinValue;
        if (instance.IsVisible && instance.showing.Select(w => w.Hwnd).SequenceEqual(wins.Select(w => w.Hwnd))) return;
        instance.scale = scale;
        instance.bottom = bottom;
        instance.Build(wins);
    }

    public static void Dismiss() => instance?.HideNow();

    void Build(List<AppWindow> wins)
    {
        ClearThumbs();
        if (wins.Count == 0) { HideNow(); return; }
        showing = wins;
        var row = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(Pad / 2) };
        foreach (var w in wins) row.Children.Add(Card(w));
        Content = ShellWindow.Surface(row, radius: 12);

        // ponytail: one row; a dozen windows of one app overflow a 1080p screen, wrap to rows if that ever matters.
        int pw = (int)Math.Ceiling((wins.Count * CardW + Pad + 2) * scale), ph = (int)Math.Ceiling((TitleH + ThumbH + Pad * 3 + 2) * scale);
        var screen = System.Windows.Forms.Screen.FromRectangle(anchor).Bounds;
        int x = Math.Clamp(anchor.Left + anchor.Width / 2 - pw / 2, screen.Left + 8, Math.Max(screen.Left + 8, screen.Right - pw - 8));
        rect = new System.Drawing.Rectangle(x, bottom - ph, pw, ph);
        Native.SetWindowPos(hwnd, Native.HWND_TOPMOST, rect.X, rect.Y, rect.Width, rect.Height, Native.SWP_NOACTIVATE);
        if (!IsVisible)
        {
            Show();
            ((UIElement)Content).Opacity = 0;
            ((UIElement)Content).BeginAnimation(OpacityProperty, new System.Windows.Media.Animation.DoubleAnimation(0, 1, TimeSpan.FromMilliseconds(140)));
        }
        watch.Start();
        // Thumbnails go where the layout put the placeholders, so wait for it.
        Dispatcher.BeginInvoke(DispatcherPriority.Loaded, Place);
    }

    FrameworkElement Card(AppWindow w)
    {
        var close = new TextBlock { Text = "", FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"), FontSize = 10, Padding = new Thickness(6), Opacity = 0, Cursor = Cursors.Hand, VerticalAlignment = VerticalAlignment.Center };
        close.MouseLeftButtonUp += (_, e) =>
        {
            e.Handled = true;
            Native.PostMessage(w.Hwnd, Native.WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
            Build(showing.Where(x => x.Hwnd != w.Hwnd).ToList());
        };
        var title = new TextBlock { Text = w.Title, TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(4, 0, 0, 0) };
        var head = new DockPanel { Height = TitleH };
        DockPanel.SetDock(close, System.Windows.Controls.Dock.Right);
        head.Children.Add(close);
        head.Children.Add(title);

        var box = new Grid { Width = ThumbW, Height = ThumbH, Tag = w };
        var stack = new StackPanel { Children = { head, box } };
        var card = new Border { Child = stack, Width = CardW - Pad, Margin = new Thickness(Pad / 2), Padding = new Thickness(4, 0, 4, 4), CornerRadius = new CornerRadius(8), Background = Brushes.Transparent, Cursor = Cursors.Hand };
        var hover = new SolidColorBrush(Color.FromArgb(0x26, 255, 255, 255));
        card.MouseEnter += (_, _) => { card.Background = hover; close.Opacity = 0.9; };
        card.MouseLeave += (_, _) => { card.Background = Brushes.Transparent; close.Opacity = 0; };
        card.MouseLeftButtonUp += (_, _) =>
        {
            if (Native.IsIconic(w.Hwnd)) Native.ShowWindow(w.Hwnd, Native.SW_RESTORE);
            Native.SetForegroundWindow(w.Hwnd);
            HideNow();
        };
        return card;
    }

    void Place()
    {
        if (!IsVisible || Content is not Border surface) return;
        UpdateLayout();
        double dpi = VisualTreeHelper.GetDpi(this).DpiScaleX;
        foreach (var box in Boxes(surface))
        {
            var w = (AppWindow)box.Tag;
            var r = box.TransformToAncestor(this).TransformBounds(new Rect(box.RenderSize));
            if (DwmRegisterThumbnail(hwnd, w.Hwnd, out var t) != 0) continue;
            DwmQueryThumbnailSourceSize(t, out var src);
            if (src.H < 60) // minimized windows only report their title strip: the icon reads better
            {
                DwmUnregisterThumbnail(t);
                box.Children.Add(new Image { Source = Icons.For(w.Exe), Width = 48, Height = 48 });
                continue;
            }
            thumbs.Add(t);
            var (fw, fh) = Fit(src.W, src.H, r.Width * dpi, r.Height * dpi);
            int left = (int)Math.Round(r.X * dpi + (r.Width * dpi - fw) / 2), top = (int)Math.Round(r.Y * dpi + (r.Height * dpi - fh) / 2);
            var props = new THUMB_PROPS
            {
                Flags = 0x1 | 0x4 | 0x8 | 0x10, // RECTDESTINATION | OPACITY | VISIBLE | SOURCECLIENTAREAONLY
                Dest = new Native.RECT { Left = left, Top = top, Right = left + (int)fw, Bottom = top + (int)fh },
                Opacity = 255, Visible = true, ClientOnly = false,
            };
            DwmUpdateThumbnailProperties(t, ref props);
        }
    }

    static IEnumerable<Grid> Boxes(DependencyObject d)
    {
        for (int i = 0; i < VisualTreeHelper.GetChildrenCount(d); i++)
        {
            var c = VisualTreeHelper.GetChild(d, i);
            if (c is Grid { Tag: AppWindow } g) yield return g;
            else foreach (var deep in Boxes(c)) yield return deep;
        }
    }

    /// Source size scaled to fit the box, keeping its aspect ratio (never enlarged).
    public static (double W, double H) Fit(int srcW, int srcH, double boxW, double boxH)
    {
        if (srcW <= 0 || srcH <= 0) return (0, 0);
        double k = Math.Min(1, Math.Min(boxW / srcW, boxH / srcH));
        return (Math.Floor(srcW * k), Math.Floor(srcH * k));
    }

    /// Stays while the mouse is on the panel or the icon (with a little slack for the gap between them).
    void Watch()
    {
        var p = System.Windows.Forms.Cursor.Position;
        var a = anchor; a.Inflate(6, 6);
        var r = rect; r.Inflate(6, 12);
        if (a.Contains(p) || r.Contains(p)) lastInside = DateTime.Now;
        if (DateTime.Now > stickyUntil && (DateTime.Now - lastInside).TotalMilliseconds > 300) HideNow();
    }

    void HideNow()
    {
        watch.Stop();
        ClearThumbs();
        showing = new();
        Hide();
    }

    void ClearThumbs()
    {
        foreach (var t in thumbs) DwmUnregisterThumbnail(t);
        thumbs.Clear();
    }
}
