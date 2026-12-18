using System.Windows;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Shell;
using Microsoft.Win32;
using Forms = System.Windows.Forms;

namespace DomGlass;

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
        Title = "DomGlass — configurações";
        Width = 560;
        SizeToContent = SizeToContent.Height;
        WindowStartupLocation = WindowStartupLocation.CenterScreen;
        ResizeMode = ResizeMode.NoResize;
        WindowStyle = WindowStyle.None;
        Background = Brushes.Transparent;
        Foreground = Brushes.White;
        FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI");
        FontSize = 13;
        // Glass window with our own title row; the top 44px drags the window.
        WindowChrome.SetWindowChrome(this, new WindowChrome { CaptionHeight = 44, GlassFrameThickness = new Thickness(-1), ResizeBorderThickness = new Thickness(0), UseAeroCaptionButtons = false });
        SourceInitialized += (_, _) =>
        {
            var h = new WindowInteropHelper(this).Handle;
            HwndSource.FromHwnd(h).CompositionTarget.BackgroundColor = Colors.Transparent;
            Native.ApplyGlass(h);
        };

        var cfg = App.Config;
        var p = new StackPanel { Margin = new Thickness(22, 4, 22, 22) };

        var close = new Button { Content = "", ToolTip = "Fechar", Style = (Style)Application.Current.Resources["Glass"], HorizontalAlignment = HorizontalAlignment.Right };
        close.Click += (_, _) => Close();
        WindowChrome.SetIsHitTestVisibleInChrome(close, true);
        var titleRow = new Grid { Height = 44, Margin = new Thickness(-10, 0, -14, 0) };
        titleRow.Children.Add(new TextBlock { Text = "DomGlass", FontSize = 15, FontWeight = FontWeights.SemiBold, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(10, 0, 0, 0) });
        titleRow.Children.Add(close);
        p.Children.Add(titleRow);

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
        var winKey = Check("Tecla Windows abre a busca do DomGlass (Ctrl+Esc abre o Iniciar)", cfg.WinKeyOpensSearch);
        p.Children.Add(hide);
        p.Children.Add(winKey);
        p.Children.Add(startup);
        var accentRow = new DockPanel { Margin = new Thickness(0, 8, 0, 0) };
        accentRow.Children.Add(new TextBlock { Text = "Cor de destaque (#RRGGBB)", Width = 200, VerticalAlignment = VerticalAlignment.Center });
        var accent = new TextBox
        {
            Text = cfg.Accent, Width = 110, HorizontalAlignment = HorizontalAlignment.Left, Padding = new Thickness(6, 3, 6, 3),
            Background = Fill, BorderBrush = Rim, Foreground = Brushes.White, CaretBrush = Brushes.White,
        };
        accentRow.Children.Add(accent);
        p.Children.Add(accentRow);

        var glassRow = new DockPanel { Margin = new Thickness(0, 10, 0, 0) };
        var glassLabel = new TextBlock { Width = 200, VerticalAlignment = VerticalAlignment.Center };
        var glass = new Slider { Minimum = 0, Maximum = 90, Value = cfg.GlassOpacity, IsSnapToTickEnabled = true, TickFrequency = 5, VerticalAlignment = VerticalAlignment.Center };
        void Label() => glassLabel.Text = $"Escurecer o vidro: {glass.Value:0}%";
        glass.ValueChanged += (_, _) => Label();
        Label();
        glassRow.Children.Add(glassLabel);
        glassRow.Children.Add(glass);
        p.Children.Add(glassRow);

        p.Children.Add(Header("Fixados no dock"));
        var pinned = new ListBox
        {
            Height = 140, Background = Fill, BorderBrush = Rim, Foreground = Brushes.White,
            ItemContainerStyle = (Style)Application.Current.Resources["ResultItem"],
        };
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
        actions.Children.Add(Btn("Sair do DomGlass", () => App.Current.Shutdown()));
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
                GlassOpacity = (int)glass.Value,
                SearchLayouts = App.Config.SearchLayouts,
                DockOrder = App.Config.DockOrder,
                TrayOrder = App.Config.TrayOrder,
                TrayHidden = App.Config.TrayHidden,
            });
            Close();
        }));
        p.Children.Add(actions);

        Content = ShellWindow.Surface(p);
    }

    static readonly Brush Fill = new SolidColorBrush(Color.FromArgb(0x1A, 0xFF, 0xFF, 0xFF));
    static readonly Brush Rim = new SolidColorBrush(Color.FromArgb(0x40, 0xFF, 0xFF, 0xFF));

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
        var b = new Button
        {
            Content = t, Padding = new Thickness(14, 6, 14, 6), Margin = new Thickness(0, 0, 8, 0),
            Style = (Style)Application.Current.Resources["Glass"], FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI"),
            FontSize = 13, Background = Fill,
        };
        b.Click += (_, _) => click();
        return b;
    }
}

/// Start with Windows. The Run key is always written: it needs no admin, so it cannot fail, and it is the guarantee.
/// On top of it, a Task Scheduler logon task (one UAC prompt) starts DomGlass as the user logs on, before Explorer
/// works through the Run key (Steam, Discord...). Both firing is fine: the single-instance mutex drops the second.
/// Every change is written to inicio.log, so a startup that did not happen can be traced to what was registered.
static class Startup
{
    const string Run = @"Software\Microsoft\Windows\CurrentVersion\Run", Task = "DomGlass";

    static bool HasRunKey => Registry.CurrentUser.OpenSubKey(Run)?.GetValue("DomGlass") is string v && v.Contains(Environment.ProcessPath!, StringComparison.OrdinalIgnoreCase);
    static bool HasTask => Schtasks(false, "/query", "/tn", Task) == 0;
    public static bool Enabled => HasRunKey || HasTask;

    /// withTask: also create the logon task (asks UAC). `--startup on` from the command line skips it: no prompt.
    public static void Set(bool on, bool withTask = true)
    {
        using (var key = Registry.CurrentUser.CreateSubKey(Run))
        {
            if (on) key.SetValue("DomGlass", $"\"{Environment.ProcessPath}\"");
            else key.DeleteValue("DomGlass", false);
        }
        bool task = HasTask;
        if (on && !task && withTask) task = CreateTask();
        if (!on && task) task = Schtasks(true, "/delete", "/tn", Task, "/f") != 0;
        App.Log($"iniciar com o Windows: {(on ? "ligado" : "desligado")}; chave Run {(HasRunKey ? "gravada" : "ausente")}, tarefa de logon {(task ? "criada" : "ausente")}");
    }

    static void RemoveRunKey() { using var key = Registry.CurrentUser.CreateSubKey(Run); key.DeleteValue("DomGlass", false); }

    /// Logon trigger for this user only, no delay, priority 4 (the default 7 is below normal and would start late),
    /// runs as the user without elevation, never killed for running long or on battery.
    static bool CreateTask()
    {
        string user = System.Security.SecurityElement.Escape(System.Security.Principal.WindowsIdentity.GetCurrent().Name);
        string xml = $"""
            <?xml version="1.0" encoding="UTF-16"?>
            <Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
              <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
              <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
              <Settings>
                <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
                <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
                <ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority>
              </Settings>
              <Actions Context="Author"><Exec><Command>{System.Security.SecurityElement.Escape(Environment.ProcessPath)}</Command></Exec></Actions>
            </Task>
            """;
        var file = System.IO.Path.Combine(System.IO.Path.GetTempPath(), "DomGlass-task.xml");
        System.IO.File.WriteAllText(file, xml, System.Text.Encoding.Unicode);
        try { return Schtasks(true, "/create", "/tn", Task, "/xml", file, "/f") == 0 && HasTask; }
        finally { try { System.IO.File.Delete(file); } catch { } }
    }

    /// elevated: through UAC (needed to create or delete a logon task). Returns the exit code, -1 if declined or failed.
    static int Schtasks(bool elevated, params string[] args)
    {
        try
        {
            var psi = new System.Diagnostics.ProcessStartInfo("schtasks.exe")
            {
                UseShellExecute = elevated, Verb = elevated ? "runas" : "", CreateNoWindow = true,
                WindowStyle = System.Diagnostics.ProcessWindowStyle.Hidden,
                Arguments = string.Join(" ", args.Select(a => a.Contains(' ') ? $"\"{a}\"" : a)),
            };
            using var p = System.Diagnostics.Process.Start(psi)!;
            p.WaitForExit(15000);
            return p.HasExited ? p.ExitCode : -1;
        }
        catch { return -1; } // UAC declined
    }
}
