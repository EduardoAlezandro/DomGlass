using System.Windows;
using System.Windows.Markup;
using System.Windows.Threading;
using Microsoft.Win32;
using Forms = System.Windows.Forms;

namespace Vitral;

sealed class App : Application
{
    [STAThread]
    static int Main(string[] args)
    {
        if (args.Contains("--selftest")) return SelfTest();
        using var exitSignal = new EventWaitHandle(false, EventResetMode.AutoReset, "Vitral.Exit");
        if (args.Contains("--exit")) { exitSignal.Set(); return 0; }
        using var single = new Mutex(true, "Vitral.SingleInstance", out bool first);
        if (!first) return 0;
        var app = new App();
        // `Vitral.exe --exit` closes the running instance cleanly (taskbar restored).
        new Thread(() => { exitSignal.WaitOne(); app.Dispatcher.Invoke(app.Shutdown); }) { IsBackground = true }.Start();
        return app.Run();
    }

    public static Settings Config { get; private set; } = Settings.Load();
    public static new App Current => (App)Application.Current;

    readonly List<Window> shells = new();
    readonly DispatcherTimer rehide = new() { Interval = TimeSpan.FromSeconds(2) };

    protected override void OnStartup(StartupEventArgs e)
    {
        ShutdownMode = ShutdownMode.OnExplicitShutdown;
        Resources.MergedDictionaries.Add((ResourceDictionary)XamlReader.Parse(Theme));
        // Never leave the user without a taskbar, even on a crash.
        AppDomain.CurrentDomain.UnhandledException += (_, _) => Taskbar.Restore();
        AppDomain.CurrentDomain.ProcessExit += (_, _) => Taskbar.Restore();
        // ponytail: explorer re-shows its taskbar on some events (Win key, explorer restart); re-hiding on a 2s timer covers it.
        rehide.Tick += (_, _) => Taskbar.Hide();
        SystemEvents.DisplaySettingsChanged += (_, _) => Dispatcher.BeginInvoke(new Action(Rebuild));
        Rebuild();
        System.Text.Encoding.RegisterProvider(System.Text.CodePagesEncodingProvider.Instance); // OEM code page for es.exe output
        FileSearch.EnsureEverything();
        AppIndex.Refresh();
        Launcher.Warm();
        ControlCenter.Warm();
        WinKey.Start(() => Dispatcher.BeginInvoke(new Action(Launcher.Toggle)));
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
                <ControlTemplate TargetType="Button">
                  <Border x:Name="b" Background="{TemplateBinding Background}" CornerRadius="8" Padding="{TemplateBinding Padding}">
                    <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
                  </Border>
                  <ControlTemplate.Triggers>
                    <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="b" Property="Background" Value="#26FFFFFF"/></Trigger>
                    <Trigger Property="IsPressed" Value="True"><Setter TargetName="b" Property="Background" Value="#40FFFFFF"/></Trigger>
                  </ControlTemplate.Triggers>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
          <!-- Menus and tooltips: smoky translucent panels with the same bright rim as the glass. -->
          <Style TargetType="ContextMenu">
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
          <Style TargetType="ToolTip">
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
                  <Border Height="6" CornerRadius="3" Background="{TemplateBinding Background}"/>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
          <Style TargetType="Slider">
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="Slider">
                  <Grid Height="24">
                    <Border Height="6" CornerRadius="3" Background="#33FFFFFF" VerticalAlignment="Center"/>
                    <Track x:Name="PART_Track">
                      <Track.DecreaseRepeatButton><RepeatButton Command="Slider.DecreaseLarge" Style="{StaticResource SliderPart}" Background="#E6FFFFFF"/></Track.DecreaseRepeatButton>
                      <Track.IncreaseRepeatButton><RepeatButton Command="Slider.IncreaseLarge" Style="{StaticResource SliderPart}" Background="Transparent"/></Track.IncreaseRepeatButton>
                      <Track.Thumb>
                        <Thumb>
                          <Thumb.Template>
                            <ControlTemplate TargetType="Thumb"><Ellipse Width="16" Height="16" Fill="White"/></ControlTemplate>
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
            <Grid Margin="2,1">
              <Grid.ColumnDefinitions><ColumnDefinition Width="40"/><ColumnDefinition/></Grid.ColumnDefinitions>
              <Image Source="{Binding Icon}" Width="28" Height="28"/>
              <StackPanel Grid.Column="1" VerticalAlignment="Center">
                <TextBlock Text="{Binding Title}" FontSize="14" Foreground="White" TextTrimming="CharacterEllipsis"/>
                <TextBlock Text="{Binding Subtitle}" FontSize="11.5" Foreground="#99FFFFFF" TextTrimming="CharacterEllipsis"/>
              </StackPanel>
            </Grid>
          </DataTemplate>
          <Style x:Key="ResultItem" TargetType="ListBoxItem">
            <Setter Property="Template">
              <Setter.Value>
                <ControlTemplate TargetType="ListBoxItem">
                  <Border x:Name="b" CornerRadius="8" Padding="8,5" Background="Transparent"><ContentPresenter/></Border>
                  <ControlTemplate.Triggers>
                    <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="b" Property="Background" Value="#1AFFFFFF"/></Trigger>
                    <Trigger Property="IsSelected" Value="True"><Setter TargetName="b" Property="Background" Value="#33FFFFFF"/></Trigger>
                  </ControlTemplate.Triggers>
                </ControlTemplate>
              </Setter.Value>
            </Setter>
          </Style>
        </ResourceDictionary>
        """;

    /// `Vitral.exe --selftest`: checks the pure logic (dock grouping, monitor choice). Exit code 0 = ok.
    static int SelfTest()
    {
        var g = Dock.Groups(new[] { @"C:\a.exe", @"C:\b.exe" }, new[] { @"c:\B.EXE", @"C:\c.exe", @"C:\c.exe", @"C:\d.exe" });
        bool ok = g.Select(x => x.Exe).SequenceEqual(new[] { @"C:\a.exe", @"C:\b.exe", @"C:\c.exe", @"C:\d.exe" })
               && g.Select(x => x.Pinned).SequenceEqual(new[] { true, true, false, false })
               && Settings.Shows(null, "k", primary: true) && !Settings.Shows(null, "k", primary: false)
               && Settings.Shows(new() { "k" }, "k", primary: false) && !Settings.Shows(new(), "k", primary: true)
               && AppIndex.Rank(new[] { ("Microsoft Edge", "e"), ("Visual Studio Code", "v"), ("Code Helper", "h") }, "code")
                      .Select(a => a.Id).SequenceEqual(new[] { "h", "v" })
               && AppIndex.Rank(new[] { ("Visual Studio Code", "v") }, "vsc").Count == 1
               && Calc.TryEval("12*3+4", out var c1) && c1 == "40"
               && Calc.TryEval("7/2", out var c2) && c2 == "3,5"
               && Calc.TryEval("1,5 * 2", out var c3) && c3 == "3"
               && !Calc.TryEval("2026", out _) && !Calc.TryEval("abc", out _);
        return ok ? 0 : 1;
    }
}

/// Hides the Windows taskbar(s) while Vitral runs and puts them back on exit.
static class Taskbar
{
    static int? original;

    static IEnumerable<IntPtr> All()
    {
        var main = Native.FindWindow("Shell_TrayWnd", null);
        if (main != IntPtr.Zero) yield return main;
        var s = IntPtr.Zero;
        while ((s = Native.FindWindowEx(IntPtr.Zero, s, "Shell_SecondaryTrayWnd", null)) != IntPtr.Zero) yield return s;
    }

    public static void Hide()
    {
        if (original is null)
        {
            // Autohide first so the hidden taskbar stops reserving screen space.
            var abd = Native.NewAbd(Native.FindWindow("Shell_TrayWnd", null));
            original = (int)Native.SHAppBarMessage(Native.ABM_GETSTATE, ref abd);
            abd.lParam = Native.ABS_AUTOHIDE;
            Native.SHAppBarMessage(Native.ABM_SETSTATE, ref abd);
        }
        foreach (var h in All()) if (Native.IsWindowVisible(h)) Native.ShowWindow(h, Native.SW_HIDE);
    }

    public static void Restore()
    {
        if (original is not int state) return;
        var abd = Native.NewAbd(Native.FindWindow("Shell_TrayWnd", null));
        abd.lParam = state;
        Native.SHAppBarMessage(Native.ABM_SETSTATE, ref abd);
        original = null;
        foreach (var h in All()) Native.ShowWindow(h, Native.SW_SHOW);
    }
}
