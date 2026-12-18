using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using Microsoft.Win32;
using Forms = System.Windows.Forms;

namespace Vitral;

sealed class SettingsWindow : Window
{
    static SettingsWindow? open;

    public static void Open()
    {
        if (open == null)
        {
            open = new SettingsWindow();
            open.Closed += (_, _) => open = null;
        }
        open.Show();
        open.Activate();
    }

    SettingsWindow()
    {
        Title = "Vitral — configurações";
        Width = 560;
        SizeToContent = SizeToContent.Height;
        WindowStartupLocation = WindowStartupLocation.CenterScreen;
        ResizeMode = ResizeMode.NoResize;
        Background = new SolidColorBrush(Color.FromRgb(0x1E, 0x1E, 0x24));
        Foreground = Brushes.White;
        FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI");
        FontSize = 13;

        var cfg = App.Config;
        var p = new StackPanel { Margin = new Thickness(22) };

        p.Children.Add(Header("Monitores"));
        p.Children.Add(Note("Se nenhuma barra for marcada, o monitor principal mantém a dele, para estas configurações continuarem acessíveis."));
        var rows = new List<(string Key, CheckBox Bar, CheckBox Dock)>();
        int n = 1;
        foreach (var s in Forms.Screen.AllScreens.OrderByDescending(s => s.Primary))
        {
            var bar = Check("Barra", Settings.Shows(cfg.BarMonitors, s));
            var dock = Check("Dock", Settings.Shows(cfg.DockMonitors, s));
            var row = new DockPanel { Margin = new Thickness(0, 4, 0, 4) };
            row.Children.Add(new TextBlock { Text = $"Monitor {n++}: {s.Bounds.Width}x{s.Bounds.Height}{(s.Primary ? " (principal)" : "")}", Width = 300, VerticalAlignment = VerticalAlignment.Center });
            row.Children.Add(bar);
            row.Children.Add(dock);
            p.Children.Add(row);
            rows.Add((Settings.Key(s), bar, dock));
        }

        p.Children.Add(Header("Geral"));
        var hide = Check("Esconder a barra de tarefas do Windows", cfg.HideTaskbar);
        var startup = Check("Iniciar com o Windows", Startup.Enabled);
        var winKey = Check("Tecla Windows abre a busca do Vitral (Ctrl+Esc abre o Iniciar)", cfg.WinKeyOpensSearch);
        p.Children.Add(hide);
        p.Children.Add(winKey);
        p.Children.Add(startup);
        var accentRow = new DockPanel { Margin = new Thickness(0, 8, 0, 0) };
        accentRow.Children.Add(new TextBlock { Text = "Cor de destaque (#RRGGBB)", Width = 200, VerticalAlignment = VerticalAlignment.Center });
        var accent = new TextBox { Text = cfg.Accent, Width = 110, HorizontalAlignment = HorizontalAlignment.Left };
        accentRow.Children.Add(accent);
        p.Children.Add(accentRow);

        p.Children.Add(Header("Fixados no dock"));
        var pinned = new ListBox { Height = 140 };
        foreach (var x in cfg.Pinned) pinned.Items.Add(x);
        p.Children.Add(pinned);
        var pinButtons = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 6, 0, 0) };
        pinButtons.Children.Add(Btn("Adicionar...", () =>
        {
            var dlg = new OpenFileDialog { Filter = "Programas e atalhos|*.exe;*.lnk", DereferenceLinks = true };
            if (dlg.ShowDialog(this) == true) pinned.Items.Add(dlg.FileName);
        }));
        pinButtons.Children.Add(Btn("Remover", () => { if (pinned.SelectedItem != null) pinned.Items.Remove(pinned.SelectedItem); }));
        pinButtons.Children.Add(Btn("Subir", () => Move(pinned, -1)));
        pinButtons.Children.Add(Btn("Descer", () => Move(pinned, +1)));
        p.Children.Add(pinButtons);

        var actions = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right, Margin = new Thickness(0, 22, 0, 0) };
        actions.Children.Add(Btn("Sair do Vitral", () => App.Current.Shutdown()));
        actions.Children.Add(Btn("Salvar", () =>
        {
            Startup.Set(startup.IsChecked == true);
            App.Current.Save(new Settings
            {
                BarMonitors = rows.Where(r => r.Bar.IsChecked == true).Select(r => r.Key).ToList(),
                DockMonitors = rows.Where(r => r.Dock.IsChecked == true).Select(r => r.Key).ToList(),
                Pinned = pinned.Items.Cast<string>().ToList(),
                Accent = accent.Text.Trim(),
                HideTaskbar = hide.IsChecked == true,
                WinKeyOpensSearch = winKey.IsChecked == true,
            });
            Close();
        }));
        p.Children.Add(actions);

        Content = p;
    }

    static void Move(ListBox list, int delta)
    {
        int i = list.SelectedIndex, j = i + delta;
        if (i < 0 || j < 0 || j >= list.Items.Count) return;
        var item = list.Items[i];
        list.Items.RemoveAt(i);
        list.Items.Insert(j, item);
        list.SelectedIndex = j;
    }

    static TextBlock Header(string t) => new() { Text = t, FontSize = 16, FontWeight = FontWeights.SemiBold, Margin = new Thickness(0, 14, 0, 6) };
    static TextBlock Note(string t) => new() { Text = t, Opacity = 0.65, TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 6) };
    static CheckBox Check(string t, bool on) => new() { Content = t, IsChecked = on, Foreground = Brushes.White, Margin = new Thickness(0, 3, 16, 3), VerticalAlignment = VerticalAlignment.Center };
    static Button Btn(string t, Action click)
    {
        var b = new Button { Content = t, Padding = new Thickness(14, 5, 14, 5), Margin = new Thickness(0, 0, 8, 0) };
        b.Click += (_, _) => click();
        return b;
    }
}

static class Startup
{
    const string Run = @"Software\Microsoft\Windows\CurrentVersion\Run";

    public static bool Enabled => Registry.CurrentUser.OpenSubKey(Run)?.GetValue("Vitral") != null;

    public static void Set(bool on)
    {
        using var key = Registry.CurrentUser.CreateSubKey(Run);
        if (on) key.SetValue("Vitral", $"\"{Environment.ProcessPath}\"");
        else key.DeleteValue("Vitral", false);
    }
}
