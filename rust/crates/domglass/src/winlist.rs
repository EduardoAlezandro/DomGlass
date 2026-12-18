//! The windows that would show in Alt+Tab (C#: WindowList) and the Windows taskbar's pins (C#: Pins).

use std::path::PathBuf;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, MAX_PATH};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Interface, PWSTR};

pub struct AppWindow {
    pub hwnd: HWND,
    pub exe: String,
}

/// Every app window on every monitor, in Z order.
pub fn windows() -> Vec<AppWindow> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<AppWindow>) };
        if is_app_window(h) {
            v.push(AppWindow { hwnd: h, exe: exe_of(h) });
        }
        BOOL(1)
    }
    let mut v = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// C#: WindowList.IsAppWindow. Visible, no owner, not a tool window, has a title, not ours, not cloaked.
pub fn is_app_window(h: HWND) -> bool {
    unsafe {
        if h.is_invalid() || !IsWindowVisible(h).as_bool() || GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
            return false;
        }
        if GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 || GetWindowTextLengthW(h) == 0 {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == std::process::id() {
            return false;
        }
        let mut cloaked = 0u32;
        let failed = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_err();
        failed || cloaked == 0
    }
}

/// The window's executable path, or `pid:N` when it cannot be read (C#: WindowList.Exe).
// ponytail: UWP apps all report ApplicationFrameHost.exe and share one icon, as in the C#; resolve the AUMID when that bothers.
pub fn exe_of(h: HWND) -> String {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return format!("pid:{pid}") };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        if ok { String::from_utf16_lossy(&buf[..n as usize]) } else { format!("pid:{pid}") }
    }
}

/// A pinned app: its exe and what a click launches (the .lnk, keeping its arguments).
#[derive(Clone)]
pub struct Pin {
    pub exe: String,
    pub launch: String,
    /// Comes from the Windows taskbar: cannot be unpinned here.
    pub from_taskbar: bool,
}

thread_local! {
    static TASKBAR: std::cell::RefCell<Pins> = const { std::cell::RefCell::new(Pins::new()) };
}

/// The Windows taskbar's pins, then the ones in `settings.json` that the taskbar does not have (C#: Pins.All).
pub fn all_pins() -> Vec<Pin> {
    let mut v = TASKBAR.with_borrow_mut(|p| p.get().to_vec());
    crate::settings::with(|s| {
        for e in &s.pinned {
            if !v.iter().any(|p| p.exe.eq_ignore_ascii_case(e)) {
                v.push(Pin { exe: e.clone(), launch: e.clone(), from_taskbar: false });
            }
        }
    });
    v
}

fn taskbar_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"))
}

/// The Windows taskbar's pins, re-read only when the folder changes (resolving a shortcut goes through COM).
pub struct Pins {
    stamp: Option<std::time::SystemTime>,
    list: Vec<Pin>,
}

impl Pins {
    pub const fn new() -> Pins {
        Pins { stamp: None, list: Vec::new() }
    }

    pub fn get(&mut self) -> &[Pin] {
        let Some(dir) = taskbar_dir() else { return &self.list };
        let stamp = std::fs::metadata(&dir).and_then(|m| m.modified()).ok();
        if stamp.is_some() && stamp == self.stamp {
            return &self.list;
        }
        self.stamp = stamp;
        let mut lnks: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))).collect())
            .unwrap_or_default();
        lnks.sort();
        self.list = lnks
            .into_iter()
            .filter_map(|l| {
                let exe = shortcut_target(&l)?;
                Some(Pin { exe, launch: l.to_string_lossy().into_owned(), from_taskbar: true })
            })
            .collect();
        &self.list
    }
}

pub(crate) fn shortcut_target(lnk: &std::path::Path) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; MAX_PATH as usize];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
    }
}
