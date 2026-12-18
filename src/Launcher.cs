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
    static readonly Brush HairlineBrush = Frozen(0x1E);
    readonly Image headIcon = new() { Width = 30, Height = 30 };
    readonly Border details;
    readonly Image detailIcon = new() { Width = 72, Height = 72, HorizontalAlignment = HorizontalAlignment.Left, Margin = new Thickness(0, 0, 0, 14) };
    readonly TextBlock detailKind = new() { FontSize = 12, FontWeight = FontWeights.SemiBold, Opacity = 0.75 };
    readonly TextBlock detailTitle = new() { FontSize = 19, FontWeight = FontWeights.SemiBold, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 2, 0, 3) };
    readonly TextBlock detailSub = new() { FontSize = 13, Opacity = 0.6, TextWrapping = TextWrapping.Wrap };
    readonly StackPanel actions = new();
    ObservableCollection<Result> results = new();
    int seq;

    Launcher()
    {
        box = new TextBox
        {
            FontSize = 21, FontWeight = FontWeights.Light, Background = Brushes.Transparent, BorderThickness = new Thickness(0),
            Foreground = Brushes.White, CaretBrush = Brushes.White, VerticalContentAlignment = VerticalAlignment.Center,
        };
        hint = new TextBlock { Text = "Pesquise apps, arquivos, pastas e contas", FontSize = 21, FontWeight = FontWeights.Light, Opacity = 0.6, IsHitTestVisible = false, Margin = new Thickness(3, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center };
        // Left of the field: the selected result's icon (the lens when nothing is selected).
        var lens = new TextBlock { Text = "", FontFamily = IconFont, FontSize = 19, Opacity = 0.75, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
        var lead = new Grid { Width = 30, Height = 30, Margin = new Thickness(0, 0, 12, 0), Children = { lens, headIcon } };
        headIcon.SetBinding(UIElement.VisibilityProperty, new System.Windows.Data.Binding(nameof(Image.Source)) { Source = headIcon, Converter = new NullToCollapsed() });
        lens.SetBinding(UIElement.VisibilityProperty, new System.Windows.Data.Binding(nameof(Image.Source)) { Source = headIcon, Converter = new NullToCollapsed { Invert = true } });
        var field = new Grid();
        field.Children.Add(hint);
        field.Children.Add(box);
        // Right of the field: Launchpad, power menu, DomGlass settings.
        var tools = new StackPanel { Orientation = Orientation.Horizontal, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(10, 0, 0, 0) };
        tools.Children.Add(Tool("", "Launchpad", _ => { Dismiss(); Launchpad.Toggle(); }));
        tools.Children.Add(Tool("", "Energia", PowerMenu));
        tools.Children.Add(Tool("", "Configurações do DomGlass", _ => { Dismiss(); SettingsWindow.Open(); }));
        var head = new DockPanel { Margin = new Thickness(22, 24, 16, 22) };
        DockPanel.SetDock(lead, System.Windows.Controls.Dock.Left);
        DockPanel.SetDock(tools, System.Windows.Controls.Dock.Right);
        head.Children.Add(lead);
        head.Children.Add(tools);
        head.Children.Add(field);
        var topLine = Hairline(new Thickness(0));

        list = new ListBox
        {
            Background = Brushes.Transparent, BorderThickness = new Thickness(0), Margin = new Thickness(8, 6, 8, 6),
            ItemsSource = results,
            ItemTemplate = (DataTemplate)Application.Current.Resources["ResultTemplate"],
            ItemContainerStyle = (Style)Application.Current.Resources["ResultItem"],
        };
        ScrollViewer.SetHorizontalScrollBarVisibility(list, ScrollBarVisibility.Disabled);
        ScrollViewer.SetVerticalScrollBarVisibility(list, ScrollBarVisibility.Hidden);
        VirtualizingPanel.SetVirtualizationMode(list, VirtualizationMode.Recycling);
        VirtualizingPanel.SetScrollUnit(list, ScrollUnit.Pixel); // smooth scrolling instead of item jumps
        SmoothScroll.AttachTo(list);
        list.SelectionChanged += (_, _) => ShowDetails(list.SelectedItem as Result);

        // Details of the selected result, with its actions at the bottom (each with its shortcut).
        var info = new StackPanel { Children = { detailIcon, detailKind, detailTitle, detailSub } };
        DockPanel.SetDock(actions, System.Windows.Controls.Dock.Bottom);
        var detailsPanel = new DockPanel { Margin = new Thickness(18, 18, 12, 12), Children = { actions, info } };
        details = new Border { Width = 300, BorderThickness = new Thickness(1, 0, 0, 0), BorderBrush = HairlineBrush, Child = detailsPanel };
        var body = new DockPanel();
        DockPanel.SetDock(details, System.Windows.Controls.Dock.Right);
        body.Children.Add(details);
        body.Children.Add(list);
        // Narrow window: the list keeps the whole width.
        SizeChanged += (_, _) => details.Visibility = ActualWidth / zoom.ScaleX < 620 ? Visibility.Collapsed : Visibility.Visible;

        var footer = new DockPanel { Margin = new Thickness(22, 8, 18, 9) };
        var keys = new StackPanel { Orientation = Orientation.Horizontal };
        keys.Children.Add(KeyHint("", "Abrir"));
        keys.Children.Add(KeyHint("Esc", "Fechar"));
        DockPanel.SetDock(keys, System.Windows.Controls.Dock.Right);
        footer.Children.Add(keys);
        footer.Children.Add(new TextBlock { Text = "Pesquisa do DomGlass", FontSize = 12, FontWeight = FontWeights.SemiBold, Opacity = 0.5, VerticalAlignment = VerticalAlignment.Center });

        var bottom = new StackPanel { Children = { Hairline(new Thickness(0)), footer } };
        var root = new DockPanel();
        DockPanel.SetDock(head, System.Windows.Controls.Dock.Top);
        DockPanel.SetDock(topLine, System.Windows.Controls.Dock.Top);
        DockPanel.SetDock(bottom, System.Windows.Controls.Dock.Bottom);
        root.Children.Add(head);
        root.Children.Add(topLine);
        root.Children.Add(bottom);
        root.Children.Add(body);
        GlassTint = 0; // fully clear glass: only the blur of what is behind
        root.LayoutTransform = zoom;
        var surface = ShellWindow.Surface(root, 26, clear: true);
        // Smoky glass: a dark warm tint over the blur keeps text readable on any wallpaper while the background shows through.
        surface.Background = new SolidColorBrush(Color.FromArgb(0x8C, 0x1E, 0x18, 0x18));
        Content = surface;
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
            if (e.OriginalSource is not DependencyObject d || Inside<TextBox>(d) || Inside<ListBoxItem>(d) || Inside<System.Windows.Controls.Primitives.ButtonBase>(d) || Inside<System.Windows.Controls.Primitives.ScrollBar>(d)) return;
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
                Run(Keyboard.Modifiers.HasFlag(ModifierKeys.Control) ? Act.Location : Act.Open, r);
        };
    }

    static bool Inside<T>(DependencyObject d) where T : DependencyObject
    {
        for (var x = d; x != null; x = x is Visual or System.Windows.Media.Media3D.Visual3D ? VisualTreeHelper.GetParent(x) : LogicalTreeHelper.GetParent(x))
            if (x is T) return true;
        return false;
    }

    static Border Hairline(Thickness margin) => new() { Height = 1, Margin = margin, Background = HairlineBrush };
    static Brush Frozen(byte alpha) { var b = new SolidColorBrush(Color.FromArgb(alpha, 255, 255, 255)); b.Freeze(); return b; }

    static Button Tool(string glyph, string tip, Action<Button> click)
    {
        var b = new Button { Content = glyph, ToolTip = tip, Style = (Style)Application.Current.Resources["Glass"], FontSize = 15, Padding = new Thickness(8, 6, 8, 6), Margin = new Thickness(2, 0, 0, 0) };
        b.Click += (_, _) => click(b);
        return b;
    }

    void PowerMenu(Button anchor)
    {
        var m = new ContextMenu { PlacementTarget = anchor, Placement = System.Windows.Controls.Primitives.PlacementMode.Bottom };
        foreach (var (text, glyph, run) in new (string, string, Action)[]
        {
            ("Bloquear", "\uE72E", Power.Lock), ("Suspender", "\uE708", Power.Sleep), ("Reiniciar", "\uE777", Power.Restart), ("Desligar", "\uE7E8", Power.Off),
        })
        {
            var i = new MenuItem { Header = text, Icon = new TextBlock { Text = glyph, FontFamily = IconFont } };
            i.Click += (_, _) => { Dismiss(); run(); };
            m.Items.Add(i);
        }
        m.IsOpen = true;
    }

    /// Footer hint: the key, then what it does, plain text like the rest of the footer.
    static UIElement KeyHint(string key, string label)
    {
        var t = new TextBlock { Margin = new Thickness(16, 0, 0, 0), FontSize = 12.5, VerticalAlignment = VerticalAlignment.Center };
        KeyRuns(t.Inlines, key + "  ", Frozen(0xA6));
        t.Inlines.Add(new System.Windows.Documents.Run(label) { Foreground = Frozen(0xD9) });
        return t;
    }

    /// Key names as text, with the Enter key drawn from the icon font (the text fonts only have a tiny fallback for it).
    static void KeyRuns(System.Windows.Documents.InlineCollection into, string keys, Brush? color)
    {
        foreach (var part in System.Text.RegularExpressions.Regex.Split(keys, "()"))
        {
            if (part.Length == 0) continue;
            var run = new System.Windows.Documents.Run(part);
            if (part == "") run.FontFamily = IconFont;
            if (color != null) run.Foreground = color;
            into.Add(run);
        }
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
                foreach (var p in pins) r.Add(new Result { Title = DisplayName(p.Exe), Subtitle = "Aplicativo fixado", Target = p.Launch, IconPath = p.Exe });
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
        await Task.Delay(120); // let fast typing settle before asking the file index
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
            case Key.Enter or Key.E or Key.C when list.SelectedItem is Result { IsHeader: false } r && KeyAction(e.Key, Keyboard.Modifiers) is Act a:
                if (a != Act.Open && !ActionsFor(r, ExePath(r.Target)).Contains(a)) return; // e.g. Ctrl+Shift+C on an app: the text box keeps it
                Run(a, r);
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

    /// What can be done with a result. The first one is what Enter and a click do.
    public enum Act { Open, Admin, Location, CopyPath, CopyValue }

    static readonly string[] Runnable = { ".exe", ".bat", ".cmd", ".msi", ".lnk", ".ps1" };

    /// path: the file, folder or desktop app's exe behind the result (null for Store apps and the calculator).
    public static List<Act> ActionsFor(Result r, string? path)
    {
        if (r.IsHeader) return new();
        if (r.IsCalc) return new() { Act.CopyValue };
        var acts = new List<Act> { Act.Open };
        if (path == null) return acts;
        bool app = r.Target.StartsWith(@"shell:AppsFolder\", StringComparison.OrdinalIgnoreCase);
        if (Runnable.Contains(Path.GetExtension(path), StringComparer.OrdinalIgnoreCase)) acts.Add(Act.Admin);
        acts.Add(Act.Location);
        if (!app) acts.Add(Act.CopyPath); // a file or folder: its path is worth copying
        return acts;
    }

    /// Enter = open, Ctrl+Shift+Enter = as admin, Ctrl+Enter or Ctrl+Shift+E = file location, Ctrl+Shift+C = copy path.
    public static Act? KeyAction(Key key, ModifierKeys mods) =>
        (key, mods.HasFlag(ModifierKeys.Control), mods.HasFlag(ModifierKeys.Shift)) switch
        {
            (Key.Enter, true, true) => Act.Admin,
            (Key.Enter, true, false) => Act.Location,
            (Key.Enter, false, _) => Act.Open, // "Open" = the result's first action (the calculator copies)
            (Key.E, true, true) => Act.Location,
            (Key.C, true, true) => Act.CopyPath,
            _ => null,
        };

    static (string Label, string Keys) Describe(Act a) => a switch
    {
        Act.Open => ("Abrir", ""),
        Act.Admin => ("Executar como administrador", "Ctrl Shift "),
        Act.Location => ("Abrir local do arquivo", "Ctrl Shift E"),
        Act.CopyPath => ("Copiar caminho", "Ctrl Shift C"),
        _ => ("Copiar resultado", ""),
    };

    void ShowDetails(Result? r)
    {
        actions.Children.Clear();
        headIcon.Source = r is { IsHeader: false, IsCalc: false } ? r.Icon : null;
        if (r == null || r.IsHeader) { detailIcon.Source = null; detailKind.Text = detailTitle.Text = detailSub.Text = ""; return; }
        var path = ExePath(r.Target);
        detailIcon.Source = r.IsCalc ? null : ShellIcons.Large(r.IconPath ?? r.Target, 96) ?? r.Icon;
        detailIcon.Visibility = r.IsCalc ? Visibility.Collapsed : Visibility.Visible;
        detailKind.Text = Section(r);
        detailTitle.Text = r.Title;
        detailTitle.FontSize = r.IsCalc ? 30 : 19;
        // Files and folders show where they are; apps and pinned shortcuts keep their short subtitle.
        bool showPath = path != null && !r.Target.StartsWith("shell:", StringComparison.OrdinalIgnoreCase) && !path.EndsWith(".lnk", StringComparison.OrdinalIgnoreCase);
        detailSub.Text = r.IsCalc ? r.Subtitle.Split(" · ")[0] : showPath ? path : r.Subtitle;
        bool first = true;
        foreach (var a in ActionsFor(r, path))
        {
            var (label, keys) = Describe(a);
            var row = new DockPanel();
            var k = new TextBlock { FontSize = 12.5, Opacity = 0.65, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(10, 0, 0, 0) };
            KeyRuns(k.Inlines, keys, null);
            DockPanel.SetDock(k, System.Windows.Controls.Dock.Right);
            row.Children.Add(k);
            row.Children.Add(new TextBlock { Text = label, FontSize = 13.5, TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center });
            var b = new Button
            {
                Content = row, Style = (Style)Application.Current.Resources["Glass"], FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI"),
                HorizontalContentAlignment = HorizontalAlignment.Stretch, Padding = new Thickness(10, 8, 10, 8), Margin = new Thickness(0, 1, 0, 1),
                Background = first ? Frozen(0x1A) : Brushes.Transparent, // the default action, like Enter
            };
            b.Click += (_, _) => Run(a, r);
            actions.Children.Add(b);
            first = false;
        }
    }

    /// The section a result is listed under ("Aplicativos", "Arquivos e pastas"...).
    string Section(Result r)
    {
        int i = results.IndexOf(r);
        for (; i >= 0; i--) if (results[i].IsHeader) return results[i].Title == "Melhor resultado" ? "Aplicativo" : results[i].Title;
        return "";
    }

    void Run(Act a, Result r)
    {
        var path = ExePath(r.Target);
        var acts = ActionsFor(r, path);
        if (acts.Count == 0) return;
        if (!acts.Contains(a)) a = acts[0]; // Open on the calculator copies; a missing action falls back to the default
        Hide();
        try
        {
            switch (a)
            {
                case Act.CopyValue: Clipboard.SetText(r.Target); break;
                case Act.CopyPath: Clipboard.SetText(path!); break;
                case Act.Location: Process.Start("explorer.exe", $"/select,\"{path}\""); break;
                case Act.Admin: Process.Start(new ProcessStartInfo(path!) { UseShellExecute = true, Verb = "runas" }); break;
                default: Process.Start(new ProcessStartInfo(r.Target) { UseShellExecute = true }); break;
            }
        }
        catch { /* target gone, UAC declined or clipboard busy */ }
    }

    sealed class NullToCollapsed : System.Windows.Data.IValueConverter
    {
        public bool Invert { get; init; }
        public object Convert(object? v, Type t, object? p, System.Globalization.CultureInfo c) => (v == null) != Invert ? Visibility.Collapsed : Visibility.Visible;
        public object ConvertBack(object? v, Type t, object? p, System.Globalization.CultureInfo c) => throw new NotSupportedException();
    }
}
