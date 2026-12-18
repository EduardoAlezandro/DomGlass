//! DomGlass in Rust. Today: the top bar (C#: TopBar + ShellWindow) with rf-glass behind it.
//!
//! `domglass [--monitor x,y] [--seconds n]`
//!   --monitor x,y  only the monitor holding that point gets a bar (tests: the secondary monitor)
//!   --seconds n    closes cleanly after n seconds (tests)
//!   --dock-shown   the dock does not hide itself (tests: a screenshot without moving the pointer)
//! Log: %TEMP%\domglass-rs.log

#![windows_subsystem = "windows"]

mod bar;
mod dock;
mod logic;
mod winlist;

use std::io::Write;
use std::time::Instant;

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, SetTimer, TranslateMessage, WM_TIMER};
use windows::core::BOOL;

use logic::Rect;

struct FileLog(std::sync::Mutex<std::fs::File>);

impl log::Log for FileLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata())
            && let Ok(mut f) = self.0.lock()
        {
            let _ = writeln!(f, "[{} {}] {}", r.level(), r.target(), r.args());
        }
    }
    fn flush(&self) {}
}

fn monitors() -> Vec<(Rect, HMONITOR, f32)> {
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(lp.0 as *mut Vec<(Rect, HMONITOR, f32)>);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(h, &mut mi).as_bool() {
                let r = mi.rcMonitor;
                let (mut dx, mut dy) = (96u32, 96u32);
                let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
                v.push((Rect { l: r.left, t: r.top, r: r.right, b: r.bottom }, h, dx as f32 / 96.0));
            }
        }
        BOOL(1)
    }
    let mut v = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn main() {
    let started = Instant::now();
    if let Ok(f) = std::fs::File::create(std::env::temp_dir().join("domglass-rs.log")) {
        let _ = log::set_logger(Box::leak(Box::new(FileLog(std::sync::Mutex::new(f)))));
        log::set_max_level(log::LevelFilter::Info);
    }
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let only = arg("--monitor").and_then(|s| logic::parse_point(&s));
    let dock_shown = args.iter().any(|a| a == "--dock-shown");
    let seconds: Option<u64> = arg("--seconds").and_then(|s| s.parse().ok());

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if let Err(e) = bar::register_class().and_then(|_| dock::register_class()) {
        log::error!("register class: {e}");
        return;
    }
    let mons = monitors();
    let rects: Vec<Rect> = mons.iter().map(|m| m.0).collect();
    for i in logic::chosen(&rects, only) {
        let (r, h, s) = mons[i];
        match bar::Bar::open(r, h, s) {
            Ok(b) => bar::BARS.with_borrow_mut(|v| v.push(b)),
            Err(e) => log::error!("bar on {r:?}: {e}"),
        }
        match dock::Dock::open(r, s, dock_shown) {
            Ok(d) => dock::DOCKS.with_borrow_mut(|v| v.push(d)),
            Err(e) => log::error!("dock on {r:?}: {e}"),
        }
    }
    log::info!("bars and docks on screen {} ms after main", started.elapsed().as_millis());

    unsafe {
        SetTimer(None, 0, 500, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
                bar::BARS.with_borrow_mut(|v| v.iter_mut().for_each(bar::Bar::tick));
                dock::DOCKS.with_borrow_mut(|v| v.iter_mut().for_each(dock::Dock::refresh));
                if seconds.is_some_and(|s| started.elapsed().as_secs() >= s) {
                    break;
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    dock::close_all();
    bar::close_all();
    log::info!("closed cleanly");
}
