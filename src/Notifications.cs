using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Media.Imaging;
using Windows.UI.Notifications;
using Windows.UI.Notifications.Management;

namespace DomGlass;

/// Windows notifications (the same ones in the Action Center), read through UserNotificationListener.
static class Notifications
{
    static UserNotificationListener? listener;

    public static async Task<IReadOnlyList<UserNotification>> Get()
    {
        try
        {
            listener ??= UserNotificationListener.Current;
            if (listener.GetAccessStatus() != UserNotificationListenerAccessStatus.Allowed
                && await listener.RequestAccessAsync() != UserNotificationListenerAccessStatus.Allowed) return [];
            return await listener.GetNotificationsAsync(NotificationKinds.Toast);
        }
        catch { return []; }
    }

    public static void Remove(uint id) { try { listener?.RemoveNotification(id); } catch { } }
    /// ClearNotifications() is a no-op for an unpackaged app; removing each one by id works.
    public static async Task Clear() { foreach (var n in await Get()) Remove(n.Id); }

    /// Title + body lines of a toast.
    public static (string Title, string Body) Text(UserNotification n)
    {
        try
        {
            var lines = n.Notification.Visual.GetBinding(KnownNotificationBindings.ToastGeneric)?.GetTextElements().Select(t => t.Text).Where(t => !string.IsNullOrWhiteSpace(t)).ToList() ?? new();
            return (lines.FirstOrDefault() ?? "", string.Join("\n", lines.Skip(1)));
        }
        catch { return ("", ""); }
    }

    public static string App(UserNotification n)
    {
        try { return n.AppInfo.DisplayInfo.DisplayName; } catch { return "Notificação"; }
    }

    public static async Task<ImageSource?> Logo(UserNotification n)
    {
        try
        {
            using var s = (await n.AppInfo.DisplayInfo.GetLogo(new Windows.Foundation.Size(32, 32)).OpenReadAsync()).AsStreamForRead();
            var img = new BitmapImage();
            img.BeginInit(); img.CacheOption = BitmapCacheOption.OnLoad; img.StreamSource = s; img.EndInit(); img.Freeze();
            return img;
        }
        catch { return null; }
    }
}

/// Notification panel on the right, under the top bar.
sealed class NotificationCenter : GlassPopup
{
    static NotificationCenter? instance;
    public static event Action<bool>? OpenChanged;
    public static void Warm() => instance ??= new NotificationCenter();
    public static void Toggle()
    {
        Warm();
        if (instance!.IsVisible) instance.Dismiss(); else instance.Open();
    }

    const double W = 380;
    static readonly Brush CardFill = Frozen(0x12), CardHover = Frozen(0x20), CardRim = Frozen(0x1C);

    readonly StackPanel list = new();
    readonly TextBlock empty = new() { Text = "Nenhuma notificação", Opacity = 0.55, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 28, 0, 28) };
    readonly Button clear;
    readonly TextBlock clock = new() { FontSize = 46, FontWeight = FontWeights.Light, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 6, 0, 0) };
    readonly TextBlock date = new() { FontSize = 14, Opacity = 0.8, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 0, 0, 16) };
    readonly ScrollViewer scroll;
    readonly System.Windows.Threading.DispatcherTimer poll = new() { Interval = TimeSpan.FromSeconds(2) };
    string shown = "";

    NotificationCenter()
    {
        Width = W;
        SizeToContent = SizeToContent.Height;

        var header = new DockPanel { Margin = new Thickness(6, 2, 2, 8) };
        clear = new Button { Content = "Limpar tudo", Style = (Style)Application.Current.Resources["Glass"], FontFamily = new FontFamily("Segoe UI Variable Text, Segoe UI"), FontSize = 12, Padding = new Thickness(10, 4, 10, 4) };
        clear.Click += async (_, _) =>
        {
            // Cards slide out one after another, then the list really empties.
            int i = 0;
            foreach (UIElement card in list.Children)
            {
                var d = TimeSpan.FromMilliseconds(40 * i++);
                card.BeginAnimation(OpacityProperty, new DoubleAnimation(0, TimeSpan.FromMilliseconds(180)) { BeginTime = d });
                card.RenderTransform = new TranslateTransform();
                card.RenderTransform.BeginAnimation(TranslateTransform.XProperty, new DoubleAnimation(60, TimeSpan.FromMilliseconds(180)) { BeginTime = d });
            }
            await Notifications.Clear();
            await Task.Delay(180 + 40 * i);
            shown = "";
            await Refresh();
        };
        DockPanel.SetDock(clear, System.Windows.Controls.Dock.Right);
        header.Children.Add(clear);
        header.Children.Add(new TextBlock { Text = "Notificações", FontSize = 15, FontWeight = FontWeights.SemiBold, VerticalAlignment = VerticalAlignment.Center });

        scroll = new ScrollViewer { Content = list, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled };
        var root = new StackPanel { Margin = new Thickness(10) };
        root.Children.Add(clock);
        root.Children.Add(date);
        root.Children.Add(header);
        root.Children.Add(empty);
        root.Children.Add(scroll);
        Content = ShellWindow.Surface(root, 8);

        // New toasts while the panel is open show up without reopening it.
        poll.Tick += (_, _) => { Tick(); _ = Refresh(); };
        IsVisibleChanged += (_, _) => { if (IsVisible) poll.Start(); else poll.Stop(); OpenChanged?.Invoke(IsVisible); };
    }

    void Tick()
    {
        var now = DateTime.Now;
        clock.Text = now.ToString("HH:mm");
        var d = now.ToString("dddd, d 'de' MMMM", new System.Globalization.CultureInfo("pt-BR"));
        date.Text = char.ToUpper(d[0]) + d[1..];
    }

    async void Open()
    {
        Tick();
        var (wa, s) = UnderMouse();
        scroll.MaxHeight = wa.Height / s - 120;
        await Refresh();
        var c = (UIElement)Content;
        c.Measure(new Size(W, double.PositiveInfinity));
        ShowAt(wa.Right - (int)(W * s) - (int)(8 * s), wa.Top + (int)(8 * s), (int)(W * s), (int)Math.Ceiling(c.DesiredSize.Height * s));
    }

    async Task Refresh()
    {
        var items = (await Notifications.Get()).OrderByDescending(n => n.CreationTime).ToList();
        var key = string.Join(",", items.Select(n => n.Id));
        if (key == shown) return;
        shown = key;
        list.Children.Clear();
        foreach (var n in items) list.Children.Add(Card(n));
        empty.Visibility = items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        clear.Visibility = items.Count == 0 ? Visibility.Collapsed : Visibility.Visible;
    }

    UIElement Card(UserNotification n)
    {
        var (title, body) = Notifications.Text(n);
        var logo = new Image { Width = 20, Height = 20, Margin = new Thickness(0, 0, 8, 0) };
        _ = SetLogo(logo, n);

        var close = new Button { Content = "", Style = (Style)Application.Current.Resources["Glass"], FontSize = 10, Width = 22, Height = 22, Opacity = 0, ToolTip = "Dispensar" };
        var time = new TextBlock { Text = When(n.CreationTime.LocalDateTime), Opacity = 0.55, FontSize = 11, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(6, 0, 0, 0) };
        var top = new DockPanel { Margin = new Thickness(0, 0, 0, 6) };
        DockPanel.SetDock(close, System.Windows.Controls.Dock.Right);
        DockPanel.SetDock(time, System.Windows.Controls.Dock.Right);
        top.Children.Add(close);
        top.Children.Add(time);
        top.Children.Add(logo);
        top.Children.Add(new TextBlock { Text = Notifications.App(n), Opacity = 0.7, FontSize = 12, VerticalAlignment = VerticalAlignment.Center, TextTrimming = TextTrimming.CharacterEllipsis });

        var content = new StackPanel { Children = { top } };
        if (title.Length > 0) content.Children.Add(new TextBlock { Text = title, FontWeight = FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis });
        if (body.Length > 0) content.Children.Add(new TextBlock { Text = body, Opacity = 0.85, TextWrapping = TextWrapping.Wrap, MaxHeight = 58, TextTrimming = TextTrimming.CharacterEllipsis, Margin = new Thickness(0, 2, 0, 0) });

        var card = new Border { Child = content, Background = CardFill, BorderBrush = CardRim, BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(14), Padding = new Thickness(12, 10, 10, 12), Margin = new Thickness(0, 0, 0, 8) };
        card.MouseEnter += (_, _) => { card.Background = CardHover; close.Opacity = 1; };
        card.MouseLeave += (_, _) => { card.Background = CardFill; close.Opacity = 0; };
        close.Click += (_, _) =>
        {
            Notifications.Remove(n.Id);
            var fade = new DoubleAnimation(0, TimeSpan.FromMilliseconds(160));
            fade.Completed += (_, _) => { list.Children.Remove(card); shown = ""; _ = Refresh(); };
            card.BeginAnimation(OpacityProperty, fade);
        };
        return card;
    }

    static async Task SetLogo(Image img, UserNotification n) => img.Source = await Notifications.Logo(n);

    static string When(DateTime t)
    {
        var ago = DateTime.Now - t;
        if (ago.TotalMinutes < 1) return "agora";
        if (ago.TotalHours < 1) return $"{(int)ago.TotalMinutes} min";
        if (t.Date == DateTime.Today) return t.ToString("HH:mm");
        return t.ToString("dd/MM HH:mm");
    }

    static Brush Frozen(byte alpha) { var b = new SolidColorBrush(Color.FromArgb(alpha, 255, 255, 255)); b.Freeze(); return b; }
}
