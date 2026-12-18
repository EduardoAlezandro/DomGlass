using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32;
using Windows.Devices.Radios;
using Windows.Media.Control;
using Windows.Networking.Connectivity;

namespace DomGlass;

/// Master volume of the default output device (Core Audio).
static class Volume
{
    [ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class MMDeviceEnumerator { }

    [ComImport, Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDeviceEnumerator
    {
        int EnumAudioEndpoints(int flow, int mask, out IntPtr devices);
        [PreserveSig] int GetDefaultAudioEndpoint(int flow, int role, out IMMDevice device);
    }

    [ComImport, Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IMMDevice
    {
        [PreserveSig] int Activate(ref Guid iid, int ctx, IntPtr p, [MarshalAs(UnmanagedType.IUnknown)] out object o);
    }

    // Methods in vtable order; only the last few are used.
    [ComImport, Guid("5CDF2C82-841E-4546-9722-0CF74078229A"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IAudioEndpointVolume
    {
        int RegisterControlChangeNotify(IntPtr n);
        int UnregisterControlChangeNotify(IntPtr n);
        int GetChannelCount(out uint c);
        int SetMasterVolumeLevel(float db, ref Guid ctx);
        int SetMasterVolumeLevelScalar(float v, ref Guid ctx);
        int GetMasterVolumeLevel(out float db);
        int GetMasterVolumeLevelScalar(out float v);
        int SetChannelVolumeLevel(uint c, float db, ref Guid ctx);
        int SetChannelVolumeLevelScalar(uint c, float v, ref Guid ctx);
        int GetChannelVolumeLevel(uint c, out float db);
        int GetChannelVolumeLevelScalar(uint c, out float v);
        int SetMute([MarshalAs(UnmanagedType.Bool)] bool mute, ref Guid ctx);
        int GetMute([MarshalAs(UnmanagedType.Bool)] out bool mute);
    }

    static IAudioEndpointVolume? endpoint;

    /// Re-read the default device (it may have changed since last time, e.g. headphones plugged in).
    public static void Reload()
    {
        endpoint = null;
        try
        {
            var en = (IMMDeviceEnumerator)new MMDeviceEnumerator();
            if (en.GetDefaultAudioEndpoint(0, 1, out var dev) != 0) return; // eRender, eMultimedia
            var iid = typeof(IAudioEndpointVolume).GUID;
            if (dev.Activate(ref iid, 23, IntPtr.Zero, out var o) == 0) endpoint = (IAudioEndpointVolume)o; // CLSCTX_ALL
        }
        catch { /* no audio device */ }
    }

    public static bool Available => endpoint != null;

    public static double Level
    {
        get { if (endpoint == null) return 0; endpoint.GetMasterVolumeLevelScalar(out var v); return v; }
        set { var g = Guid.Empty; endpoint?.SetMasterVolumeLevelScalar((float)Math.Clamp(value, 0, 1), ref g); }
    }

    public static bool Muted
    {
        get { if (endpoint == null) return false; endpoint.GetMute(out var m); return m; }
        set { var g = Guid.Empty; endpoint?.SetMute(value, ref g); }
    }
}

/// External monitor brightness over DDC/CI. Each call talks to the monitor (~40 ms): keep it off the UI thread.
static class Brightness
{
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct PHYSICAL_MONITOR { public IntPtr Handle; [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Desc; }
    [DllImport("dxva2.dll")] static extern bool GetNumberOfPhysicalMonitorsFromHMONITOR(IntPtr hmon, out uint n);
    [DllImport("dxva2.dll")] static extern bool GetPhysicalMonitorsFromHMONITOR(IntPtr hmon, uint n, [Out] PHYSICAL_MONITOR[] arr);
    [DllImport("dxva2.dll")] static extern bool GetMonitorBrightness(IntPtr h, out uint min, out uint cur, out uint max);
    [DllImport("dxva2.dll")] static extern bool SetMonitorBrightness(IntPtr h, uint v);
    [DllImport("dxva2.dll")] static extern bool DestroyPhysicalMonitor(IntPtr h);
    delegate bool MonitorEnumProc(IntPtr hmon, IntPtr hdc, IntPtr rect, IntPtr data);
    [DllImport("user32.dll")] static extern bool EnumDisplayMonitors(IntPtr hdc, IntPtr clip, MonitorEnumProc cb, IntPtr data);

    static readonly object Gate = new();
    static List<(IntPtr Handle, uint Min, uint Max)> monitors = new();

    /// Finds monitors that answer DDC/CI and returns the first one's brightness (0..1), or null if none do.
    public static double? Load()
    {
        lock (Gate)
        {
            foreach (var m in monitors) DestroyPhysicalMonitor(m.Handle);
            monitors = new();
            double? first = null;
            EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, (hmon, _, _, _) =>
            {
                if (!GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, out var n) || n == 0) return true;
                var arr = new PHYSICAL_MONITOR[n];
                if (!GetPhysicalMonitorsFromHMONITOR(hmon, n, arr)) return true;
                foreach (var pm in arr)
                {
                    if (GetMonitorBrightness(pm.Handle, out var min, out var cur, out var max) && max > min)
                    {
                        monitors.Add((pm.Handle, min, max));
                        first ??= (cur - min) / (double)(max - min);
                    }
                    else DestroyPhysicalMonitor(pm.Handle);
                }
                return true;
            }, IntPtr.Zero);
            return first;
        }
    }

    public static void Set(double level)
    {
        lock (Gate)
            foreach (var (h, min, max) in monitors)
                SetMonitorBrightness(h, (uint)Math.Round(min + (max - min) * Math.Clamp(level, 0, 1)));
    }
}

/// Wi-Fi / Bluetooth on-off switches, network name and the "now playing" session (WinRT).
static class Wireless
{
    public static async Task<Radio?> Find(RadioKind kind)
    {
        try
        {
            if (await Radio.RequestAccessAsync() != RadioAccessStatus.Allowed) return null;
            return (await Radio.GetRadiosAsync()).FirstOrDefault(r => r.Kind == kind);
        }
        catch { return null; }
    }

    public static async Task Toggle(Radio r)
    {
        try { await r.SetStateAsync(r.State == RadioState.On ? RadioState.Off : RadioState.On); }
        catch { /* blocked by policy or airplane mode */ }
    }

    public static string? NetworkName()
    {
        try { return NetworkInformation.GetInternetConnectionProfile()?.ProfileName; }
        catch { return null; }
    }
}

static class Media
{
    public static async Task<GlobalSystemMediaTransportControlsSession?> Current()
    {
        try { return (await GlobalSystemMediaTransportControlsSessionManager.RequestAsync()).GetCurrentSession(); }
        catch { return null; }
    }
}

static class DarkMode
{
    const string Key = @"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, string l, uint flags, uint timeout, out IntPtr result);

    public static bool On
    {
        get => Registry.CurrentUser.OpenSubKey(Key)?.GetValue("AppsUseLightTheme") is int v && v == 0;
        set
        {
            using (var k = Registry.CurrentUser.CreateSubKey(Key))
            {
                k.SetValue("AppsUseLightTheme", value ? 0 : 1);
                k.SetValue("SystemUsesLightTheme", value ? 0 : 1);
            }
            // Tell open apps the theme changed (WM_SETTINGCHANGE, "ImmersiveColorSet").
            SendMessageTimeout(new IntPtr(0xFFFF), 0x1A, IntPtr.Zero, "ImmersiveColorSet", 0x2, 200, out _);
        }
    }
}

static class Power
{
    [DllImport("user32.dll")] static extern bool LockWorkStation();
    [DllImport("powrprof.dll")] static extern bool SetSuspendState(bool hibernate, bool force, bool disableWake);

    public static void Lock() => LockWorkStation();
    public static void Sleep() => SetSuspendState(false, false, false);
    public static void Restart() => Shutdown("/r /t 0");
    public static void Off() => Shutdown("/s /t 0");
    static void Shutdown(string args) => Process.Start(new ProcessStartInfo("shutdown", args) { CreateNoWindow = true, UseShellExecute = false });
}
