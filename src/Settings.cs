using System.IO;
using System.Text.Json;
using System.Windows.Media;
using Forms = System.Windows.Forms;

namespace DomGlass;

public sealed class Settings
{
    /// Monitor keys that get a top bar / dock. null = only the primary monitor.
    public List<string>? BarMonitors { get; set; }
    public List<string>? DockMonitors { get; set; }
    public List<string> Pinned { get; set; } = new() { Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe") };
    public string Accent { get; set; } = "#7C5CFF";
    public bool HideTaskbar { get; set; } = true;
    /// Tapping the Windows key opens DomGlass's search instead of Start (Ctrl+Esc still opens Start).
    public bool WinKeyOpensSearch { get; set; } = true;
    /// Dark tint over the blur, 0–90 %. Low = clear glass, high = smoky glass.
    public int GlassOpacity { get; set; } = 10;
    /// Search size (DIP) and zoom per monitor (Key(screen)), remembered when it closes.
    public Dictionary<string, SearchLayout> SearchLayouts { get; set; } = new();
    /// Dock icon order (exe paths) as the user dragged them; apps not listed go after, in the order they first opened.
    public List<string> DockOrder { get; set; } = new();

    static readonly string FilePath = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "DomGlass", "settings.json");

    // ponytail: monitors keyed by resolution + position (DISPLAYn numbers change between boots); rearranging monitors falls back to the primary default.
    public static string Key(Forms.Screen s) => $"{s.Bounds.Width}x{s.Bounds.Height}@{s.Bounds.X},{s.Bounds.Y}";
    public static bool Shows(List<string>? chosen, string key, bool primary) => chosen is null ? primary : chosen.Contains(key);
    public static bool Shows(List<string>? chosen, Forms.Screen s) => Shows(chosen, Key(s), s.Primary);

    [System.Text.Json.Serialization.JsonIgnore]
    public Brush AccentBrush
    {
        get
        {
            try { var b = (Brush)new BrushConverter().ConvertFromString(Accent)!; b.Freeze(); return b; }
            catch { return Brushes.MediumPurple; }
        }
    }

    public static Settings Load()
    {
        try { return JsonSerializer.Deserialize<Settings>(File.ReadAllText(FilePath)) ?? new(); }
        catch { return new(); }
    }

    public void Save()
    {
        Directory.CreateDirectory(Path.GetDirectoryName(FilePath)!);
        File.WriteAllText(FilePath, JsonSerializer.Serialize(this, new JsonSerializerOptions { WriteIndented = true }));
    }
}

public sealed class SearchLayout
{
    public double Width { get; set; } = 720;
    public double Height { get; set; } = 560;
    public double Zoom { get; set; } = 1;
}
