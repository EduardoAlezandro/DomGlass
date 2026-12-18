using System.Runtime.InteropServices;

namespace DomGlass;

/// Tapping the Windows key alone opens DomGlass's search instead of Start.
/// Win+anything (Win+E, Win+D...) still goes to Windows untouched.
static class WinKey
{
    [StructLayout(LayoutKind.Sequential)]
    struct KBDLLHOOKSTRUCT { public uint vkCode, scanCode, flags, time; public IntPtr extra; }

    [StructLayout(LayoutKind.Sequential)]
    struct MSG { public IntPtr hwnd; public uint message; public IntPtr wParam, lParam; public uint time; public int x, y; public uint priv; }

    delegate IntPtr HookProc(int code, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern IntPtr SetWindowsHookEx(int id, HookProc fn, IntPtr mod, uint thread);
    [DllImport("user32.dll")] static extern IntPtr CallNextHookEx(IntPtr h, int code, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern int GetMessage(out MSG m, IntPtr h, uint min, uint max);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] static extern IntPtr GetModuleHandle(string? name);

    static readonly HookProc Proc = Callback; // field keeps the delegate alive for the native hook
    static Action? onTap;
    static bool winDown, comboUsed;

    /// The hook gets its own thread and message loop, so a busy UI thread never delays typing system-wide.
    public static void Start(Action tapped)
    {
        onTap = tapped;
        new Thread(() =>
        {
            SetWindowsHookEx(13, Proc, GetModuleHandle(null), 0); // WH_KEYBOARD_LL
            while (GetMessage(out _, IntPtr.Zero, 0, 0) > 0) { }
        }) { IsBackground = true, Name = "DomGlass.WinKey" }.Start();
    }

    static IntPtr Callback(int code, IntPtr w, IntPtr l)
    {
        if (code >= 0)
        {
            var k = Marshal.PtrToStructure<KBDLLHOOKSTRUCT>(l);
            bool injected = (k.flags & 0x10) != 0;
            bool down = w == 0x100 || w == 0x104; // WM_KEYDOWN, WM_SYSKEYDOWN
            if (!injected)
            {
                if (k.vkCode is 0x5B or 0x5C) // LWin, RWin
                {
                    if (down && !winDown) { winDown = true; comboUsed = false; }
                    else if (!down)
                    {
                        if (winDown && !comboUsed && App.Config.WinKeyOpensSearch)
                        {
                            // A "used" unassigned key between Win down/up makes Windows skip opening Start.
                            Native.keybd_event(0xE8, 0, 0, UIntPtr.Zero);
                            Native.keybd_event(0xE8, 0, 2, UIntPtr.Zero);
                            onTap?.Invoke();
                        }
                        winDown = false;
                    }
                }
                else if (down && winDown) comboUsed = true;
            }
        }
        return CallNextHookEx(IntPtr.Zero, code, w, l);
    }
}
