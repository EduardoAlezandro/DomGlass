using System.Buffers;
using System.IO;
using System.IO.Enumeration;
using System.Runtime.InteropServices;
using System.Text;

namespace DomGlass;

/// DomGlass's own file index: every file and folder on the fixed drives (minus noise), compact in RAM and on disk.
/// Entry i: name = blob[start[i]..start[i+1]), parent = entry of its folder (-1 for a drive root),
/// stamp = (minutes since 2000 << 1) | isFolder, or -1 once deleted. Paths are rebuilt from the parent chain.
/// Names are Latin-1 bytes (1 byte per char for pt-BR names); any other char becomes 4 bytes: 0x8X 0x9X 0x9X 0x9X.
sealed class FileIndex
{
    int count, blobLen;
    int[] start = new int[1024], parent = new int[1024], stamp = new int[1024];
    byte[] blob = new byte[16384];
    long[] freq = new long[256]; // folded byte histogram: a query scans for its rarest byte
    readonly Dictionary<string, int> dirs = new(StringComparer.OrdinalIgnoreCase); // folder path → entry, -1 = not indexed

    public int Count => count;

    // ---------- names ----------

    static readonly DateTime Epoch = new(2000, 1, 1, 0, 0, 0, DateTimeKind.Utc);
    static int Stamp(DateTime utc, bool dir) => ((int)Math.Clamp((utc - Epoch).TotalMinutes, 0, int.MaxValue >> 1) << 1) | (dir ? 1 : 0);

    /// Byte → lowercase without accent ("É" → "e"). Escape bytes (0x80-0x9F) stay as they are.
    static readonly byte[] Fold = Enumerable.Range(0, 256).Select(b =>
    {
        if (b is >= 0x80 and <= 0x9F) return (byte)b;
        char c = char.ToLowerInvariant(((char)b).ToString().Normalize(NormalizationForm.FormD)[0]);
        return c < 0x100 ? (byte)c : (byte)b;
    }).ToArray();

    static int Encode(string s, byte[] dst, int at)
    {
        foreach (char c in s)
            if (c < 0x80 || (c > 0x9F && c < 0x100)) dst[at++] = (byte)c;
            else
            {
                dst[at++] = (byte)(0x80 | (c >> 12));
                dst[at++] = (byte)(0x90 | ((c >> 8) & 0xF));
                dst[at++] = (byte)(0x90 | ((c >> 4) & 0xF));
                dst[at++] = (byte)(0x90 | (c & 0xF));
            }
        return at;
    }

    // ponytail: non-Latin letters (Greek, Cyrillic...) match case-sensitively; a folding table for them if anyone needs it.
    static byte[] Key(string word)
    {
        var b = new byte[word.Length * 4];
        int n = Encode(word, b, 0);
        for (int i = 0; i < n; i++) b[i] = Fold[b[i]];
        return b[..n];
    }

    string Name(int e)
    {
        var sb = new StringBuilder(start[e + 1] - start[e]);
        for (int p = start[e], end = start[e + 1]; p < end; p++)
        {
            int b = blob[p];
            if (b is >= 0x80 and <= 0x8F)
            {
                sb.Append((char)(((b & 0xF) << 12) | ((blob[p + 1] & 0xF) << 8) | ((blob[p + 2] & 0xF) << 4) | (blob[p + 3] & 0xF)));
                p += 3;
            }
            else sb.Append((char)b);
        }
        return sb.ToString();
    }

    /// Full path, or null if the entry or a folder above it was deleted.
    string? PathOf(int e)
    {
        var parts = new List<string>();
        for (; e >= 0; e = parent[e])
        {
            if (stamp[e] < 0) return null;
            parts.Add(Name(e));
        }
        parts.Reverse();
        return parts.Count == 1 ? parts[0] + "\\" : string.Join('\\', parts);
    }

    // ---------- building ----------

    public int Add(int par, string name, bool dir, DateTime utc) => Add(par, name, Stamp(utc, dir));

    int Add(int par, string name, int st)
    {
        if (count + 2 > start.Length)
        {
            int n = start.Length + start.Length / 4 + 1024;
            Array.Resize(ref start, n); Array.Resize(ref parent, n); Array.Resize(ref stamp, n);
        }
        if (blobLen + name.Length * 4 > blob.Length) Array.Resize(ref blob, blob.Length + blob.Length / 4 + name.Length * 4 + 65536);
        start[count] = blobLen;
        blobLen = Encode(name, blob, blobLen);
        start[count + 1] = blobLen;
        parent[count] = par;
        stamp[count] = st;
        return count++;
    }

    /// Drop the spare capacity left by growing, and count bytes for the query planner.
    public void Trim()
    {
        Fit();
        Histogram();
    }

    void Fit()
    {
        int n = count + 4096;
        Array.Resize(ref start, n); Array.Resize(ref parent, n); Array.Resize(ref stamp, n);
        Array.Resize(ref blob, blobLen + 65536);
    }

    void Histogram()
    {
        freq = new long[256];
        foreach (var b in blob.AsSpan(0, blobLen)) freq[Fold[b]]++;
    }

    // Folders starting with a dot (.git, .vs, .omc, .claude, .gradle, .venv...) are hidden by convention and skipped too.
    static readonly HashSet<string> Noise = new(StringComparer.OrdinalIgnoreCase)
        { "AppData", "node_modules", "obj", "bin", "build", "__pycache__", "$Recycle.Bin", "System Volume Information" };
    static readonly HashSet<string> RootNoise = new(StringComparer.OrdinalIgnoreCase)
        { "Windows", "Program Files", "Program Files (x86)", "ProgramData" };

    static bool IsNoise(string name, bool atRoot, bool dir) =>
        dir && (name.StartsWith('.') || Noise.Contains(name) || (atRoot && RootNoise.Contains(name)));

    /// Is any folder above `path` noise? (The item itself is checked once we know if it's a folder.)
    static bool NoisyPath(string path)
    {
        var s = path.Split('\\');
        for (int i = 1; i < s.Length - 1; i++) if (IsNoise(s[i], i == 1, true)) return true;
        return false;
    }

    static readonly EnumerationOptions Opts = new() { IgnoreInaccessible = true, AttributesToSkip = FileAttributes.Hidden | FileAttributes.System };

    /// Adds all items under the folder `path` (entry `root`). Hidden/system items and noise folders are skipped.
    void ScanTree(int root, string path)
    {
        var todo = new Stack<(int Entry, string Path)>();
        todo.Push((root, path));
        while (todo.TryPop(out var d))
        {
            bool atRoot = parent[d.Entry] < 0;
            try
            {
                var items = new FileSystemEnumerable<(string Name, bool Dir, bool Link, DateTime Utc)>(d.Path,
                    (ref FileSystemEntry x) => (x.FileName.ToString(), x.IsDirectory, (x.Attributes & FileAttributes.ReparsePoint) != 0, x.LastWriteTimeUtc.UtcDateTime), Opts);
                foreach (var x in items)
                {
                    if (IsNoise(x.Name, atRoot, x.Dir)) continue;
                    int e = Add(d.Entry, x.Name, x.Dir, x.Utc);
                    if (!x.Dir) continue;
                    var full = Path.Join(d.Path, x.Name);
                    // Junctions/symlinks can loop; other reparse folders (OneDrive placeholders) are real and get walked.
                    if (!x.Link || new DirectoryInfo(full).LinkTarget == null) todo.Push((e, full));
                }
            }
            catch { /* folder vanished or locked mid-walk: keep what we got */ }
        }
    }

    static IEnumerable<string> FixedDrives() =>
        DriveInfo.GetDrives().Where(d => d.DriveType == DriveType.Fixed && d.IsReady).Select(d => d.Name);

    /// Full walk of every fixed drive. Slow (disk-bound), so it only ever runs on a low-priority thread.
    public static FileIndex Scan()
    {
        var ix = new FileIndex();
        foreach (var d in FixedDrives()) ix.ScanTree(ix.Add(-1, d.TrimEnd('\\'), true, Epoch), d);
        ix.Trim();
        return ix;
    }

    // ---------- search ----------

    /// Every word must be in the name (case and accents ignored); newest first.
    public List<(string Path, bool Dir)> Find(string query, int max)
    {
        var found = new List<(string, bool)>();
        var keys = query.Split(' ', StringSplitOptions.RemoveEmptyEntries).Select(Key).Where(k => k.Length > 0).ToArray();
        if (keys.Length == 0 || max <= 0) return found;

        // Jump through the blob from one occurrence of the rarest query byte to the next; only those names get checked.
        var (anchorKey, anchorAt) = keys.SelectMany(k => Enumerable.Range(0, k.Length).Select(i => (k, i))).MinBy(x => freq[x.k[x.i]]);
        byte anchor = anchorKey[anchorAt];
        var hits = SearchValues.Create(Enumerable.Range(0, 256).Where(b => Fold[b] == anchor).Select(b => (byte)b).ToArray());

        var top = new PriorityQueue<int, int>(); // min-heap on stamp: keeps the newest `max`
        var span = blob.AsSpan(0, blobLen);
        for (int p = 0, e = 0; ;)
        {
            int h = span[p..].IndexOfAny(hits);
            if (h < 0) break;
            p += h;
            while (start[e + 1] <= p) e++;
            if (stamp[e] >= 0 && parent[e] >= 0 && HasAll(e, keys))
            {
                if (top.Count < max) top.Enqueue(e, stamp[e]);
                else top.EnqueueDequeue(e, stamp[e]);
            }
            p = start[e + 1]; // this name is done either way
        }

        var picked = new List<int>();
        while (top.TryDequeue(out int e, out _)) picked.Add(e);
        for (int i = picked.Count - 1; i >= 0; i--)
            if (PathOf(picked[i]) is { } path) found.Add((path, (stamp[picked[i]] & 1) == 1));
        return found;
    }

    bool HasAll(int e, byte[][] keys)
    {
        foreach (var k in keys)
        {
            bool hit = false;
            for (int p = start[e], last = start[e + 1] - k.Length; p <= last && !hit; p++)
            {
                int j = 0;
                while (j < k.Length && Fold[blob[p + j]] == k[j]) j++;
                hit = j == k.Length;
            }
            if (!hit) return false;
        }
        return true;
    }

    // ---------- live changes (watcher) ----------

    int FindChild(int par, string name)
    {
        var ps = parent.AsSpan(0, count);
        for (int i = ps.IndexOf(par); i >= 0;)
        {
            if (stamp[i] >= 0 && Name(i).Equals(name, StringComparison.OrdinalIgnoreCase)) return i;
            int n = ps[(i + 1)..].IndexOf(par);
            i = n < 0 ? -1 : i + 1 + n;
        }
        return -1;
    }

    // ponytail: a cache miss is a linear pass over parent[] (~1 ms per million entries); a child map if events ever pile up.
    int Resolve(string dir)
    {
        dir = dir.TrimEnd('\\');
        if (dirs.TryGetValue(dir, out int i)) return i;
        if (dirs.Count > 4096) dirs.Clear();
        var up = Path.GetDirectoryName(dir);
        if (up == null) i = FindChild(-1, dir); // drive root, "C:"
        else
        {
            int p = Resolve(up);
            i = p < 0 ? -1 : FindChild(p, Path.GetFileName(dir));
        }
        return dirs[dir] = i;
    }

    int Lookup(string path)
    {
        var up = Path.GetDirectoryName(path);
        if (up == null) return -1;
        int p = Resolve(up);
        return p < 0 ? -1 : FindChild(p, Path.GetFileName(path));
    }

    /// New or changed item. Returns the new entry, or -1 if it already existed (date updated) or isn't indexed.
    public int Upsert(string path, bool dir, DateTime utc)
    {
        var up = Path.GetDirectoryName(path);
        int p = up == null ? -1 : Resolve(up);
        var name = Path.GetFileName(path);
        if (p < 0 || IsNoise(name, parent[p] < 0, dir)) return -1;
        int e = FindChild(p, name);
        if (e >= 0) { stamp[e] = Stamp(utc, dir); return -1; }
        dirs.Remove(path.TrimEnd('\\')); // may have been cached as "not indexed"
        return Add(p, name, dir, utc);
    }

    public void Remove(string path)
    {
        int e = Lookup(path);
        if (e < 0) return;
        stamp[e] = -1; // children hide too: PathOf refuses dead folders
        dirs.Clear();
    }

    /// False if `old` isn't indexed (the caller then treats `now` as new).
    // ponytail: the old name stays in the blob as garbage until the next full scan (every boot) compacts it.
    public bool Rename(string old, string now)
    {
        int e = Lookup(old);
        if (e < 0) return false;
        var up = Path.GetDirectoryName(now);
        int p = up == null ? -1 : Resolve(up);
        var name = Path.GetFileName(now);
        int st = stamp[e];
        stamp[e] = -1;
        dirs.Clear();
        if (p < 0 || IsNoise(name, parent[p] < 0, (st & 1) == 1)) return true; // moved out of what we index
        int n = Add(p, name, st);
        var ps = parent.AsSpan(0, count);
        for (int i = 0; i < ps.Length; i++) if (ps[i] == e) ps[i] = n;
        return true;
    }

    // ---------- disk ----------

    const int Magic = 0x31584944; // "DIX1"

    public void Save(string file)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(file)!);
        var tmp = file + ".tmp";
        using (var s = File.Create(tmp))
        {
            s.Write(MemoryMarshal.AsBytes(new[] { Magic, count, blobLen }.AsSpan()));
            s.Write(MemoryMarshal.AsBytes(start.AsSpan(0, count + 1)));
            s.Write(MemoryMarshal.AsBytes(parent.AsSpan(0, count)));
            s.Write(MemoryMarshal.AsBytes(stamp.AsSpan(0, count)));
            s.Write(blob, 0, blobLen);
        }
        File.Move(tmp, file, true);
    }

    public static FileIndex? Load(string file)
    {
        try
        {
            using var s = File.OpenRead(file);
            var h = new int[3];
            s.ReadExactly(MemoryMarshal.AsBytes(h.AsSpan()));
            if (h[0] != Magic) return null;
            var ix = new FileIndex { count = h[1], blobLen = h[2] };
            ix.Fit();
            s.ReadExactly(MemoryMarshal.AsBytes(ix.start.AsSpan(0, ix.count + 1)));
            s.ReadExactly(MemoryMarshal.AsBytes(ix.parent.AsSpan(0, ix.count)));
            s.ReadExactly(MemoryMarshal.AsBytes(ix.stamp.AsSpan(0, ix.count)));
            s.ReadExactly(ix.blob, 0, ix.blobLen);
            ix.Histogram();
            return ix;
        }
        catch { return null; } // missing or damaged: the scan rebuilds it
    }

    // ---------- the live index ----------

    static readonly string FilePath = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "DomGlass", "files.idx");
    static readonly object Gate = new();
    static readonly List<FileSystemWatcher> watchers = new();
    static readonly List<Action<FileIndex>> pending = new(); // changes seen during a scan, replayed on its result
    static FileIndex? current;
    static bool scanning;

    public static bool Ready { get { lock (Gate) return current != null; } }

    public static List<(string Path, bool Dir)> Query(string q, int max)
    {
        lock (Gate) return current?.Find(q, max) ?? new();
    }

    /// Boot: last index from disk (search works at once), watchers, then a fresh scan in the background.
    public static void Start() => Background(() =>
    {
        Serve(Load(FilePath));
        Rescan();
    });

    /// Makes `ix` the live index (if none yet) and starts following the drives' changes.
    public static void Serve(FileIndex? ix)
    {
        lock (Gate) current ??= ix;
        foreach (var d in FixedDrives()) Watch(d);
    }

    static void Background(Action a) => new Thread(() => a()) { IsBackground = true, Priority = ThreadPriority.Lowest }.Start();

    // ponytail: during a rescan the old and new index both live (~2x RAM for that minute); an in-place rescan if it matters.
    static void Rescan()
    {
        lock (Gate) { if (scanning) return; scanning = true; }
        var fresh = Scan();
        lock (Gate)
        {
            foreach (var change in pending) try { change(fresh); } catch { }
            pending.Clear();
            current = fresh;
            scanning = false;
            try { fresh.Save(FilePath); } catch { /* next boot scans again */ }
        }
    }

    static void Apply(Action<FileIndex> change)
    {
        lock (Gate)
        {
            if (current != null) try { change(current); } catch { }
            if (scanning) pending.Add(change);
        }
    }

    static void Watch(string root)
    {
        try
        {
            var w = new FileSystemWatcher(root)
            {
                IncludeSubdirectories = true, InternalBufferSize = 64 * 1024,
                NotifyFilter = NotifyFilters.FileName | NotifyFilters.DirectoryName | NotifyFilters.LastWrite,
            };
            w.Created += (_, e) => Touch(e.FullPath);
            w.Changed += (_, e) => Touch(e.FullPath);
            w.Renamed += (_, e) => Touch(e.FullPath, e.OldFullPath);
            w.Deleted += (_, e) => { if (!NoisyPath(e.FullPath)) Apply(ix => ix.Remove(e.FullPath)); };
            w.Error += (_, _) => Background(Rescan); // buffer overflow: events were lost
            w.EnableRaisingEvents = true;
            watchers.Add(w);
        }
        catch { /* drive without change notifications: it only refreshes at the next boot */ }
    }

    static void Touch(string path, string? old = null)
    {
        try
        {
            FileSystemInfo fi = Directory.Exists(path) ? new DirectoryInfo(path) : new FileInfo(path);
            if (NoisyPath(path) || !fi.Exists || (fi.Attributes & (FileAttributes.Hidden | FileAttributes.System)) != 0)
            {
                if (old != null && !NoisyPath(old)) Apply(ix => ix.Remove(old));
                return;
            }
            bool dir = fi is DirectoryInfo;
            var utc = fi.LastWriteTimeUtc;
            Apply(ix =>
            {
                if (old != null && ix.Rename(old, path)) return;
                int e = ix.Upsert(path, dir, utc);
                if (e >= 0 && dir) ix.ScanTree(e, path); // a folder moved in arrives with its contents
            });
        }
        catch { /* gone again before we looked */ }
    }
}
