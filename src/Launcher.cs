using System.Collections.ObjectModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Shell;
using Forms = System.Windows.Forms;

namespace Vitral;

/// Start replacement: search box + all apps, files, folders and a calculator.
/// Created once and only hidden/shown, so opening is instant.
sealed class Launcher : GlassPopup
{
    static Launcher? instance;
    public static void Warm() => instance ??= new Launcher();
    public static void Toggle()
    {
        Warm();
        if (instance!.IsVisible) instance.Hide(); else instance.Open();
    }

    const double W = 680, H = 540;
    readonly TextBox box;
    readonly TextBlock hint;
    readonly ListBox list;
    ObservableCollection<Result> results = new();
    int seq;

    Launcher()
    {
        box = new TextBox
        {
            FontSize = 20, Background = Brushes.Transparent, BorderThickness = new Thickness(0),
            Foreground = Brushes.White, CaretBrush = Brushes.White, VerticalContentAlignment = VerticalAlignment.Center,
        };
        hint = new TextBlock { Text = "Buscar apps, arquivos, pastas ou fazer uma conta", FontSize = 20, Opacity = 0.45, IsHitTestVisible = false, Margin = new Thickness(3, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center };
        var glass = new TextBlock { Text = "", FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"), FontSize = 18, Opacity = 0.7, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 12, 0) };
        var field = new Grid();
        field.Children.Add(hint);
        field.Children.Add(box);
        var searchRow = new DockPanel { Margin = new Thickness(22, 18, 22, 14) };
        DockPanel.SetDock(glass, System.Windows.Controls.Dock.Left);
        searchRow.Children.Add(glass);
        searchRow.Children.Add(field);

        list = new ListBox
        {
            Background = Brushes.Transparent, BorderThickness = new Thickness(0), Margin = new Thickness(10, 0, 10, 10),
            ItemsSource = results,
            ItemTemplate = (DataTemplate)Application.Current.Resources["ResultTemplate"],
            ItemContainerStyle = (Style)Application.Current.Resources["ResultItem"],
        };
        ScrollViewer.SetHorizontalScrollBarVisibility(list, ScrollBarVisibility.Disabled);
        VirtualizingPanel.SetVirtualizationMode(list, VirtualizationMode.Recycling);

        var sep = new Border { Height = 1, Background = new SolidColorBrush(Color.FromArgb(0x22, 0xFF, 0xFF, 0xFF)), Margin = new Thickness(18, 0, 18, 8) };
        var root = new DockPanel();
        DockPanel.SetDock(searchRow, System.Windows.Controls.Dock.Top);
        DockPanel.SetDock(sep, System.Windows.Controls.Dock.Top);
        root.Children.Add(searchRow);
        root.Children.Add(sep);
        root.Children.Add(list);
        Content = ShellWindow.Surface(root);

        box.TextChanged += (_, _) =>
        {
            hint.Visibility = box.Text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
            _ = Search(box.Text);
        };
        box.PreviewKeyDown += OnKey;
        list.PreviewMouseLeftButtonUp += (_, e) =>
        {
            if (ItemsControl.ContainerFromElement(list, (DependencyObject)e.OriginalSource) is ListBoxItem { Content: Result r })
                OpenResult(r, Keyboard.Modifiers.HasFlag(ModifierKeys.Control));
        };
    }

    /// Centered near the top of the monitor under the mouse.
    void Open()
    {
        AppIndex.Refresh(); // background; new installs show up on the next open
        box.Clear();
        _ = Search("");
        var (wa, s) = UnderMouse();
        int w = (int)(W * s), h = (int)(H * s);
        ShowAt(wa.X + (wa.Width - w) / 2, wa.Y + (int)(wa.Height * 0.12), w, h);
        box.Focus();
        Keyboard.Focus(box);
    }

    async Task Search(string text)
    {
        int id = ++seq;
        var q = text.Trim();
        var r = new ObservableCollection<Result>();
        if (q.Length == 0)
        {
            foreach (var p in App.Config.Pinned)
                r.Add(new Result { Title = DisplayName(p), Subtitle = "Fixado", Target = p });
            foreach (var a in AppIndex.All) r.Add(AppResult(a));
        }
        else
        {
            if (Calc.TryEval(q, out var v)) r.Add(new Result { Title = "= " + v, Subtitle = "Calculadora · Enter copia o resultado", Target = v, IsCalc = true });
            foreach (var a in AppIndex.Match(q).Take(8)) r.Add(AppResult(a));
        }
        results = r;
        list.ItemsSource = r;
        if (r.Count > 0) { list.SelectedIndex = 0; list.ScrollIntoView(r[0]); }

        if (q.Length < 2) return;
        await Task.Delay(120); // let fast typing settle before asking the index
        if (id != seq) return;
        var files = await Task.Run(() => FileSearch.Query(q, 12));
        if (id != seq) return;
        foreach (var f in files) r.Add(f);
        if (list.SelectedIndex < 0 && r.Count > 0) list.SelectedIndex = 0;
    }

    static Result AppResult((string Name, string Id) a) => new() { Title = a.Name, Subtitle = "Aplicativo", Target = @"shell:AppsFolder\" + a.Id };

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
            case Key.Escape: Hide(); break;
            case Key.Enter:
                if (list.SelectedItem is Result r) OpenResult(r, Keyboard.Modifiers.HasFlag(ModifierKeys.Control));
                break;
            default: return;
        }
        e.Handled = true;
    }

    void Move(int delta)
    {
        if (results.Count == 0) return;
        list.SelectedIndex = Math.Clamp(list.SelectedIndex + delta, 0, results.Count - 1);
        list.ScrollIntoView(list.SelectedItem);
    }

    /// Enter opens; Ctrl+Enter shows the file in its folder.
    void OpenResult(Result r, bool showInFolder)
    {
        Hide();
        try
        {
            if (r.IsCalc) Clipboard.SetText(r.Target);
            else if (showInFolder && (File.Exists(r.Target) || Directory.Exists(r.Target)))
                Process.Start("explorer.exe", $"/select,\"{r.Target}\"");
            else
                Process.Start(new ProcessStartInfo(r.Target) { UseShellExecute = true });
        }
        catch { /* target gone or clipboard busy */ }
    }
}
