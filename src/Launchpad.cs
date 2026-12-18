using System.Diagnostics;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;

namespace DomGlass;

/// Full-screen grid of every installed app (opened from the last dock item). Type to filter, Esc or click outside to close.
sealed class Launchpad : GlassPopup
{
    static Launchpad? instance;
    public static void Toggle()
    {
        instance ??= new Launchpad();
        if (instance.IsVisible) instance.Dismiss(); else instance.Open();
    }

    const double Cell = 132, DockZone = 84, SheetWidth = 1500;
    static readonly FontFamily IconFont = new("Segoe Fluent Icons, Segoe MDL2 Assets");
    static readonly Brush Hover = Frozen(0x1A);

    readonly TextBox box = new()
    {
        FontSize = 15, Background = Brushes.Transparent, BorderThickness = new Thickness(0), Foreground = Brushes.White,
        CaretBrush = Brushes.White, VerticalContentAlignment = VerticalAlignment.Center,
    };
    readonly TextBlock hint = new() { Text = "Buscar", FontSize = 15, Opacity = 0.45, IsHitTestVisible = false, Margin = new Thickness(3, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center };
    readonly WrapPanel grid = new() { ItemWidth = Cell, ItemHeight = Cell, HorizontalAlignment = HorizontalAlignment.Center };
    readonly ScrollViewer scroll;
    int seq;

    Launchpad()
    {
        var field = new Grid { Width = 240 };
        field.Children.Add(hint);
        field.Children.Add(box);
        var pill = new Border
        {
            CornerRadius = new CornerRadius(12), Padding = new Thickness(12, 7, 12, 7), Margin = new Thickness(0, 36, 0, 28),
            HorizontalAlignment = HorizontalAlignment.Center, Background = Frozen(0x1C), BorderBrush = Frozen(0x2A), BorderThickness = new Thickness(1),
            Child = new StackPanel
            {
                Orientation = Orientation.Horizontal,
                Children = { new TextBlock { Text = "", FontFamily = IconFont, FontSize = 14, Opacity = 0.7, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 10, 0) }, field },
            },
        };

        scroll = new ScrollViewer { Content = grid, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled, Margin = new Thickness(40, 0, 40, 24) };
        var root = new DockPanel { Background = new SolidColorBrush(Color.FromArgb(0x30, 0, 0, 0)) }; // a touch of dim so icons pop over busy wallpapers
        DockPanel.SetDock(pill, System.Windows.Controls.Dock.Top);
        root.Children.Add(pill);
        root.Children.Add(scroll);
        Content = root;

        box.TextChanged += (_, _) => { hint.Visibility = box.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed; Fill(box.Text); };
        box.PreviewKeyDown += (_, e) =>
        {
            if (e.Key == Key.Escape) Dismiss();
            else if (e.Key == Key.Enter && grid.Children.Count > 0) Launch((string)((FrameworkElement)grid.Children[0]).Tag);
        };
        // Clicking the empty glass (not an app) closes, like macOS.
        root.MouseLeftButtonUp += (_, e) => { if (e.OriginalSource == root || e.OriginalSource == grid || e.OriginalSource is ScrollViewer) Dismiss(); };
        IsVisibleChanged += (_, _) => Dock.Held = IsVisible;

        // Smooth scrolling: the wheel sets a target, every display frame eases toward it.
        // The grid is cached as one GPU bitmap, so a frame only moves a texture instead of redrawing every tile.
        grid.CacheMode = new BitmapCache { EnableClearType = false, SnapsToDevicePixels = true };
        SmoothScroll.Attach(scroll);
    }

    void Open()
    {
        AppIndex.Refresh();
        var (wa, s) = UnderMouse();
        // Wide screens (ultrawide) get a centered sheet instead of a 3440 px wall of glass.
        int w = Math.Min(wa.Width, (int)(SheetWidth * s));
        int top = w < wa.Width ? (int)(16 * s) : 0;
        int h = wa.Height - (int)(DockZone * s) - top; // leave the dock visible underneath
        int cols = Math.Max(3, Math.Min(8, (int)((w / s - 80) / Cell)));
        grid.Width = cols * Cell;
        box.Clear();
        Fill("");
        scroll.ScrollToTop();
        ShowAt(wa.X + (wa.Width - w) / 2, wa.Y + top, w, h);
        Keyboard.Focus(box);
    }

    // Tiles are built once per app and reused: reopening or filtering only re-parents ready elements.
    readonly Dictionary<string, UIElement> tiles = new();

    void Fill(string q)
    {
        int id = ++seq;
        grid.Children.Clear();
        var apps = (string.IsNullOrWhiteSpace(q) ? AppIndex.All.ToList() : AppIndex.Match(q.Trim()))
            .Where(a => AppIndex.IsApp(a.Id, a.Name));
        foreach (var (name, appId) in apps)
        {
            if (!tiles.TryGetValue(appId, out var t)) tiles[appId] = t = Tile(name, @"shell:AppsFolder\" + appId, id);
            grid.Children.Add(t);
        }
    }

    UIElement Tile(string name, string target, int id)
    {
        var img = new Image { Width = 60, Height = 60, Margin = new Thickness(0, 4, 0, 8) };
        RenderOptions.SetBitmapScalingMode(img, BitmapScalingMode.HighQuality);
        // Normally preloaded at startup; if not yet, it streams in after the grid is on screen.
        if (ShellIcons.HasLarge(target)) img.Source = ShellIcons.Large(target, 96);
        else Dispatcher.BeginInvoke(DispatcherPriority.Background, () => img.Source = ShellIcons.Large(target, 96));

        var label = new TextBlock { Text = name, FontSize = 12, TextAlignment = TextAlignment.Center, TextWrapping = TextWrapping.Wrap, TextTrimming = TextTrimming.CharacterEllipsis, MaxHeight = 34, Margin = new Thickness(6, 0, 6, 0) };
        var tile = new Border
        {
            Tag = target, CornerRadius = new CornerRadius(18), Margin = new Thickness(6), Padding = new Thickness(0, 10, 0, 6),
            Background = Brushes.Transparent, Cursor = Cursors.Hand, ToolTip = name,
            Child = new StackPanel { Children = { img, label } },
            RenderTransformOrigin = new Point(0.5, 0.5), RenderTransform = new ScaleTransform(1, 1),
        };
        tile.MouseEnter += (_, _) => tile.Background = Hover;
        tile.MouseLeave += (_, _) => { tile.Background = Brushes.Transparent; Press(tile, 1); };
        tile.MouseLeftButtonDown += (_, _) => Press(tile, 0.92);
        tile.MouseLeftButtonUp += (_, e) => { e.Handled = true; Launch(target); };
        return tile;
    }

    static void Press(Border b, double to)
    {
        var st = (ScaleTransform)b.RenderTransform;
        var a = new System.Windows.Media.Animation.DoubleAnimation(to, TimeSpan.FromMilliseconds(110));
        st.BeginAnimation(ScaleTransform.ScaleXProperty, a);
        st.BeginAnimation(ScaleTransform.ScaleYProperty, a);
    }

    void Launch(string target)
    {
        Hide();
        try { Process.Start(new ProcessStartInfo(target) { UseShellExecute = true }); } catch { }
    }

    static Brush Frozen(byte alpha) { var b = new SolidColorBrush(Color.FromArgb(alpha, 255, 255, 255)); b.Freeze(); return b; }
}
