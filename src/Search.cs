using System.Data;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Imaging;

namespace DomGlass;

/// One row in the launcher. Icon loads lazily, so only rows on screen pay for it.
public sealed class Result
{
    public string Title { get; init; } = "";
    public string Subtitle { get; init; } = "";
    /// What opening runs: a path, a shell:AppsFolder\id, or the calculator value.
    public string Target { get; init; } = "";
    public bool IsCalc { get; init; }
    /// Section title row ("Aplicativos", "Arquivos e pastas"...), not selectable.
    public bool IsHeader { get; init; }
    /// The best match, drawn bigger at the top.
    public bool IsTop { get; init; }

    ImageSource? icon;
    bool loaded;
    public ImageSource? Icon
    {
        get
        {
            if (!loaded) { loaded = true; if (!IsCalc && !IsHeader) icon = ShellIcons.Get(Target); }
            return icon;
        }
    }

    public static Result Header(string title) => new() { Title = title, IsHeader = true };
}

/// Pinned apps = the Windows taskbar's own pins (.lnk) + the ones pinned in DomGlass.
sealed record Pin(string Exe, string Launch, bool FromTaskbar);

static class Pins
{
    static readonly string TaskbarDir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
        @"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    static DateTime stamp;
    static List<Pin> taskbar = new();

    public static List<Pin> All()
    {
        var list = new List<Pin>(Taskbar());
        foreach (var p in App.Config.Pinned)
            if (!list.Any(x => x.Exe.Equals(p, StringComparison.OrdinalIgnoreCase))) list.Add(new Pin(p, p, false));
        return list;
    }

    /// Re-read only when the folder changes; resolving shortcuts goes through COM.
    static List<Pin> Taskbar()
    {
        try
        {
            if (!Directory.Exists(TaskbarDir)) return taskbar = new();
            var t = Directory.GetLastWriteTimeUtc(TaskbarDir);
            if (t == stamp) return taskbar;
            stamp = t;
            dynamic shell = Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell")!)!;
            taskbar = Directory.GetFiles(TaskbarDir, "*.lnk")
                .Select(lnk => (lnk, target: (string)shell.CreateShortcut(lnk).TargetPath))
                .Where(x => !string.IsNullOrEmpty(x.target))
                .Select(x => new Pin(x.target, x.lnk, true)).ToList();
        }
        catch { /* keep the last good list */ }
        return taskbar;
    }
}

/// Everything in Start's "All apps" (desktop and Store), read from shell:AppsFolder.
static class AppIndex
{
    static volatile List<(string Name, string Id)> apps = new();
    static int refreshing;

    public static IReadOnlyList<(string Name, string Id)> All => apps;

    public static void Refresh()
    {
        if (Interlocked.Exchange(ref refreshing, 1) == 1) return;
        var t = new Thread(() =>
        {
            try
            {
                var list = new List<(string, string)>();
                dynamic shell = Activator.CreateInstance(Type.GetTypeFromProgID("Shell.Application")!)!;
                dynamic items = shell.NameSpace("shell:::{4234d49b-0245-4df3-b780-3893943456e1}").Items();
                for (int i = 0; i < items.Count; i++)
                {
                    dynamic it = items.Item(i);
                    list.Add(((string)it.Name, (string)it.Path));
                }
                apps = list.Distinct().OrderBy(a => a.Item1, StringComparer.CurrentCultureIgnoreCase).ToList();
                // Warm every icon here (STA, off the UI thread) so search and Launchpad open with all icons already drawn.
                foreach (var (_, id) in apps)
                {
                    var target = @"shell:AppsFolder\" + id;
                    ShellIcons.Get(target);
                    if (IsApp(id)) ShellIcons.Large(target, 96);
                }
            }
            catch { /* keep the previous list */ }
            finally { refreshing = 0; }
        }) { IsBackground = true };
        t.SetApartmentState(ApartmentState.STA); // Shell COM wants STA
        t.Start();
    }

    public static List<(string Name, string Id)> Match(string q) => Rank(apps, q);

    static readonly string[] NotAppExt = { ".msc", ".url", ".chm", ".pdf", ".txt", ".htm", ".html", ".hlp", ".rtf", ".doc", ".docx", ".md" };
    static readonly string[] NotAppWords = { "uninstall", "desinstal", "manual", "help", "ajuda", "readme", "leia-me", "documentation", "documentação", "release notes", "website", "site da web", "license", "licença" };

    /// Launchpad shows real apps only: no manuals, uninstallers, web links or admin consoles (search still finds them).
    public static bool IsApp(string id, string name = "")
    {
        if (NotAppExt.Any(e => id.EndsWith(e, StringComparison.OrdinalIgnoreCase))) return false;
        if (id.StartsWith("http", StringComparison.OrdinalIgnoreCase)) return false;
        return !NotAppWords.Any(w => name.Contains(w, StringComparison.OrdinalIgnoreCase));
    }

    /// Name starts with q > a word or the initials start with q > q anywhere; shorter names first.
    public static List<(string Name, string Id)> Rank(IEnumerable<(string Name, string Id)> items, string q)
    {
        q = q.Trim();
        const StringComparison Ic = StringComparison.CurrentCultureIgnoreCase;
        int Score(string n)
        {
            if (n.StartsWith(q, Ic)) return 0;
            var words = n.Split(' ', '-', '.', '_');
            if (words.Any(w => w.StartsWith(q, Ic))) return 1;
            if (new string(words.Where(w => w.Length > 0).Select(w => w[0]).ToArray()).StartsWith(q, Ic)) return 1;
            return n.Contains(q, Ic) ? 2 : -1;
        }
        return items.Select(a => (a, s: Score(a.Name))).Where(x => x.s >= 0)
            .OrderBy(x => x.s).ThenBy(x => x.a.Name.Length).Select(x => x.a).ToList();
    }
}

/// Files and folders: Everything (voidtools) when it is running, else the Windows Search index.
static class FileSearch
{
    static readonly string Es = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), @"Microsoft\WinGet\Links\es.exe");
    const string EverythingExe = @"C:\Program Files\Everything\Everything.exe";
    static readonly string[] Noise = { @"!path:\AppData\", @"!path:C:\Windows\", @"!path:\.git\", @"!path:\node_modules\", @"!path:\obj\", @"!path:\.vs\", @"!path:\.omc\", @"!path:\.claude\", @"!path:\$Recycle.Bin\" };

    /// Everything's search needs its client running; start it quietly (tray only) if it's installed.
    public static void EnsureEverything()
    {
        if (File.Exists(EverythingExe) && System.Diagnostics.Process.GetProcessesByName("Everything").Length == 0)
            try { System.Diagnostics.Process.Start(EverythingExe, "-startup"); } catch { }
    }

    public static List<Result> Query(string q, int max) => Everything(q, max) ?? Index(q, max);

    // ponytail: one es.exe process per query (~110 ms over 2M files); the Everything SDK IPC would drop the spawn cost.
    static List<Result>? Everything(string q, int max)
    {
        if (!File.Exists(Es)) return null;
        try
        {
            var psi = new System.Diagnostics.ProcessStartInfo(Es)
            {
                RedirectStandardOutput = true, UseShellExecute = false, CreateNoWindow = true,
                // es.exe writes redirected output in the OEM code page (850 on pt-BR).
                StandardOutputEncoding = System.Text.Encoding.GetEncoding(CultureInfo.CurrentCulture.TextInfo.OEMCodePage),
            };
            foreach (var a in new[] { "-n", max.ToString(), "-sort", "date-modified-descending" }) psi.ArgumentList.Add(a);
            foreach (var w in q.Split(' ', StringSplitOptions.RemoveEmptyEntries)) psi.ArgumentList.Add(w);
            foreach (var n in Noise) psi.ArgumentList.Add(n);
            using var p = System.Diagnostics.Process.Start(psi)!;
            var lines = p.StandardOutput.ReadToEnd().Split('\n', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
            p.WaitForExit(2000);
            if (p.ExitCode != 0) return null; // 8 = Everything not running → fall back to the index
            return lines.Select(path =>
            {
                bool folder = Directory.Exists(path);
                return new Result { Title = Path.GetFileName(path), Subtitle = (folder ? "Pasta · " : "") + Path.GetDirectoryName(path), Target = path };
            }).ToList();
        }
        catch { return null; }
    }

    static List<Result> Index(string q, int max)
    {
        var words = q.Split(' ', StringSplitOptions.RemoveEmptyEntries)
            .Select(w => w.Replace("'", "''").Replace("\"", "").Replace("*", "")).Where(w => w.Length > 0).ToList();
        var found = new List<Result>();
        if (words.Count == 0) return found;
        var where = string.Join(" AND ", words.Select(w => $"CONTAINS(System.FileName, '\"{w}*\"')"));
        var sql = $"SELECT TOP {max} System.ItemPathDisplay, System.FileName, System.ItemType FROM SYSTEMINDEX " +
                  $"WHERE SCOPE='file:' AND {where} ORDER BY System.Search.Rank DESC";
        dynamic? conn = null;
        try
        {
            conn = Activator.CreateInstance(Type.GetTypeFromProgID("ADODB.Connection")!)!;
            conn.Open("Provider=Search.CollatorDSO;Extended Properties='Application=Windows';");
            dynamic rs = conn.Execute(sql);
            while (!(bool)rs.EOF)
            {
                if (rs.Fields.Item(0).Value is string path)
                {
                    bool folder = rs.Fields.Item(2).Value is string t && t.Equals("Directory", StringComparison.OrdinalIgnoreCase);
                    found.Add(new Result
                    {
                        Title = rs.Fields.Item(1).Value as string ?? Path.GetFileName(path),
                        Subtitle = (folder ? "Pasta · " : "") + Path.GetDirectoryName(path),
                        Target = path,
                    });
                }
                rs.MoveNext();
            }
            rs.Close();
        }
        catch { /* index off or odd query text: no file results */ }
        finally { try { conn?.Close(); } catch { } }
        return found;
    }
}

static class Calc
{
    static readonly Regex Allowed = new(@"^[\d\s+\-*/().,%]+$", RegexOptions.Compiled);
    static readonly CultureInfo Br = new("pt-BR");

    /// "12*3+4" → "40", "7/2" → "3,5". Accepts a comma as the decimal separator.
    public static bool TryEval(string q, out string result)
    {
        result = "";
        q = q.Trim();
        if (q.Length < 3 || !Allowed.IsMatch(q) || !q.Skip(1).Any(c => "+-*/%".Contains(c)) || !q.Any(char.IsDigit)) return false;
        try
        {
            var v = Convert.ToDouble(new DataTable().Compute(q.Replace(',', '.'), null), CultureInfo.InvariantCulture);
            if (double.IsNaN(v) || double.IsInfinity(v)) return false;
            result = v.ToString("0.##########", Br);
            return true;
        }
        catch { return false; }
    }
}

/// 32px icon for any shell name: a path or shell:AppsFolder\id.
static class ShellIcons
{
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct SHFILEINFO
    {
        public IntPtr hIcon; public int iIcon; public uint attr;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string name;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 80)] public string type;
    }
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)] static extern int SHParseDisplayName(string name, IntPtr bc, out IntPtr pidl, uint sfgaoIn, out uint sfgaoOut);
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SHGetFileInfo(IntPtr pidl, uint attr, ref SHFILEINFO fi, uint cb, uint flags);
    [DllImport("user32.dll")] static extern bool DestroyIcon(IntPtr h);

    static readonly System.Collections.Concurrent.ConcurrentDictionary<string, ImageSource?> Cache = new(StringComparer.OrdinalIgnoreCase);

    public static ImageSource? Get(string name)
    {
        if (Cache.TryGetValue(name, out var c)) return c;
        ImageSource? src = null;
        if (SHParseDisplayName(name, IntPtr.Zero, out var pidl, 0, out _) == 0)
        {
            try
            {
                var fi = new SHFILEINFO();
                if (SHGetFileInfo(pidl, 0, ref fi, (uint)Marshal.SizeOf<SHFILEINFO>(), 0x100 | 0x8) != IntPtr.Zero && fi.hIcon != IntPtr.Zero) // SHGFI_ICON | SHGFI_PIDL
                {
                    src = Imaging.CreateBitmapSourceFromHIcon(fi.hIcon, Int32Rect.Empty, BitmapSizeOptions.FromEmptyOptions());
                    src.Freeze();
                    DestroyIcon(fi.hIcon);
                }
            }
            finally { Marshal.FreeCoTaskMem(pidl); }
        }
        return Cache[name] = src;
    }

    [ComImport, Guid("bcc18b79-ba16-442f-80c4-8a59c30c463b"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IShellItemImageFactory { [PreserveSig] int GetImage(SIZE size, int flags, out IntPtr bitmap); }
    [StructLayout(LayoutKind.Sequential)] struct SIZE { public int cx, cy; }
    [StructLayout(LayoutKind.Sequential)] struct BITMAP { public int bmType, bmWidth, bmHeight, bmWidthBytes; public ushort bmPlanes, bmBitsPixel; public IntPtr bmBits; }
    [DllImport("shell32.dll", CharSet = CharSet.Unicode, PreserveSig = false)]
    static extern void SHCreateItemFromParsingName(string path, IntPtr bc, [In] ref Guid riid, [MarshalAs(UnmanagedType.Interface)] out IShellItemImageFactory item);
    [DllImport("gdi32.dll")] static extern int GetObject(IntPtr h, int size, out BITMAP bm);
    [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr h);

    static readonly System.Collections.Concurrent.ConcurrentDictionary<string, ImageSource?> LargeCache = new(StringComparer.OrdinalIgnoreCase);
    public static bool HasLarge(string name) => LargeCache.ContainsKey(name);

    /// Crisp big icon (Launchpad): the shell renders it at the requested size, alpha kept.
    public static ImageSource? Large(string name, int px)
    {
        if (LargeCache.TryGetValue(name, out var c)) return c;
        ImageSource? src = null;
        try
        {
            var iid = typeof(IShellItemImageFactory).GUID;
            SHCreateItemFromParsingName(name, IntPtr.Zero, ref iid, out var f);
            // Exact size, no SIIGBF_BIGGERSIZEOK: that flag hands back 256 px bitmaps, ~7x the memory for every preloaded app.
            if (f.GetImage(new SIZE { cx = px, cy = px }, 0x4, out var hbm) == 0) // SIIGBF_ICONONLY
            {
                try
                {
                    GetObject(hbm, Marshal.SizeOf<BITMAP>(), out var bm);
                    // DIB sections come bottom-up: copy the rows flipped into one compact buffer (a TransformedBitmap
                    // would keep the source bitmap alive next to the flipped one).
                    int stride = bm.bmWidthBytes, h = Math.Abs(bm.bmHeight);
                    var pixels = new byte[stride * h];
                    for (int y = 0; y < h; y++) Marshal.Copy(bm.bmBits + (h - 1 - y) * stride, pixels, y * stride, stride);
                    src = BitmapSource.Create(bm.bmWidth, h, 96, 96, PixelFormats.Pbgra32, null, pixels, stride);
                    src.Freeze();
                }
                finally { DeleteObject(hbm); }
            }
        }
        catch { }
        return LargeCache[name] = src ?? Get(name);
    }
}
