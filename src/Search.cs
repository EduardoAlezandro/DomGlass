using System.Data;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Imaging;

namespace Vitral;

/// One row in the launcher. Icon loads lazily, so only rows on screen pay for it.
public sealed class Result
{
    public string Title { get; init; } = "";
    public string Subtitle { get; init; } = "";
    /// What opening runs: a path, a shell:AppsFolder\id, or the calculator value.
    public string Target { get; init; } = "";
    public bool IsCalc { get; init; }

    ImageSource? icon;
    bool loaded;
    public ImageSource? Icon
    {
        get
        {
            if (!loaded) { loaded = true; if (!IsCalc) icon = ShellIcons.Get(Target); }
            return icon;
        }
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
            }
            catch { /* keep the previous list */ }
            finally { refreshing = 0; }
        }) { IsBackground = true };
        t.SetApartmentState(ApartmentState.STA); // Shell COM wants STA
        t.Start();
    }

    public static List<(string Name, string Id)> Match(string q) => Rank(apps, q);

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

/// Files and folders from the Windows Search index (the same index Start uses).
static class FileSearch
{
    public static List<Result> Query(string q, int max)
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

    static readonly Dictionary<string, ImageSource?> Cache = new(StringComparer.OrdinalIgnoreCase);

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
}
