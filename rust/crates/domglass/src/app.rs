//! The life of the shell (C#: App.cs): which monitors get a bar and a dock, hiding the Windows taskbar and giving it back, starting
//! with Windows, applying saved settings, and `--selftest`.

use std::cell::Cell;
use std::sync::atomic::{AtomicI32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{ABM_GETSTATE, ABM_SETSTATE, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId, IsWindowVisible, SW_HIDE, SW_SHOW, ShowWindow};
use windows::core::{BOOL, HSTRING, w};

use crate::logic::Rect;
use crate::settings;

// ------------------------------------------------------------------ monitors

pub struct Mon {
    pub rect: Rect,
    pub hmon: HMONITOR,
    pub scale: f32,
    pub primary: bool,
}

pub fn monitors() -> Vec<Mon> {
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(lp.0 as *mut Vec<Mon>);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(h, &mut mi).as_bool() {
                let r = mi.rcMonitor;
                let (mut dx, mut dy) = (96u32, 96u32);
                let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
                v.push(Mon { rect: Rect { l: r.left, t: r.top, r: r.right, b: r.bottom }, hmon: h, scale: dx as f32 / 96.0, primary: mi.dwFlags & 1 != 0 });
            }
        }
        BOOL(1)
    }
    let mut v: Vec<Mon> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// What the command line decided for this run.
#[derive(Clone, Copy, Default)]
pub struct Opts {
    /// `--monitor x,y`: only the monitor holding that point (tests on the secondary monitor); settings do not choose then.
    pub only: Option<(i32, i32)>,
    /// `--dock-shown`: the dock does not hide itself (tests: a screenshot without moving the pointer).
    pub dock_shown: bool,
    /// The Windows taskbar may be hidden (a normal run with no C# DomGlass, or `--hide-taskbar`).
    pub taskbar: bool,
}

thread_local! {
    static OPTS: Cell<Opts> = const { Cell::new(Opts { only: None, dock_shown: false, taskbar: false }) };
}

/// `--monitor x,y`: the one monitor of a test run.
pub fn only_monitor() -> Option<(i32, i32)> {
    OPTS.get().only
}

/// Whether this run hides the Windows taskbar.
pub fn taskbar_wanted() -> bool {
    OPTS.get().taskbar
}

pub fn set_opts(o: Opts) {
    OPTS.set(o);
}

/// Which monitors (by index) get the bar and the dock: all or the one chosen by `--monitor`, else what the settings say; the primary
/// monitor keeps a bar when none is marked, so the settings stay reachable (C#: App.Rebuild).
pub fn choose(mons: &[(Rect, bool)], only: Option<(i32, i32)>, cfg: &settings::Settings) -> Vec<(usize, bool, bool)> {
    if let Some(p) = only {
        return (0..mons.len()).filter(|&i| mons[i].0.contains(p.0, p.1)).map(|i| (i, true, true)).collect();
    }
    let keys: Vec<String> = mons.iter().map(|m| settings::key(m.0.l, m.0.t, m.0.r, m.0.b)).collect();
    let any_bar = (0..mons.len()).any(|i| settings::shows(&cfg.bar_monitors, &keys[i], mons[i].1));
    (0..mons.len())
        .map(|i| (i, settings::shows(&cfg.bar_monitors, &keys[i], mons[i].1) || (!any_bar && mons[i].1), settings::shows(&cfg.dock_monitors, &keys[i], mons[i].1)))
        .filter(|m| m.1 || m.2)
        .collect()
}

/// Closes and reopens every bar and dock for the current settings and applies the taskbar choice.
pub fn rebuild() {
    crate::dock::close_all();
    crate::bar::close_all();
    let o = OPTS.get();
    let cfg = settings::get();
    let mons = monitors();
    let layout: Vec<(Rect, bool)> = mons.iter().map(|m| (m.rect, m.primary)).collect();
    for (i, bar, dock) in choose(&layout, o.only, &cfg) {
        let m = &mons[i];
        if bar {
            match crate::bar::Bar::open(m.rect, m.hmon, m.scale) {
                Ok(b) => crate::bar::BARS.with_borrow_mut(|v| v.push(b)),
                Err(e) => log::error!("bar on {:?}: {e}", m.rect),
            }
        }
        if dock {
            match crate::dock::Dock::open(m.rect, m.scale, o.dock_shown) {
                Ok(d) => crate::dock::DOCKS.with_borrow_mut(|v| v.push(d)),
                Err(e) => log::error!("dock on {:?}: {e}", m.rect),
            }
        }
    }
    apply_glass(&cfg);
    if o.taskbar && cfg.hide_taskbar {
        taskbar::hide();
    } else {
        taskbar::restore();
    }
}

/// How dark the glass is: the C# slider (0 to 90 %, 10 by default) mapped onto rf-glass's density, whose shipped look is 0.5.
pub fn tint_for(glass_opacity: i32) -> f32 {
    let g = glass_opacity.clamp(0, 90) as f32;
    if g <= 10.0 { 0.5 * g / 10.0 } else { 0.5 + (g - 10.0) / 80.0 * 0.5 }
}

pub fn apply_glass(cfg: &settings::Settings) {
    rf_glass::set_tint_opacity_override(Some(tint_for(cfg.glass_opacity)));
}

/// The settings window's Salvar: keeps the settings, starts or stops starting with Windows, and rebuilds the shell.
pub fn save_settings(s: settings::Settings, startup: bool) {
    settings::replace(s, true);
    startup::set(startup, true);
    rebuild();
}

// ------------------------------------------------------------------ the Windows taskbar

/// Hides the taskbar(s) while DomGlass runs and puts them back on exit (C#: Taskbar). Never in a test run (see `Opts::taskbar`).
pub mod taskbar {
    use super::*;

    /// ABM_GETSTATE of the taskbar before we touched it; -1 = not touched.
    static ORIGINAL: AtomicI32 = AtomicI32::new(-1);

    /// Explorer's main taskbar. Not FindWindow: a tray host of our own may own a Shell_TrayWnd in this very process.
    fn main_window() -> HWND {
        let mut h = HWND::default();
        loop {
            h = unsafe { FindWindowExW(None, Some(h), w!("Shell_TrayWnd"), None) }.unwrap_or_default();
            if h.is_invalid() {
                return h;
            }
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            if pid != std::process::id() {
                return h;
            }
        }
    }

    fn all() -> Vec<HWND> {
        let mut v = Vec::new();
        let m = main_window();
        if !m.is_invalid() {
            v.push(m);
        }
        let mut s = HWND::default();
        while let Ok(h) = unsafe { FindWindowExW(None, Some(s), w!("Shell_SecondaryTrayWnd"), None) } {
            v.push(h);
            s = h;
        }
        v
    }

    fn abd(lparam: isize) -> APPBARDATA {
        APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: main_window(), lParam: LPARAM(lparam), ..Default::default() }
    }

    pub fn hide() {
        if ORIGINAL.load(Ordering::Relaxed) < 0 {
            // autohide first, so the hidden taskbar stops reserving screen space
            let mut a = abd(0);
            let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut a) } as i32;
            ORIGINAL.store(state.max(0), Ordering::Relaxed);
            let mut a = abd(1); // ABS_AUTOHIDE
            unsafe { SHAppBarMessage(ABM_SETSTATE, &mut a) };
        }
        for h in all() {
            if unsafe { IsWindowVisible(h) }.as_bool() {
                unsafe {
                    let _ = ShowWindow(h, SW_HIDE);
                }
            }
        }
    }

    pub fn restore() {
        let state = ORIGINAL.swap(-1, Ordering::Relaxed);
        if state < 0 {
            return;
        }
        let mut a = abd(state as isize);
        unsafe { SHAppBarMessage(ABM_SETSTATE, &mut a) };
        show_all();
    }

    fn show_all() {
        for h in all() {
            unsafe {
                let _ = ShowWindow(h, SW_SHOW);
            }
        }
    }

    /// `--restore-taskbar`: gives the taskbar back after a forced kill left it hidden (the autohide flag is cleared too).
    pub fn restore_force() {
        let mut a = abd(0);
        unsafe { SHAppBarMessage(ABM_SETSTATE, &mut a) };
        show_all();
    }
}

// ------------------------------------------------------------------ start with Windows

/// Start with Windows (C#: Startup). The Run key is always written: it needs no admin, so it cannot fail. On top of it, a Task
/// Scheduler logon task (one UAC prompt) starts DomGlass when the user logs on, before the other apps. Both firing is fine: the
/// single-instance mutex drops the second. A test run (`DOMGLASS_CONFIG_DIR` set) touches neither.
pub mod startup {
    use super::*;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const NAME: &str = "DomGlass";

    fn exe() -> String {
        std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// The Run value for an exe: quoted, so a path with spaces starts, and hosting the tray (started by Windows, nothing else
    /// would pass the flag, and the tray icons would stay with the hidden taskbar).
    pub fn run_value(exe: &str) -> String {
        format!("\"{exe}\" --tray-host")
    }

    fn has_run_key() -> bool {
        let mut buf = [0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN), &HSTRING::from(NAME), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
        ok.is_ok() && String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]).to_lowercase().contains(&exe().to_lowercase())
    }

    fn schtasks(args: &[&str]) -> i32 {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("schtasks.exe").args(args).creation_flags(0x0800_0000).status().ok().and_then(|s| s.code()).unwrap_or(-1)
    }

    fn has_task() -> bool {
        schtasks(&["/query", "/tn", NAME]) == 0
    }

    pub fn enabled() -> bool {
        !settings::overridden() && (has_run_key() || has_task())
    }

    /// `with_task`: also create the logon task (asks UAC). `--startup on` skips it: no prompt.
    pub fn set(on: bool, with_task: bool) {
        if settings::overridden() {
            log::info!("startup: test run, the registry and the scheduler stay as they are");
            return;
        }
        unsafe {
            if on {
                let v: Vec<u16> = run_value(&exe()).encode_utf16().chain(std::iter::once(0)).collect();
                let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN), &HSTRING::from(NAME), REG_SZ.0, Some(v.as_ptr() as *const _), (v.len() * 2) as u32);
            } else {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN), &HSTRING::from(NAME));
            }
        }
        let task = has_task();
        let task = if on && !task && with_task {
            create_task()
        } else if !on && task {
            elevated_schtasks(&format!("/delete /tn {NAME} /f")) != 0
        } else {
            task
        };
        log::info!("startup: {}; Run key {}, logon task {}", if on { "on" } else { "off" }, if has_run_key() { "written" } else { "absent" }, if task { "present" } else { "absent" });
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
    }

    /// The logon task: this user only, no delay, priority 4 (the default 7 starts late), runs without elevation, never killed for
    /// running long or on battery.
    pub fn task_xml(user: &str, exe: &str) -> String {
        let (user, exe) = (xml_escape(user), xml_escape(exe));
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n  \
             <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>\n  \
             <Principals><Principal id=\"Author\"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>\n  \
             <Settings>\n    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n    \
             <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n    \
             <ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority>\n  </Settings>\n  \
             <Actions Context=\"Author\"><Exec><Command>{exe}</Command><Arguments>--tray-host</Arguments></Exec></Actions>\n</Task>\n"
        )
    }

    fn create_task() -> bool {
        let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
        let file = std::env::temp_dir().join("DomGlass-task.xml");
        let mut bytes: Vec<u8> = vec![0xFF, 0xFE]; // UTF-16 LE with a BOM, as the scheduler wants
        bytes.extend(task_xml(&user, &exe()).encode_utf16().flat_map(|u| u.to_le_bytes()));
        if std::fs::write(&file, bytes).is_err() {
            return false;
        }
        let ok = elevated_schtasks(&format!("/create /tn {NAME} /xml \"{}\" /f", file.display())) == 0 && has_task();
        let _ = std::fs::remove_file(&file);
        ok
    }

    /// schtasks through UAC (needed to create or delete the logon task). The exit code, -1 when declined or failed.
    fn elevated_schtasks(args: &str) -> i32 {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
        use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let (verb, file, params) = (HSTRING::from("runas"), HSTRING::from("schtasks.exe"), HSTRING::from(args));
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: windows::core::PCWSTR(verb.as_ptr()),
            lpFile: windows::core::PCWSTR(file.as_ptr()),
            lpParameters: windows::core::PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        unsafe {
            if ShellExecuteExW(&mut sei).is_err() || sei.hProcess.is_invalid() {
                return -1; // UAC declined
            }
            let _ = WaitForSingleObject(sei.hProcess, 15_000);
            let mut code = 0u32;
            let got = GetExitCodeProcess(sei.hProcess, &mut code).is_ok();
            let _ = CloseHandle(sei.hProcess);
            if got && code != 259 { code as i32 } else { -1 } // 259 = STILL_ACTIVE
        }
    }
}

pub fn startup_enabled() -> bool {
    startup::enabled()
}


// ------------------------------------------------------------------ --selftest

/// `--selftest`: the pure logic of the dock, the monitors, the search and the file index (exit code 0 = ok). The unit tests cover the
/// same ground with more cases; this is the C# command, kept for a quick check of a built exe.
pub fn selftest() -> bool {
    use crate::{fileindex::FileIndex, logic, search};
    let s = |v: &[&str]| -> Vec<String> { v.iter().map(|x| x.to_string()).collect() };
    let names = |g: Vec<(String, bool)>| -> Vec<String> { g.into_iter().map(|x| x.0).collect() };
    let mut ok = true;
    let mut check = |name: &str, pass: bool| {
        if !pass {
            log::error!("selftest: {name}: FAIL");
        }
        ok &= pass;
    };
    check("groups", names(logic::groups(&s(&[r"C:\a.exe", r"C:\b.exe"]), &s(&[r"c:\B.EXE", r"C:\c.exe", r"C:\c.exe", r"C:\d.exe"]), &[])) == s(&[r"C:\a.exe", r"C:\b.exe", r"C:\c.exe", r"C:\d.exe"]));
    check("saved order", names(logic::groups(&s(&["a.exe"]), &s(&["c.exe", "d.exe", "e.exe"]), &s(&["D.exe", "a.exe"]))) == s(&["d.exe", "a.exe", "c.exe", "e.exe"]));
    check("sort_by", settings::sort_by(s(&["b", "x", "a", "y"]), |k| k.clone(), &s(&["A", "b"])) == s(&["a", "b", "x", "y"]));
    check("focus order", names(logic::groups(&[], &s(&["y.exe", "x.exe"]), &s(&["x.exe", "y.exe"]))) == s(&["x.exe", "y.exe"]));
    check("shows", settings::shows(&None, "k", true) && !settings::shows(&None, "k", false) && settings::shows(&Some(s(&["k"])), "k", false) && !settings::shows(&Some(vec![]), "k", true));
    let apps = [("Microsoft Edge".to_string(), "e".to_string()), ("Visual Studio Code".to_string(), "v".to_string()), ("Code Helper".to_string(), "h".to_string())];
    check("rank", search::rank(&apps, "code").iter().map(|a| a.1.as_str()).collect::<Vec<_>>() == ["h", "v"] && search::rank(&apps[1..2], "vsc").len() == 1);
    check("calc", search::calc("12*3+4").as_deref() == Some("40") && search::calc("7/2").as_deref() == Some("3,5") && search::calc("1,5 * 2").as_deref() == Some("3") && search::calc("2026").is_none() && search::calc("abc").is_none());
    check("preview fit", crate::previews::fit(1920, 1080, 216.0, 136.0) == (216.0, 121.0) && crate::previews::fit(800, 1600, 216.0, 136.0) == (68.0, 136.0) && crate::previews::fit(0, 0, 216.0, 136.0) == (0.0, 0.0));
    check("settings json", serde_json::to_string(&settings::Settings::default()).is_ok_and(|j| j.contains("GlassOpacity")));
    let mut ix = FileIndex::new();
    let c = ix.add(-1, "C:", true, 0);
    let docs = ix.add(c, "Documentos", true, 0);
    ix.add(docs, "Relatório Final.docx", false, 100);
    ix.add(docs, "relatorio final v2.docx", false, 200);
    ix.trim();
    check("file index", ix.find("RELATÓRIO final", 10).iter().map(|r| r.0.as_str()).collect::<Vec<_>>() == [r"C:\Documentos\relatorio final v2.docx", r"C:\Documentos\Relatório Final.docx"]);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(l: i32, t: i32, rr: i32, b: i32) -> Rect {
        Rect { l, t, r: rr, b }
    }

    #[test]
    fn selftest_passes() {
        assert!(selftest());
    }

    #[test]
    fn monitors_come_from_the_settings_and_the_primary_keeps_a_bar() {
        let mons = [(r(0, 0, 3440, 1440), true), (r(836, -1080, 2756, 0), false)];
        let mut cfg = settings::Settings::default();
        // nothing saved: the primary only, with bar and dock
        assert_eq!(choose(&mons, None, &cfg), [(0, true, true)]);
        // bar on the secondary only, dock on both: the primary is not forced a bar
        cfg.bar_monitors = Some(vec!["1920x1080@836,-1080".into()]);
        cfg.dock_monitors = Some(vec!["3440x1440@0,0".into(), "1920x1080@836,-1080".into()]);
        assert_eq!(choose(&mons, None, &cfg), [(0, false, true), (1, true, true)]);
        // no bar marked anywhere: the primary keeps its bar so the settings stay reachable
        cfg.bar_monitors = Some(vec![]);
        cfg.dock_monitors = Some(vec![]);
        assert_eq!(choose(&mons, None, &cfg), [(0, true, false)]);
        // --monitor wins over the settings
        assert_eq!(choose(&mons, Some((1000, -500)), &cfg), [(1, true, true)]);
        assert!(choose(&mons, Some((-9000, 0)), &cfg).is_empty());
    }

    #[test]
    fn glass_slider_maps_onto_the_shipped_midpoint() {
        assert_eq!(tint_for(0), 0.0);
        assert_eq!(tint_for(10), 0.5, "the C# default is the shipped look");
        assert_eq!(tint_for(90), 1.0);
        assert!(tint_for(5) < tint_for(10) && tint_for(10) < tint_for(50));
        assert_eq!(tint_for(500), 1.0);
    }

    #[test]
    fn the_run_value_is_quoted_and_the_task_is_escaped() {
        assert_eq!(startup::run_value(r"C:\Program Files\DomGlass\domglass.exe"), r#""C:\Program Files\DomGlass\domglass.exe" --tray-host"#);
        let x = startup::task_xml(r"PC\Ana & Co", r"C:\a<b>\domglass.exe");
        assert!(x.contains("PC\\Ana &amp; Co") && x.contains("a&lt;b&gt;") && x.contains("<Priority>4</Priority>") && x.contains("<LogonTrigger>"));
    }

    #[test]
    fn a_test_run_never_touches_the_registry() {
        // DOMGLASS_CONFIG_DIR is set by the tests that need it; here the contract is only that `enabled` is false when overridden
        if settings::overridden() {
            assert!(!startup::enabled());
        }
    }
}
