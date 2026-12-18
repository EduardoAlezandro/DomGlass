//! DomGlass in Rust: the top bar (C#: TopBar + ShellWindow), the dock, the search, the Launchpad and the settings, with rf-glass behind.
//!
//! `domglass [options]`
//!   --monitor x,y     only the monitor holding that point gets a bar and a dock (tests: the secondary monitor)
//!   --seconds n       closes cleanly after n seconds (tests)
//!   --dock-shown      the dock does not hide itself (tests: a screenshot without moving the pointer)
//!   --no-index        no file index (tests); --no-rescan loads the saved one and does not walk the disks
//!   --winkey          the Windows key opens the search (default: on in a normal run with no C# DomGlass running)
//!   --hide-taskbar    hides the Windows taskbar (default: as --winkey; never in a test run)
//! Commands for a running instance or for the exe alone:
//!   --exit | --open search|launchpad|control|notifications|tray|previews|genie|menu|explorer|explorer-new | --startup on|off | --selftest | --restore-taskbar
//!   --open-folder <path>   the folder in the file manager (the command folders open with when DomGlass is the default for them)
//!   --default-explorer on|off   folders and Win+E open in DomGlass, or in the Windows Explorer again (per user, no admin)
//!   --install | --uninstall   the installer's and the uninstaller's window (an exe named DomGlass-Setup.exe is the installer)
//!   --tray-host       DomGlass hosts the tray icons itself (own Shell_TrayWnd; off: the C# DomGlass or explorer owns them)
//! `DOMGLASS_CONFIG_DIR` points the settings and the file index at another folder (tests). Log: %TEMP%\domglass-rs.log

#![windows_subsystem = "windows"]

mod actions;
mod anim;
mod app;
mod bar;
mod control;
mod dock;
mod explorer;
mod fileindex;
mod fullscreen;
mod genie;
mod icons;
mod ipc;
mod launchpad;
mod launcher;
mod logic;
mod lucide;
mod lucide_icons;
mod lucide_sheet;
mod previews;
mod search;
mod settings;
mod settings_win;
mod setup;
mod ui;
mod winkey;
mod media;
mod menu;
mod notif;
mod panel;
mod pop;
mod sys;
mod topbar;
mod tip;
mod tray;
mod draw;
mod winlist;

use std::io::Write;
use std::time::Instant;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, SetTimer, WM_TIMER};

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

fn main() {
    let started = Instant::now();
    let args: Vec<String> = std::env::args().collect();
    let has = |name: &str| args.iter().any(|a| a == name);
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();

    // A run that only asks something of the exe or of a running instance does not need a log or a window.
    if has("--selftest") {
        std::process::exit(if app::selftest() { 0 } else { 1 });
    }
    if let Some(path) = arg("--render-icons") {
        // offscreen, no window and no instance: draws every Lucide icon into a PNG so they can be checked by eye
        let scale = args.iter().position(|a| a == "--render-icons").and_then(|i| args.get(i + 2)).and_then(|s| s.parse().ok()).unwrap_or(2.0);
        std::process::exit(if lucide_sheet::render(&path, scale) { 0 } else { 1 });
    }
    if has("--restore-taskbar") {
        app::taskbar::restore_force();
        return;
    }
    if let Some(v) = arg("--startup") {
        app::startup::set(v == "on", false); // the Run key only: no UAC prompt
        std::process::exit(if app::startup_enabled() == (v == "on") { 0 } else { 1 });
    }
    if has("--exit") {
        ipc::send_exit();
        return;
    }
    if let Some(cmd) = arg("--open").and_then(|s| ipc::Cmd::parse(&s)) {
        ipc::send(cmd);
        return;
    }
    if let Some(v) = arg("--default-explorer") {
        std::process::exit(if explorer::set_default_explorer(v == "on") { 0 } else { 1 });
    }
    // the installer (an exe named ...setup..., or --install) and the uninstaller (what Installed apps runs): a window of their own,
    // never the instance (holding its mutex would keep the installed DomGlass from starting)
    let uninstalling = has("--uninstall");
    let named_setup = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| setup::wants_setup(&n.to_string_lossy()))).unwrap_or(false);
    if uninstalling || has("--install") || named_setup {
        if let Ok(f) = std::fs::File::create(std::env::temp_dir().join("domglass-setup.log")) {
            let _ = log::set_logger(Box::leak(Box::new(FileLog(std::sync::Mutex::new(f)))));
            log::set_max_level(log::LevelFilter::Info);
        }
        let only = arg("--monitor").and_then(|s| logic::parse_point(&s));
        std::process::exit(setup::run(if uninstalling { setup::Mode::Uninstall } else { setup::Mode::Install }, only));
    }
    // a folder opened anywhere in Windows (when folders open in DomGlass): to the running instance, or this one starts and shows it
    let open_folder = arg("--open-folder").map(|p| explorer::folder_arg(&p));
    if let Some(p) = &open_folder
        && ipc::send_folder(p)
    {
        return;
    }
    if !ipc::first_instance() {
        return;
    }

    if let Ok(f) = std::fs::File::create(std::env::temp_dir().join("domglass-rs.log")) {
        let _ = log::set_logger(Box::leak(Box::new(FileLog(std::sync::Mutex::new(f)))));
        log::set_max_level(log::LevelFilter::Info);
    }
    // A panic in the release build aborts: give the taskbar back first.
    std::panic::set_hook(Box::new(|info| {
        log::error!("panic: {info}");
        app::taskbar::restore();
    }));

    let only = arg("--monitor").and_then(|s| logic::parse_point(&s));
    let seconds: Option<u64> = arg("--seconds").and_then(|s| s.parse().ok());
    let test_run = only.is_some() || seconds.is_some() || settings::overridden();
    let csharp = ipc::csharp_running();
    let normal = !test_run && !csharp;
    app::set_opts(app::Opts { only, dock_shown: has("--dock-shown"), taskbar: has("--hide-taskbar") || normal });
    settings::load();
    let tray_host = has("--tray-host");

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if let Err(e) = bar::register_class().and_then(|_| dock::register_class()).and_then(|_| ui::register_popup_class()).and_then(|_| panel::register_class()) {
        log::error!("register class: {e}");
        return;
    }
    app::rebuild();
    // topo: now playing and notifications are read by workers; the tray host is off unless asked for (see tray.rs)
    media::start();
    notif::start();
    if tray_host && let Err(e) = tray::start_host() {
        log::error!("tray host: {e}");
    }
    log::info!("bars and docks on screen {} ms after main", started.elapsed().as_millis());

    launcher::warm();
    search::refresh_apps();
    if !has("--no-index") {
        fileindex::start(!has("--no-rescan"));
    }
    let tid = unsafe { GetCurrentThreadId() };
    ipc::serve(tid);
    explorer::is_default_explorer(); // Win+E reads the cached answer
    if let Some(p) = &open_folder {
        explorer::open_folder(p);
    }
    // the hook also carries Win+E when folders open in DomGlass
    if has("--winkey") || (normal && (settings::win_key_opens_search() || explorer::FOLDERS_HERE.load(std::sync::atomic::Ordering::Relaxed))) {
        winkey::start(tid);
    }

    let mut ticks = 0u32;
    unsafe {
        SetTimer(None, 0, 500, None);
        let mut msg = MSG::default();
        'run: while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.hwnd.is_invalid() {
                if msg.message == WM_TIMER {
                    tray::tick();
                    bar::BARS.with_borrow_mut(|v| v.iter_mut().for_each(bar::Bar::tick));
                    dock::DOCKS.with_borrow_mut(|v| v.iter_mut().for_each(dock::Dock::refresh));
                    ticks += 1;
                    // explorer shows its taskbar again on some events (the Win key, a restart): hide it again every 2 s
                    if ticks % 4 == 0 && app::taskbar_wanted() {
                        app::taskbar::hide();
                    }
                    if seconds.is_some_and(|s| started.elapsed().as_secs() >= s) {
                        break 'run;
                    }
                    continue;
                }
                if msg.message == ipc::WM_OPEN {
                    match msg.wParam.0 {
                        0 => break 'run,
                        n => ipc::Cmd::ALL.get(n - 1).copied().into_iter().for_each(ipc::dispatch),
                    }
                    continue;
                }
            }
            anim::dispatch(&msg);
        }
    }
    previews::close_all();
    launcher::close_all();
    explorer::close_all();
    launchpad::close_all();
    settings_win::close_all();
    genie::close_all();
    tip::close_all();
    menu::close_all();
    dock::close_all();
    panel::close_all();
    tray::stop_host();
    bar::close_all();
    app::taskbar::restore();
    log::info!("closed cleanly");
}
