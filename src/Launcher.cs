using System.Collections.ObjectModel;
using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using Forms = System.Windows.Forms;

namespace DomGlass;

/// Start replacement, Spotlight style: one glass panel with a search pill, grouped results and key hints.
/// Created once and only hidden/shown, so opening is instant.
sealed class Launcher : GlassPopup
{
    static Launcher? instance;
    public static void Warm() => instance ??= new Launcher();
    public static void Toggle()
    {
        Warm();
        if (instance!.IsVisible) instance.Dismiss(); else instance.Open();
    }

    static readonly FontFamily IconFont = new("Segoe Fluent Icons, Segoe MDL2 Assets");
    readonly TextBox box;
    readonly TextBlock hint;
    readonly ListBox list;
    ObservableCollection<Result> results = new();
    int seq;

    Launcher()
    {
        box = new TextBox
        {
            FontSize = 22, FontWeight = FontWeights.Light, Background = Brushes.Transparent, BorderThickness = new Thickness(0),
            Foreground = Brushes.White, CaretBrush = Brushes.White, VerticalContentAlignment = VerticalAlignment.Center,
        };
        hint = new TextBlock { Text = "Buscar apps, arquivos e pastas, ou fazer uma conta", FontSize = 22, FontWeight = FontWeights.Light, Opacity = 0.4, IsHitTestVisible = false, Margin = new Thickness(3, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center };
        var lens = new TextBlock { Text = "", FontFamily = IconFont, FontSize = 20, Opacity = 0.75, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(2, 0, 14, 0) };
        var field = new Grid();
        field.Children.Add(hint);
        field.Children.Add(box);
        var pillRow = new DockPanel();
        DockPanel.SetDock(lens, System.Windows.Controls.Dock.Left);
        pillRow.Children.Add(lens);
        pillRow.Children.Add(field);
        // The search field sits in its own frosted pill, a step lighter than the panel.
        // Like the control center: the field sits on the glass itself, a hairline divides it from the results.
        // Grab handle (iOS sheet style): the obvious place to drag the window from.
        var grip = new Border { Width = 38, Height = 5, CornerRadius = new CornerRadius(2.5), Background = new SolidColorBrush(Color.FromArgb(0x55, 0xFF, 0xFF, 0xFF)), HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 7, 0, 0), Cursor = Cursors.SizeAll };
        var pill = new Border { Child = new StackPanel { Children = { grip, new Border { Child = pillRow, Padding = new Thickness(4, 8, 4, 12) } } }, Background = Brushes.Transparent, Margin = new Thickness(18, 0, 18, 0) };
        var topLine = Hairline(new Thickness(18, 0, 18, 8));

        list = new ListBox
        {
            Background = Brushes.Transparent, BorderThickness = new Thickness(0), Margin = new Thickness(12, 0, 12, 0),
            ItemsSource = results,
            ItemTemplate = (DataTemplate)Application.Current.Resources["ResultTemplate"],
            ItemContainerStyle = (Style)Application.Current.Resources["ResultItem"],
        };
        ScrollViewer.SetHorizontalScrollBarVisibility(list, ScrollBarVisibility.Disabled);
        VirtualizingPanel.SetVirtualizationMode(list, VirtualizationMode.Recycling);
        VirtualizingPanel.SetScrollUnit(list, ScrollUnit.Pixel); // smooth scrolling instead of item jumps
        SmoothScroll.AttachTo(list);

        var footer = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 10, 18, 14), Opacity = 0.9 };
        footer.Children.Add(KeyHint("↵", "Abrir"));
        footer.Children.Add(KeyHint("Ctrl ↵", "Mostrar na pasta"));
        footer.Children.Add(KeyHint("Ctrl ±", "Zoom"));
        footer.Children.Add(KeyHint("Esc", "Fechar"));

        var bottom = new StackPanel { Children = { Hairline(new Thickness(18, 4, 18, 0)), footer } };
        var root = new DockPanel();
        DockPanel.SetDock(pill, System.Windows.Controls.Dock.Top);
        DockPanel.SetDock(topLine, System.Windows.Controls.Dock.Top);
        DockPanel.SetDock(bottom, System.Windows.Controls.Dock.Bottom);
        root.Children.Add(pill);
        root.Children.Add(topLine);
        root.Children.Add(bottom);
        root.Children.Add(list);
        GlassTint = 0; // fully clear glass: only the blur of what is behind
        root.LayoutTransform = zoom;
        Content = ShellWindow.Surface(root, 18, clear: true);
        // Zoom (icons + text): Ctrl+wheel, Ctrl +/-, Ctrl 0 resets. Kept per monitor.
        PreviewMouseWheel += (_, e) => { if (Keyboard.Modifiers.HasFlag(ModifierKeys.Control)) { e.Handled = true; Zoom(e.Delta > 0 ? 0.1 : -0.1); } };

        box.TextChanged += (_, _) =>
        {
            hint.Visibility = box.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
            _ = Search(box.Text);
        };
        box.PreviewKeyDown += OnKey;

        // Resizable by the edges (size kept for next time) and movable by dragging any empty area.
        ResizeMode = ResizeMode.CanResize;
        MinWidth = 480; MinHeight = 320;
        System.Windows.Shell.WindowChrome.SetWindowChrome(this, new System.Windows.Shell.WindowChrome
        {
            CaptionHeight = 0, GlassFrameThickness = new Thickness(-1), ResizeBorderThickness = new Thickness(8), UseAeroCaptionButtons = false,
        });
        // Drag from anywhere that isn't the text being typed, a result or the scrollbar (Preview: the list would swallow the click).
        root.Background = Brushes.Transparent;
        root.PreviewMouseLeftButtonDown += (_, e) =>
        {
            if (e.OriginalSource is not DependencyObject d || Inside<TextBox>(d) || Inside<ListBoxItem>(d) || Inside<System.Windows.Controls.Primitives.ScrollBar>(d)) return;
            e.Handled = true;
            try { DragMove(); } catch { }
        };
        IsVisibleChanged += (_, _) =>
        {
            Dock.Held = IsVisible; // the dock rises with the search
            if (IsVisible || ActualWidth < MinWidth) return;
            // Saved for the monitor it ended up on (it may have been dragged to the other one).
            var l = Layout(Settings.Key(Forms.Screen.FromHandle(Hwnd)));
            if (Math.Abs(ActualWidth - l.Width) < 1 && Math.Abs(ActualHeight - l.Height) < 1 && l.Zoom == zoom.ScaleX) return;
            l.Width = ActualWidth;
            l.Height = ActualHeight;
            l.Zoom = zoom.ScaleX;
            App.Config.Save();
        };
        list.PreviewMouseLeftButtonUp += (_, e) =>
        {
            if (ItemsControl.ContainerFromElement(list, (DependencyObject)e.OriginalSource) is ListBoxItem { Content: Result { IsHeader: false } r })
                OpenResult(r, Keyboard.Modifiers.HasFlag(ModifierKeys.Control));
        };
    }

    static bool Inside<T>(DependencyObject d) where T : DependencyObject
    {
        for (var x = d; x != null; x = x is Visual or System.Windows.Media.Media3D.Visual3D ? VisualTreeHelper.GetParent(x) : LogicalTreeHelper.GetParent(x))
            if (x is T) return true;
        return false;
    }

    static Border Hairline(Thickness margin) => new() { Height = 1, Margin = margin, Background = new SolidColorBrush(Color.FromArgb(0x1E, 0xFF, 0xFF, 0xFF)) };

    static UIElement KeyHint(string key, string label)
    {
        var cap = new Border
        {
            Child = new TextBlock { Text = key, FontSize = 13, FontWeight = FontWeights.SemiBold },
            Padding = new Thickness(8, 2, 8, 3), CornerRadius = new CornerRadius(6), Margin = new Thickness(0, 0, 8, 0),
            Background = new SolidColorBrush(Color.FromArgb(0x1E, 0xFF, 0xFF, 0xFF)),
            BorderBrush = new SolidColorBrush(Color.FromArgb(0x30, 0xFF, 0xFF, 0xFF)), BorderThickness = new Thickness(1),
        };
        var row = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(16, 0, 0, 0) };
        row.Children.Add(cap);
        row.Children.Add(new TextBlock { Text = label, FontSize = 13.5, VerticalAlignment = VerticalAlignment.Center });
        return row;
    }

    /// Centered near the top of the monitor under the mouse.
    void Open()
    {
        AppIndex.Refresh(); // background; new installs show up on the next open
        box.Clear();
        _ = Search("");
        var (wa, s) = UnderMouse();
        var l = Layout(Settings.Key(Forms.Screen.FromPoint(Forms.Cursor.Position)));
        zoom.ScaleX = zoom.ScaleY = l.Zoom;
        int w = (int)(l.Width * s), h = (int)(l.Height * s);
        ShowAt(wa.X + (wa.Width - w) / 2, wa.Y + (int)(wa.Height * 0.12), w, h);
        box.Focus();
        Keyboard.Focus(box);
    }

    readonly ScaleTransform zoom = new(1, 1);

    static SearchLayout Layout(string monitor)
    {
        if (!App.Config.SearchLayouts.TryGetValue(monitor, out var l)) App.Config.SearchLayouts[monitor] = l = new SearchLayout();
        return l;
    }

    void Zoom(double delta)
    {
        double z = delta == 0 ? 1 : Math.Round(Math.Clamp(zoom.ScaleX + delta, 0.7, 1.6), 2);
        zoom.ScaleX = zoom.ScaleY = z;
    }

    async Task Search(string text)
    {
        int id = ++seq;
        var q = text.Trim();
        var r = new ObservableCollection<Result>();
        if (q.Length == 0)
        {
            var pins = Pins.All();
            if (pins.Count > 0)
            {
                r.Add(Result.Header("Fixados"));
                foreach (var p in pins) r.Add(new Result { Title = DisplayName(p.Exe), Subtitle = "Fixado", Target = p.Launch });
            }
            r.Add(Result.Header("Todos os apps"));
            foreach (var a in AppIndex.All) r.Add(AppResult(a));
        }
        else
        {
            if (Calc.TryEval(q, out var v))
            {
                r.Add(Result.Header("Calculadora"));
                r.Add(new Result { Title = v, Subtitle = $"{q} · Enter copia o resultado", Target = v, IsCalc = true });
            }
            var apps = AppIndex.Match(q).Take(8).ToList();
            if (apps.Count > 0)
            {
                r.Add(Result.Header("Melhor resultado"));
                r.Add(AppResult(apps[0], top: true));
                if (apps.Count > 1)
                {
                    r.Add(Result.Header("Aplicativos"));
                    foreach (var a in apps.Skip(1)) r.Add(AppResult(a));
                }
            }
        }
        results = r;
        list.ItemsSource = r;
        SelectFirst();
        if (list.SelectedItem != null) list.ScrollIntoView(r[0]);

        if (q.Length < 2) return;
        await Task.Delay(120); // let fast typing settle before asking Everything / the index
        if (id != seq) return;
        var files = await Task.Run(() => FileSearch.Query(q, 12));
        if (id != seq || files.Count == 0) return;
        r.Add(Result.Header("Arquivos e pastas"));
        foreach (var f in files) r.Add(f);
        if (list.SelectedIndex < 0) SelectFirst();
    }

    void SelectFirst()
    {
        int i = results.ToList().FindIndex(x => !x.IsHeader);
        list.SelectedIndex = i;
    }

    static Result AppResult((string Name, string Id) a, bool top = false) =>
        new() { Title = a.Name, Subtitle = "Aplicativo", Target = @"shell:AppsFolder\" + a.Id, IsTop = top };

    static string DisplayName(string exe)
    {
        try { var d = FileVersionInfo.GetVersionInfo(exe).FileDescription; if (!string.IsNullOrWhiteSpace(d)) return d; } catch { }
        return Path.GetFileNameWithoutExtension(exe);
    }

    void OnKey(object sender, KeyEventArgs e)
    {
        switch (e.Key)
        {
            case Key.Down: Move(1); break;
            case Key.Up: Move(-1); break;
            case Key.PageDown: Move(8); break;
            case Key.PageUp: Move(-8); break;
            case Key.Escape: Dismiss(); break;
            case Key.OemPlus or Key.Add when Keyboard.Modifiers.HasFlag(ModifierKeys.Control): Zoom(0.1); break;
            case Key.OemMinus or Key.Subtract when Keyboard.Modifiers.HasFlag(ModifierKeys.Control): Zoom(-0.1); break;
            case Key.D0 or Key.NumPad0 when Keyboard.Modifiers.HasFlag(ModifierKeys.Control): Zoom(0); break;
            case Key.Enter:
                if (list.SelectedItem is Result { IsHeader: false } r) OpenResult(r, Keyboard.Modifiers.HasFlag(ModifierKeys.Control));
                break;
            default: return;
        }
        e.Handled = true;
    }

    /// Steps over section headers.
    void Move(int delta)
    {
        if (results.Count == 0) return;
        int dir = Math.Sign(delta), i = list.SelectedIndex, steps = Math.Abs(delta);
        while (steps > 0)
        {
            int j = i + dir;
            while (j >= 0 && j < results.Count && results[j].IsHeader) j += dir;
            if (j < 0 || j >= results.Count) break;
            i = j;
            steps--;
        }
        list.SelectedIndex = i;
        list.ScrollIntoView(list.SelectedItem);
    }

    /// Enter opens; Ctrl+Enter shows the file in its folder.
    [System.Runtime.InteropServices.DllImport("shell32.dll")]
    static extern int SHGetKnownFolderPath([System.Runtime.InteropServices.MarshalAs(System.Runtime.InteropServices.UnmanagedType.LPStruct)] Guid id, uint flags, IntPtr token, out IntPtr path);

    /// A file/folder as is; a desktop app (shell:AppsFolder\{KnownFolder}\...pp.exe) resolved to its exe. Store apps: null.
    static string? ExePath(string target)
    {
        if (File.Exists(target) || Directory.Exists(target)) return target;
        const string apps = @"shell:AppsFolder\";
        if (!target.StartsWith(apps, StringComparison.OrdinalIgnoreCase)) return null;
        var id = target[apps.Length..];
        if (File.Exists(id)) return id;
        int close = id.IndexOf('}');
        if (id.StartsWith('{') && close > 0 && Guid.TryParse(id[1..close], out var folder) && SHGetKnownFolderPath(folder, 0, IntPtr.Zero, out var p) == 0)
        {
            var root = System.Runtime.InteropServices.Marshal.PtrToStringUni(p);
            System.Runtime.InteropServices.Marshal.FreeCoTaskMem(p);
            var full = Path.Combine(root!, id[(close + 1)..].TrimStart('\\'));
            if (File.Exists(full)) return full;
        }
        return null;
    }

    void OpenResult(Result r, bool showInFolder)
    {
        Hide();
        try
        {
            if (r.IsCalc) Clipboard.SetText(r.Target);
            else if (showInFolder && ExePath(r.Target) is string path)
                Process.Start("explorer.exe", $"/select,\"{path}\"");
            else
                Process.Start(new ProcessStartInfo(r.Target) { UseShellExecute = true });
        }
        catch { /* target gone or clipboard busy */ }
    }
}
