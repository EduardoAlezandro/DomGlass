using System.IO;
using System.Text;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Forms = System.Windows.Forms;

namespace DomGlass;

sealed record AppWindow(IntPtr Hwnd, string Title, string Exe, string Monitor);

/// The windows that would show up in Alt+Tab.
static class WindowList
{
    static readonly uint Self = (uint)Environment.ProcessId;

    public static List<AppWindow> Get()
    {
        var list = new List<AppWindow>();
        Native.EnumWindows((h, _) =>
        {
            if (IsAppWindow(h)) list.Add(new(h, Title(h), Exe(h), Settings.Key(Forms.Screen.FromHandle(h))));
            return true;
        }, IntPtr.Zero);
        return list;
    }

    public static bool IsAppWindow(IntPtr h)
    {
        if (h == IntPtr.Zero || !Native.IsWindowVisible(h) || Native.GetWindow(h, Native.GW_OWNER) != IntPtr.Zero) return false;
        if (((long)Native.GetWindowLongPtr(h, Native.GWL_EXSTYLE) & Native.WS_EX_TOOLWINDOW) != 0) return false;
        if (Native.GetWindowTextLength(h) == 0) return false;
        Native.GetWindowThreadProcessId(h, out var pid);
        if (pid == Self) return false;
        // Cloaked = hidden by DWM (other virtual desktop, suspended UWP frame).
        return Native.DwmGetWindowAttribute(h, 14, out int cloaked, 4) != 0 || cloaked == 0;
    }

    public static bool IsOn(IntPtr h, Forms.Screen s) => Forms.Screen.FromHandle(h).DeviceName == s.DeviceName;

    public static string Title(IntPtr h)
    {
        var sb = new StringBuilder(Native.GetWindowTextLength(h) + 1);
        Native.GetWindowText(h, sb, sb.Capacity);
        return sb.ToString();
    }

    // ponytail: UWP apps all report ApplicationFrameHost.exe and share one dock icon; resolve the AUMID if that bothers.
    public static string Exe(IntPtr h)
    {
        Native.GetWindowThreadProcessId(h, out var pid);
        var proc = Native.OpenProcess(0x1000, false, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if (proc == IntPtr.Zero) return $"pid:{pid}";
        try
        {
            var sb = new StringBuilder(1024);
            int size = sb.Capacity;
            return Native.QueryFullProcessImageName(proc, 0, sb, ref size) ? sb.ToString() : $"pid:{pid}";
        }
        finally { Native.CloseHandle(proc); }
    }
}

static class Icons
{
    static readonly Dictionary<string, ImageSource?> Cache = new(StringComparer.OrdinalIgnoreCase);

    public static ImageSource? For(string path)
    {
        if (Cache.TryGetValue(path, out var cached)) return cached;
        ImageSource? src = null;
        try
        {
            if (File.Exists(path))
            {
                using var ico = System.Drawing.Icon.ExtractAssociatedIcon(path);
                if (ico != null)
                {
                    src = Imaging.CreateBitmapSourceFromHIcon(ico.Handle, Int32Rect.Empty, BitmapSizeOptions.FromEmptyOptions());
                    src.Freeze();
                }
            }
        }
        catch { /* no icon is fine */ }
        return Cache[path] = src;
    }
}
