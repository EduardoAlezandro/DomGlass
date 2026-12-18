using System.Windows;
using System.Windows.Markup;
using System.Windows.Threading;
using Microsoft.Win32;
using Forms = System.Windows.Forms;

namespace DomGlass;

sealed class App : Application
{
    [STAThread]
    static int Main(string[] args)
    {
        if (args.Contains("--selftest")) return SelfTest();
        // `DomGlass.exe --indexbench <consulta>`: scans the real drives and reports size and speed of the file index.
        int bench = Array.IndexOf(args, "--indexbench");
        if (bench >= 0) return IndexBench(string.Join(' ', args.Skip(bench + 1)));
        using var exitSignal = new EventWaitHandle(false, EventResetMode.AutoReset, "DomGlass.Exit");
        if (args.Contains("--exit")) { exitSignal.Set(); return 0; }
        // `DomGlass.exe --startup on|off`: start with Windows from the command line (Run key only, no UAC prompt).
        int st = Array.IndexOf(args, "--startup");
        if (st >= 0 && st + 1 < args.Length) { DomGlass.Startup.Set(args[st + 1] == "on", withTask: false); return DomGlass.Startup.Enabled == (args[st + 1] == "on") ? 0 : 1; }
        // `DomGlass.exe --open search|launchpad|control|notifications|tray|previews` opens a panel in the running instance (tests without touching mouse/keyboard).
        int open = Array.IndexOf(args, "--open");
        if (open >= 0 && open + 1 < args.Length && Panels.ContainsKey(args[open + 1]))
        {
            if (EventWaitHandle.TryOpenExisting("DomGlass.Open." + args[open + 1], out var ev)) ev.Set();
            return 0;
        }
        using var single = new Mutex(true, "DomGlass.SingleInstance", out bool first);
        if (!first) return 0;
        var app = new App();
        // `DomGlass.exe --exit` closes the running instance cleanly (taskbar restored).
        new Thread(() => { exitSignal.WaitOne(); app.Dispatcher.Invoke(app.Shutdown); }) { IsBackground = true }.Start();
        foreach (var (name, toggle) in Panels)
        {
            var ev = new EventWaitHandle(false, EventResetMode.AutoReset, "DomGlass.Open." + name);
            new Thread(() => { while (ev.WaitOne()) app.Dispatcher.BeginInvoke(toggle); }) { IsBackground = true }.Start();
        }
        return app.Run();
    }

    static readonly Dictionary<string, Action> Panels = new()
    {
        ["search"] = Launcher.Toggle, ["launchpad"] = Launchpad.Toggle, ["control"] = ControlCenter.Toggle,
        ["notifications"] = NotificationCenter.Toggle, ["tray"] = TrayFlyout.Toggle, ["previews"] = Dock.Peek, ["menu"] = Dock.ShowMenu,
    };

    public static Settings Config { get; private set; } = Settings.Load();
    public static new App Current => (App)Application.Current;

    readonly List<Window> shells = new();
    readonly DispatcherTimer rehide = new() { Interval = TimeSpan.FromSeconds(2) };

    protected override void OnStartup(StartupEventArgs e)
    {
        ShutdownMode = ShutdownMode.OnExplicitShutdown;
        // WPF caps animations at 60 fps unless told otherwise; let them run at the monitor's refresh (120/144 Hz).
        System.Windows.Media.Animation.Timeline.DesiredFrameRateProperty.OverrideMetadata(typeof(System.Windows.Media.Animation.Timeline), new FrameworkPropertyMetadata { DefaultValue = Display.MaxRefreshRate() });
        Resources.MergedDictionaries.Add((ResourceDictionary)XamlReader.Parse(Theme));
        // Never leave the user without a taskbar, even on a crash.
        AppDomain.CurrentDomain.UnhandledException += (_, _) => Taskbar.Restore();
        AppDomain.CurrentDomain.ProcessExit += (_, _) => Taskbar.Restore();
        // ponytail: explorer re-shows its taskbar on some events (Win key, explorer restart); re-hiding on a 2s timer covers it.
        rehide.Tick += (_, _) => Taskbar.Hide();
        SystemEvents.DisplaySettingsChanged += (_, _) => Dispatcher.BeginInvoke(new Action(Rebuild));
        Rebuild();
        FileIndex.Start();
        AppIndex.Refresh();
        Launcher.Warm();
        ControlCenter.Warm();
        NotificationCenter.Warm();
        Tray.Start();
        WinKey.Start(() => Dispatcher.BeginInvoke(new Action(Launcher.Toggle)));
        StartupLog();
    }

    /// %LOCALAPPDATA%\DomGlass\inicio.log: when the process started (seconds since boot, login screen included),
    /// how long until the bar and dock were on screen, and private RAM at 1 and 5 minutes.
    /// The first minute runs at above-normal priority so the shell wins the CPU over the other apps starting at logon.
    /// One timestamped line in %LOCALAPPDATA%\DomGlass\inicio.log (startup time, RAM, start-with-Windows changes).
    public static void Log(string text)
    {
        var file = System.IO.Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "DomGlass", "inicio.log");
        try { System.IO.Directory.CreateDirectory(System.IO.Path.GetDirectoryName(file)!); System.IO.File.AppendAllText(file, $"{DateTime.Now:yyyy-MM-dd HH:mm:ss} {text}{Environment.NewLine}"); }
        catch { /* the log is diagnostics only */ }
    }

    void StartupLog()
    {
        var me = System.Diagnostics.Process.GetCurrentProcess();
        var started = me.StartTime;
        double bootS = (Environment.TickCount64 - (DateTime.Now - started).TotalMilliseconds) / 1000;
        try { me.PriorityClass = System.Diagnostics.ProcessPriorityClass.AboveNormal; } catch { }
        Dispatcher.BeginInvoke(DispatcherPriority.ApplicationIdle, () =>
            Log($"iniciou {bootS:0.0} s depois do boot; barra e dock prontos em {(DateTime.Now - started).TotalMilliseconds:0} ms"));
        foreach (var min in new[] { 1, 5 })
        {
            var t = new DispatcherTimer { Interval = started.AddMinutes(min) - DateTime.Now };
            t.Tick += (_, _) =>
            {
                t.Stop();
                if (min == 1) try { me.PriorityClass = System.Diagnostics.ProcessPriorityClass.Normal; } catch { }
                me.Refresh();
                Log($"RAM aos {min} min: {me.PrivateMemorySize64 / 1048576} MB privados, {me.WorkingSet64 / 1048576} MB working set");
            };
            t.Start();
        }
    }

    public void Rebuild()
    {
        foreach (var w in shells) w.Close();
        shells.Clear();
        var screens = Forms.Screen.AllScreens;
        bool anyBar = screens.Any(s => Settings.Shows(Config.BarMonitors, s));
        foreach (var s in screens)
        {
            if (Settings.Shows(Config.BarMonitors, s) || (!anyBar && s.Primary)) shells.Add(new TopBar(s));
            if (Settings.Shows(Config.DockMonitors, s)) shells.Add(new Dock(s));
        }
        foreach (var w in shells) w.Show();

        if (Config.HideTaskbar) { Taskbar.Hide(); rehide.Start(); }
        else { rehide.Stop(); Taskbar.Restore(); }
    }

    public void Save(Settings s)
    {
        Config = s;
        s.Save();
        Rebuild();
    }

    protected override void OnExit(ExitEventArgs e)
    {
        Tray.Stop();
        foreach (var w in shells) w.Close();
        Taskbar.Restore();
    }

    const string Theme = """
        <ResourceDictionary xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
                            xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml">
          <Style x:Key="Glass" TargetType="Button">
            <Setter Property="Foreground" Value="White"/>
            <Setter Property="Background" Value="Transparent"/>
            <Setter Property="FontFamily" Value="Segoe Fluent Icons, Segoe MDL2 Assets, Segoe UI"/>
            <Setter Property="FontSize" Value="14"/>
            <Setter Property="Padding" Value="9,5"/>
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="Focusable" Value="False"/>
            <Setter Property="Template">
              <Setter.Value>
                <!-- Interactive glass: hover light fades in, press springs the button down a touch. -->
                <ControlTemplate TargetType="Button">
                  <Grid RenderTransformOrigin="0.5,0.5">
                    <Grid.RenderTransform><ScaleTransform x:Name="s"/></Grid.RenderTransform>
                    <Border Background="{TemplateBinding Background}" CornerRadius="10"/>
                    <Border x:Name="h" Background="#24FFFFFF" CornerRadius="10" Opacity="0"/>
                    <ContentPresenter Margin="{TemplateBinding Padding}" HorizontalAlignment="{TemplateBinding HorizontalContentAlignment}" VerticalAlignment="Center"/>
                  </Grid>
                  <ControlTemplate.Triggers>
                    <Trigger Property="IsMouseOver" Value="True">
                      <Trigger.EnterActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="h" Storyboard.TargetProperty="Opacity" To="1" Duration="0:0:0.15"/></Storyboard></BeginStoryboard></Trigger.EnterActions>
                      <Trigger.ExitActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="h" Storyboard.TargetProperty="Opacity" To="0" Duration="0:0:0.3"/></Storyboard></BeginStoryboard></Trigger.ExitActions>
                    </Trigger>
                    <Trigger Property="IsPressed" Value="True">
                      <Trigger.EnterActions><BeginStoryboard><Storyboard>
                        <DoubleAnimation Storyboard.TargetName="s" Storyboard.TargetProperty="ScaleX" To="0.93" Duration="0:0:0.08"/>
                        <DoubleAnimation Storyboard.TargetName="s" Storyboard.TargetProperty="ScaleY" To="0.93" Duration="0:0:0.08"/>
                      </Storyboard></BeginStoryboard></Trigger.EnterActions>
                      <Trigger.ExitActions><BeginStoryboard><Storyboard>
                        <DoubleAnimation Storyboard.TargetName="s" Storyboard.TargetProperty="ScaleX" To="1" Duration="0:0:0.35"><DoubleAnimation.EasingFunction><BackEase EasingMode="EaseOut" Amplitude="0.6"/></DoubleAnimation.EasingFunction></DoubleAnimation>
                        <DoubleAnimation Storyboard.TargetName="s" Storyboard.TargetProperty="ScaleY" To="1" Duration="0:0:0.35"><DoubleAnimation.EasingFunction><BackEase EasingMode="EaseOut" Amplitude="0.6"/></DoubleAnimation.EasingFunction></DoubleAnimation>
                      </Storyboard></BeginStoryboard></Trigger.ExitActions>
                    </Trigger>
                  </ControlTemplate.Triggers>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
          <!-- Dock icon: grows from the bottom on hover, like a magnifying dock. -->
          <Style x:Key="DockItem" TargetType="Button">
            <Setter Property="Cursor" Value="Hand"/>
            <Setter Property="Focusable" Value="False"/>
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="Button">
                  <Grid Background="Transparent" RenderTransformOrigin="0.5,1">
                    <Grid.RenderTransform><ScaleTransform x:Name="s"/></Grid.RenderTransform>
                    <ContentPresenter Margin="{TemplateBinding Padding}"/>
                  </Grid>
                  <ControlTemplate.Triggers>
                    <Trigger Property="IsMouseOver" Value="True">
                      <Trigger.EnterActions><BeginStoryboard><Storyboard>
                        <DoubleAnimation Storyboard.TargetName="s" Storyboard.TargetProperty="ScaleX" To="1.18" Duration="0:0:0.22"><DoubleAnimation.EasingFunction><BackEase EasingMode="EaseOut" Amplitude="0.5"/></DoubleAnimation.EasingFunction></DoubleAnimation>
                        <DoubleAnimation Storyboard.TargetName="s" Storyboard.TargetProperty="ScaleY" To="1.18" Duration="0:0:0.22"><DoubleAnimation.EasingFunction><BackEase EasingMode="EaseOut" Amplitude="0.5"/></DoubleAnimation.EasingFunction></DoubleAnimation>
                      </Storyboard></BeginStoryboard></Trigger.EnterActions>
                      <Trigger.ExitActions><BeginStoryboard><Storyboard>
                        <DoubleAnimation Storyboard.TargetName="s" Storyboard.TargetProperty="ScaleX" To="1" Duration="0:0:0.25"/>
                        <DoubleAnimation Storyboard.TargetName="s" Storyboard.TargetProperty="ScaleY" To="1" Duration="0:0:0.25"/>
                      </Storyboard></BeginStoryboard></Trigger.ExitActions>
                    </Trigger>
                    <Trigger Property="IsPressed" Value="True">
                      <Setter Property="Opacity" Value="0.7"/>
                    </Trigger>
                  </ControlTemplate.Triggers>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
          <!-- Menus and tooltips: smoky translucent panels with the same bright rim as the glass. -->
          <Style TargetType="ContextMenu"><Setter Property="FontFamily" Value="Segoe UI Variable Text, Segoe UI"/><Setter Property="FontSize" Value="13"/>
            <Setter Property="Foreground" Value="White"/>
            <Setter Property="HasDropShadow" Value="False"/>
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="ContextMenu">
                  <Border Background="#E61A1A22" BorderBrush="#40FFFFFF" BorderThickness="1" CornerRadius="10" Padding="4">
                    <ItemsPresenter/>
                  </Border>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
          <Style TargetType="MenuItem">
            <Setter Property="Foreground" Value="White"/>
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="MenuItem">
                  <Border x:Name="b" CornerRadius="6" Padding="12,6" Background="Transparent">
                    <ContentPresenter ContentSource="Header" RecognizesAccessKey="True"/>
                  </Border>
                  <ControlTemplate.Triggers>
                    <Trigger Property="IsHighlighted" Value="True"><Setter TargetName="b" Property="Background" Value="#26FFFFFF"/></Trigger>
                  </ControlTemplate.Triggers>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
          <Style TargetType="ToolTip"><Setter Property="FontFamily" Value="Segoe UI Variable Text, Segoe UI"/>
            <Setter Property="Foreground" Value="White"/>
            <Setter Property="HasDropShadow" Value="False"/>
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="ToolTip">
                  <Border Background="#E61A1A22" BorderBrush="#40FFFFFF" BorderThickness="1" CornerRadius="6" Padding="9,5">
                    <ContentPresenter/>
                  </Border>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
          <!-- Slider: thin frosted track, white fill, white knob. -->
          <Style x:Key="SliderPart" TargetType="RepeatButton">
            <Setter Property="Focusable" Value="False"/>
            <Setter Property="IsTabStop" Value="False"/>
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="RepeatButton">
                  <Border Height="8" CornerRadius="4" Background="{TemplateBinding Background}"/>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
          <Style TargetType="Slider">
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="Slider">
                  <Grid Height="28">
                    <Border Height="8" CornerRadius="4" Background="#2EFFFFFF" VerticalAlignment="Center"/>
                    <Track x:Name="PART_Track">
                      <Track.DecreaseRepeatButton><RepeatButton Command="Slider.DecreaseLarge" Style="{StaticResource SliderPart}" Background="#E6FFFFFF"/></Track.DecreaseRepeatButton>
                      <Track.IncreaseRepeatButton><RepeatButton Command="Slider.IncreaseLarge" Style="{StaticResource SliderPart}" Background="Transparent"/></Track.IncreaseRepeatButton>
                      <Track.Thumb>
                        <Thumb>
                          <Thumb.Template>
                            <ControlTemplate TargetType="Thumb"><Ellipse Width="20" Height="20" Fill="White"><Ellipse.Effect><DropShadowEffect BlurRadius="8" ShadowDepth="1" Opacity="0.35"/></Ellipse.Effect></Ellipse></ControlTemplate>
                          </Thumb.Template>
                        </Thumb>
                      </Track.Thumb>
                    </Track>
                  </Grid>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
          <DataTemplate x:Key="ResultTemplate">
            <Grid x:Name="row" Margin="2,1">
              <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition/></Grid.ColumnDefinitions>
              <Image x:Name="icon" Source="{Binding Icon}" Width="32" Height="32" Margin="0,0,14,0"/>
              <StackPanel Grid.Column="1" VerticalAlignment="Center">
                <TextBlock x:Name="title" Text="{Binding Title}" FontSize="14.5" Foreground="White" TextTrimming="CharacterEllipsis"/>
                <TextBlock x:Name="sub" Text="{Binding Subtitle}" FontSize="11.5" Foreground="#8CFFFFFF" TextTrimming="CharacterEllipsis"/>
              </StackPanel>
            </Grid>
            <DataTemplate.Triggers>
              <DataTrigger Binding="{Binding IsTop}" Value="True">
                <Setter TargetName="icon" Property="Width" Value="44"/>
                <Setter TargetName="icon" Property="Height" Value="44"/>
                <Setter TargetName="title" Property="FontSize" Value="18"/>
                <Setter TargetName="title" Property="FontWeight" Value="SemiBold"/>
                <Setter TargetName="row" Property="Margin" Value="2,4"/>
              </DataTrigger>
              <DataTrigger Binding="{Binding IsCalc}" Value="True">
                <Setter TargetName="icon" Property="Visibility" Value="Collapsed"/>
                <Setter TargetName="title" Property="FontSize" Value="28"/>
                <Setter TargetName="title" Property="FontWeight" Value="Light"/>
              </DataTrigger>
              <DataTrigger Binding="{Binding IsHeader}" Value="True">
                <Setter TargetName="icon" Property="Visibility" Value="Collapsed"/>
                <Setter TargetName="sub" Property="Visibility" Value="Collapsed"/>
                <Setter TargetName="title" Property="FontSize" Value="11.5"/>
                <Setter TargetName="title" Property="FontWeight" Value="SemiBold"/>
                <Setter TargetName="title" Property="Foreground" Value="#73FFFFFF"/>
                <Setter TargetName="row" Property="Margin" Value="2,10,2,0"/>
              </DataTrigger>
            </DataTemplate.Triggers>
          </DataTemplate>
          <Style x:Key="ResultItem" TargetType="ListBoxItem">
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="ListBoxItem">
                  <Grid>
                    <Border x:Name="sel" CornerRadius="10" Background="#0BFFFFFF" BorderBrush="#59FFFFFF" BorderThickness="1" Opacity="0"/>
                    <Border x:Name="hov" CornerRadius="12" Background="#12FFFFFF" Opacity="0"/>
                    <ContentPresenter Margin="12,7,30,7"/>
                    <TextBlock x:Name="chev" Text="&#xE76C;" FontFamily="Segoe Fluent Icons, Segoe MDL2 Assets" FontSize="11" Foreground="#99FFFFFF" HorizontalAlignment="Right" VerticalAlignment="Center" Margin="0,0,12,0" Opacity="0"/>
                  </Grid>
                  <ControlTemplate.Triggers>
                    <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="hov" Property="Opacity" Value="1"/></Trigger>
                    <Trigger Property="IsSelected" Value="True">
                      <Setter TargetName="chev" Property="Opacity" Value="1"/>
                      <Trigger.EnterActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="sel" Storyboard.TargetProperty="Opacity" To="1" Duration="0:0:0.12"/></Storyboard></BeginStoryboard></Trigger.EnterActions>
                      <Trigger.ExitActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="sel" Storyboard.TargetProperty="Opacity" To="0" Duration="0:0:0.2"/></Storyboard></BeginStoryboard></Trigger.ExitActions>
                    </Trigger>
                  </ControlTemplate.Triggers>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
            <Style.Triggers>
              <DataTrigger Binding="{Binding IsHeader}" Value="True">
                <Setter Property="IsHitTestVisible" Value="False"/>
                <Setter Property="Focusable" Value="False"/>
              </DataTrigger>
            </Style.Triggers>
          </Style>
          <!-- Scrollbar: thin, rounded, only a faint thumb. -->
          <Style TargetType="ScrollBar">
            <Setter Property="Width" Value="6"/>
            <Setter Property="MinWidth" Value="6"/>
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="ScrollBar">
                  <Track x:Name="PART_Track" IsDirectionReversed="True">
                    <Track.Thumb>
                      <Thumb>
                        <Thumb.Template><ControlTemplate TargetType="Thumb"><Border CornerRadius="3" Background="#40FFFFFF"/></ControlTemplate></Thumb.Template>
                      </Thumb>
                    </Track.Thumb>
                  </Track>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
        </ResourceDictionary>
        """;

    /// Search actions: what each kind of result offers and which keys reach them.
    static bool SearchActionsOk()
    {
        static string L(List<Launcher.Act> a) => string.Join(",", a);
        var app = new Result { Target = @"shell:AppsFolder\{6D809377-6AF0-444B-8957-A3773F02200E}\Brave\brave.exe" };
        var store = new Result { Target = @"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App" };
        var calc = new Result { Target = "42", IsCalc = true };
        var doc = new Result { Target = @"D:
otas.txt" };
        var exe = new Result { Target = @"D:\setup.EXE" };
        var ok = L(Launcher.ActionsFor(app, @"C:\Program Files\Brave\brave.exe")) == "Open,Admin,Location"
              && L(Launcher.ActionsFor(store, null)) == "Open"
              && L(Launcher.ActionsFor(calc, null)) == "CopyValue"
              && L(Launcher.ActionsFor(doc, doc.Target)) == "Open,Location,CopyPath"
              && L(Launcher.ActionsFor(exe, exe.Target)) == "Open,Admin,Location,CopyPath"
              && L(Launcher.ActionsFor(Result.Header("x"), null)) == ""
              && Launcher.KeyAction(System.Windows.Input.Key.Enter, System.Windows.Input.ModifierKeys.None) == Launcher.Act.Open
              && Launcher.KeyAction(System.Windows.Input.Key.Enter, System.Windows.Input.ModifierKeys.Control | System.Windows.Input.ModifierKeys.Shift) == Launcher.Act.Admin
              && Launcher.KeyAction(System.Windows.Input.Key.Enter, System.Windows.Input.ModifierKeys.Control) == Launcher.Act.Location
              && Launcher.KeyAction(System.Windows.Input.Key.E, System.Windows.Input.ModifierKeys.Control | System.Windows.Input.ModifierKeys.Shift) == Launcher.Act.Location
              && Launcher.KeyAction(System.Windows.Input.Key.C, System.Windows.Input.ModifierKeys.Control | System.Windows.Input.ModifierKeys.Shift) == Launcher.Act.CopyPath
              && Launcher.KeyAction(System.Windows.Input.Key.C, System.Windows.Input.ModifierKeys.Control) == null
              && Launcher.KeyAction(System.Windows.Input.Key.E, System.Windows.Input.ModifierKeys.None) == null;
        if (!ok) Console.Error.WriteLine("search actions: FAIL");
        return ok;
    }

    /// `DomGlass.exe --selftest`: checks the pure logic (dock grouping, monitor choice). Exit code 0 = ok.
    static int SelfTest()
    {
        var g = Dock.Groups(new[] { @"C:\a.exe", @"C:\b.exe" }, new[] { @"c:\B.EXE", @"C:\c.exe", @"C:\c.exe", @"C:\d.exe" });
        bool ok = g.Select(x => x.Exe).SequenceEqual(new[] { @"C:\a.exe", @"C:\b.exe", @"C:\c.exe", @"C:\d.exe" })
               && g.Select(x => x.Pinned).SequenceEqual(new[] { true, true, false, false })
               // Saved order wins; apps not in it keep their place after; case-insensitive.
               && Dock.Groups(new[] { "a.exe" }, new[] { "c.exe", "d.exe", "e.exe" }, new[] { "D.exe", "a.exe" })
                      .Select(x => x.Exe).SequenceEqual(new[] { "d.exe", "a.exe", "c.exe", "e.exe" })
               // Shared saved-order sort (tray icons): listed first in that order, others keep their relative place.
               && Settings.SortBy(new[] { "b", "x", "a", "y" }, k => k, new[] { "A", "b" }).SequenceEqual(new[] { "a", "b", "x", "y" })
               // Focus order of the running list doesn't move icons that are already placed.
               && Dock.Groups(Array.Empty<string>(), new[] { "y.exe", "x.exe" }, new[] { "x.exe", "y.exe" })
                      .Select(x => x.Exe).SequenceEqual(new[] { "x.exe", "y.exe" })
               && Settings.Shows(null, "k", primary: true) && !Settings.Shows(null, "k", primary: false)
               && Settings.Shows(new() { "k" }, "k", primary: false) && !Settings.Shows(new(), "k", primary: true)
               && AppIndex.Rank(new[] { ("Microsoft Edge", "e"), ("Visual Studio Code", "v"), ("Code Helper", "h") }, "code")
                      .Select(a => a.Id).SequenceEqual(new[] { "h", "v" })
               && AppIndex.Rank(new[] { ("Visual Studio Code", "v") }, "vsc").Count == 1
               && Calc.TryEval("12*3+4", out var c1) && c1 == "40"
               && Calc.TryEval("7/2", out var c2) && c2 == "3,5"
               && Calc.TryEval("1,5 * 2", out var c3) && c3 == "3"
               && !Calc.TryEval("2026", out _) && !Calc.TryEval("abc", out _)
               && SearchActionsOk()
               && Previews.Fit(1920, 1080, 216, 136) == (216, 121) && Previews.Fit(800, 1600, 216, 136) == (68, 136)
               && Previews.Fit(100, 50, 216, 136) == (100, 50) && Previews.Fit(0, 0, 216, 136) == (0, 0)
               && System.Text.Json.JsonSerializer.Serialize(new Settings()).Contains("GlassOpacity") // Salvar não pode lançar
               // Tray slots survive tooltip and icon-id changes (Task Manager: new id each second, "CPU 73%").
               && Tray.KeyOf(default, "C:/W/Taskmgr.exe", "CPU 73%") == "C:/W/Taskmgr.exe"
               && Tray.KeyOf(new Guid("7820ae82-23e3-4229-82c1-e41cb67d5b9c"), "C:/a.exe", "x") == "7820ae82-23e3-4229-82c1-e41cb67d5b9c"
               && Tray.Migrate(new[] { "7820ae82-23e3-4229-82c1-e41cb67d5b9c", "C:/W/Taskmgr.exe:4294967295:Gerenciador", "C:/W/TASKMGR.exe:0:CPU 21%\r\nDisco 1%", "C:/b.exe:504:You are safe", "C:/b.exe" })
                      .SequenceEqual(new[] { "7820ae82-23e3-4229-82c1-e41cb67d5b9c", "C:/W/Taskmgr.exe", "C:/b.exe" })
               // Task Manager pattern: older hidden icons of the same window go; a lone hidden icon or another window's stays.
               && Tray.Dead(new[] { ((IntPtr)1, true), ((IntPtr)2, true), ((IntPtr)1, true), ((IntPtr)1, false), ((IntPtr)3, false) }).SequenceEqual(new[] { 0, 2 })
               && Tray.Dead(new[] { ((IntPtr)1, true) }).Count == 0
               && FileIndexTest();
        return ok ? 0 : 1;
    }

    /// File index on a fake drive: all words, accents/case, newest first, folders, delete, rename, watcher upserts.
    static bool FileIndexTest()
    {
        static DateTime D(int y, int m = 1) => new(y, m, 1, 0, 0, 0, DateTimeKind.Utc);
        var ix = new FileIndex();
        int c = ix.Add(-1, "C:", true, D(2020));
        int docs = ix.Add(c, "Documentos", true, D(2020));
        ix.Add(docs, "Relatório Final.docx", false, D(2024));
        ix.Add(docs, "relatorio final v2.docx", false, D(2025));
        ix.Add(docs, "Final do ano.txt", false, D(2026));
        int sub = ix.Add(docs, "Relatórios", true, D(2023));
        ix.Add(sub, "日本 relatorio.pdf", false, D(2022));
        ix.Trim();
        List<string> F(string q, int max = 10) => ix.Find(q, max).Select(r => r.Path).ToList();
        bool ok = F("RELATÓRIO final").SequenceEqual(new[] { @"C:\Documentos\relatorio final v2.docx", @"C:\Documentos\Relatório Final.docx" })
               && F("relat").SequenceEqual(new[] { @"C:\Documentos\relatorio final v2.docx", @"C:\Documentos\Relatório Final.docx",
                      @"C:\Documentos\Relatórios", @"C:\Documentos\Relatórios\日本 relatorio.pdf" })
               && ix.Find("relatorios", 10).Single().Dir
               && F("日本").Count == 1 && F("final", 1).Single() == @"C:\Documentos\Final do ano.txt"
               && F("final xyz").Count == 0 && F("   ").Count == 0;
        ix.Remove(@"C:\Documentos\Relatórios");
        ok &= F("pdf").Count == 0 && F("relat").Count == 2;
        ok &= ix.Rename(@"C:\Documentos\Final do ano.txt", @"C:\Documentos\Balanço.txt") && F("balanco").Count == 1 && F("ano").Count == 0;
        ok &= ix.Upsert(@"C:\Documentos\novo.txt", false, D(2026, 6)) >= 0 && ix.Upsert(@"C:\Documentos\NOVO.txt", false, D(2026, 7)) < 0
              && F("o").First() == @"C:\Documentos\novo.txt"
              && ix.Upsert(@"C:\Documentos\node_modules", true, D(2026)) < 0 && ix.Upsert(@"C:\Windows", true, D(2026)) < 0
              && ix.Upsert(@"C:\NaoIndexada\x.txt", false, D(2026)) < 0
              && ix.Upsert(@"C:\Documentos\.gradle", true, D(2026)) < 0 && ix.Upsert(@"C:\Documentos\.env", false, D(2020)) >= 0;
        return ok;
    }

    [System.Runtime.InteropServices.DllImport("kernel32.dll")] static extern bool AttachConsole(int pid);

    /// `--indexbench <consulta>`: real scan of the fixed drives; numbers go to the console and to %TEMP%\DomGlass-indexbench.txt.
    static int IndexBench(string q)
    {
        GC.Collect();
        long before = GC.GetTotalMemory(true);
        var sw = System.Diagnostics.Stopwatch.StartNew();
        var ix = FileIndex.Scan();
        var scan = sw.Elapsed;
        long after = GC.GetTotalMemory(true);
        var r = ix.Find(q, 10); // warm-up
        sw.Restart();
        for (int i = 0; i < 20; i++) r = ix.Find(q, 10);
        double query = sw.Elapsed.TotalMilliseconds / 20;
        var idx = System.IO.Path.Combine(System.IO.Path.GetTempPath(), "DomGlass-indexbench.idx");
        sw.Restart();
        ix.Save(idx);
        var save = sw.Elapsed;
        sw.Restart();
        var loaded = FileIndex.Load(idx);
        var load = sw.Elapsed;
        long disk = new System.IO.FileInfo(idx).Length;
        System.IO.File.Delete(idx);
        var lines = new List<string>
        {
            $"entradas:  {ix.Count:N0}",
            $"varredura: {scan.TotalSeconds:F1} s",
            $"RAM:       {(after - before) / 1048576.0:F1} MB",
            $"disco:     {disk / 1048576.0:F1} MB (salvar {save.TotalMilliseconds:F0} ms, carregar {load.TotalMilliseconds:F0} ms, {loaded?.Count:N0} entradas)",
            $"consulta:  \"{q}\" {query:F2} ms (média de 20)",
        };
        lines.AddRange(r.Select(x => (x.Dir ? "  [pasta] " : "          ") + x.Path));

        // Watcher: create, rename and delete a real file in Documents; time until the index reflects each change.
        FileIndex.Serve(ix);
        var docs = Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments);
        var tag = "domglassbench" + Environment.ProcessId;
        string a = System.IO.Path.Combine(docs, tag + "a.txt"), b = System.IO.Path.Combine(docs, tag + "b.txt");
        string Wait(Func<bool> done)
        {
            var t = System.Diagnostics.Stopwatch.StartNew();
            while (!done() && t.ElapsedMilliseconds < 10000) Thread.Sleep(20);
            return done() ? $"{t.ElapsedMilliseconds} ms" : "NÃO apareceu em 10 s";
        }
        bool Has(string name) => FileIndex.Query(tag, 10).Any(x => x.Path.EndsWith(name));
        System.IO.File.WriteAllText(a, "x");
        var created = Wait(() => Has("a.txt"));
        System.IO.File.Move(a, b);
        var renamed = Wait(() => Has("b.txt") && !Has("a.txt"));
        System.IO.File.Delete(b);
        var deleted = Wait(() => !Has("b.txt"));
        lines.Add($"watcher em {docs}: criado {created}, renomeado {renamed}, apagado {deleted}");
        GC.KeepAlive(ix);
        var log = System.IO.Path.Combine(System.IO.Path.GetTempPath(), "DomGlass-indexbench.txt");
        System.IO.File.WriteAllLines(log, lines);
        if (AttachConsole(-1)) Console.WriteLine(Environment.NewLine + string.Join(Environment.NewLine, lines) + Environment.NewLine + "(também em " + log + ")");
        return 0;
    }
}

/// Hides the Windows taskbar(s) while DomGlass runs and puts them back on exit.
static class Taskbar
{
    static int? original;

    /// Explorer's main taskbar. Not FindWindow: the tray host (ManagedShell) owns a Shell_TrayWnd in our own process.
    static IntPtr Main()
    {
        var h = IntPtr.Zero;
        while ((h = Native.FindWindowEx(IntPtr.Zero, h, "Shell_TrayWnd", null)) != IntPtr.Zero)
        {
            Native.GetWindowThreadProcessId(h, out var pid);
            if (pid != Environment.ProcessId) return h;
        }
        return IntPtr.Zero;
    }

    static IEnumerable<IntPtr> All()
    {
        var main = Main();
        if (main != IntPtr.Zero) yield return main;
        var s = IntPtr.Zero;
        while ((s = Native.FindWindowEx(IntPtr.Zero, s, "Shell_SecondaryTrayWnd", null)) != IntPtr.Zero) yield return s;
    }

    public static void Hide()
    {
        if (original is null)
        {
            // Autohide first so the hidden taskbar stops reserving screen space.
            var abd = Native.NewAbd(Main());
            original = (int)Native.SHAppBarMessage(Native.ABM_GETSTATE, ref abd);
            abd.lParam = Native.ABS_AUTOHIDE;
            Native.SHAppBarMessage(Native.ABM_SETSTATE, ref abd);
        }
        foreach (var h in All()) if (Native.IsWindowVisible(h)) Native.ShowWindow(h, Native.SW_HIDE);
    }

    public static void Restore()
    {
        if (original is not int state) return;
        var abd = Native.NewAbd(Main());
        abd.lParam = state;
        Native.SHAppBarMessage(Native.ABM_SETSTATE, ref abd);
        original = null;
        foreach (var h in All()) Native.ShowWindow(h, Native.SW_SHOW);
    }
}

/// Highest refresh rate among the connected monitors (60 if unknown).
static class Display
{
    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential, CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
    struct DEVMODE
    {
        [System.Runtime.InteropServices.MarshalAs(System.Runtime.InteropServices.UnmanagedType.ByValTStr, SizeConst = 32)] public string Name;
        public short SpecVersion, DriverVersion, Size, DriverExtra;
        public int Fields, PositionX, PositionY, Orientation, FixedOutput;
        public short Color, Duplex, YResolution, TTOption, Collate;
        [System.Runtime.InteropServices.MarshalAs(System.Runtime.InteropServices.UnmanagedType.ByValTStr, SizeConst = 32)] public string FormName;
        public short LogPixels;
        public int BitsPerPel, PelsWidth, PelsHeight, DisplayFlags, DisplayFrequency;
    }
    [System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
    static extern bool EnumDisplaySettings(string device, int mode, ref DEVMODE dm);

    public static int MaxRefreshRate()
    {
        int best = 60;
        foreach (var s in Forms.Screen.AllScreens)
        {
            var dm = new DEVMODE { Size = (short)System.Runtime.InteropServices.Marshal.SizeOf<DEVMODE>() };
            if (EnumDisplaySettings(s.DeviceName, -1, ref dm) && dm.DisplayFrequency > best) best = dm.DisplayFrequency; // ENUM_CURRENT_SETTINGS
        }
        return best;
    }
}
