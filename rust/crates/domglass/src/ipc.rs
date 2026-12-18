//! One instance, and the commands it takes from outside (C#: App.Main): `--exit` and `--open <panel>` signal named events of the
//! running instance, whose waiter thread turns them into a thread message for the UI thread. The names carry `Rs` so the Rust
//! instance and the C# one can run side by side while the port is tested: neither answers the other's `--exit` or `--open`.

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
use windows::core::HSTRING;

/// Posted to the UI thread: `wParam` 0 = exit, `n` = panel `n - 1`.
pub const WM_OPEN: u32 = WM_APP + 10;

/// A panel `--open` can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    Search,
    Launchpad,
    Control,
    Notifications,
    Tray,
    Previews,
    /// demo of the genie: the first window on a dock's monitor goes into its icon and comes back
    Genie,
    /// the bar's menu, at the left of the first bar
    Menu,
    /// the file manager
    Explorer,
    /// the folders queued by `--open-folder` (see [`send_folder`])
    Folder,
    /// Win+E: the file manager in the user's folder, a new tab when it is open
    ExplorerNew,
}

impl Cmd {
    pub const ALL: [Cmd; 11] = [
        Cmd::Search,
        Cmd::Launchpad,
        Cmd::Control,
        Cmd::Notifications,
        Cmd::Tray,
        Cmd::Previews,
        Cmd::Genie,
        Cmd::Menu,
        Cmd::Explorer,
        Cmd::Folder,
        Cmd::ExplorerNew,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Cmd::Search => "search",
            Cmd::Launchpad => "launchpad",
            Cmd::Control => "control",
            Cmd::Notifications => "notifications",
            Cmd::Tray => "tray",
            Cmd::Previews => "previews",
            Cmd::Genie => "genie",
            Cmd::Menu => "menu",
            Cmd::Explorer => "explorer",
            Cmd::Folder => "folder",
            Cmd::ExplorerNew => "explorer-new",
        }
    }

    pub fn parse(s: &str) -> Option<Cmd> {
        Cmd::ALL.into_iter().find(|c| c.name() == s)
    }

    fn event(self) -> String {
        ns(&format!("DomGlass.Rs.Open.{}", self.name()))
    }
}

/// Runs a command on the UI thread.
pub fn dispatch(c: Cmd) {
    match c {
        Cmd::Search => crate::launcher::toggle(),
        Cmd::Launchpad => crate::launchpad::toggle(),
        Cmd::Previews => crate::dock::peek(),
        Cmd::Genie => crate::dock::genie_demo(),
        Cmd::Menu => crate::bar::menu_demo(),
        Cmd::Explorer => crate::explorer::toggle(),
        Cmd::Folder => take_folders().iter().for_each(|f| crate::explorer::open_folder(f)),
        Cmd::ExplorerNew => crate::explorer::open_new(),
        Cmd::Control | Cmd::Notifications | Cmd::Tray => crate::bar::open_panel(c.name()),
    }
}

const EXIT_EVENT: &str = "DomGlass.Rs.Exit";
const MUTEX: &str = "DomGlass.Rs.SingleInstance";

/// `DOMGLASS_INSTANCE=<name>` gives a test run its own mutex and events, so it runs beside the instance in use and `--exit` /
/// `--open` with the same variable reach only it.
fn ns(name: &str) -> String {
    match std::env::var("DOMGLASS_INSTANCE") {
        Ok(s) if !s.is_empty() => format!("{name}.{s}"),
        _ => name.to_string(),
    }
}

/// True for the first instance (the mutex stays held until the process ends); false when another one is running.
pub fn first_instance() -> bool {
    unsafe {
        match CreateMutexW(None, true, &HSTRING::from(ns(MUTEX))) {
            // the handle has no Drop: the mutex stays held for the life of the process
            Ok(_) => windows::Win32::Foundation::GetLastError() != windows::Win32::Foundation::ERROR_ALREADY_EXISTS,
            Err(_) => true,
        }
    }
}

/// Is a DomGlass (this build's single instance) running? The installer waits on it to close before replacing the exe.
pub fn instance_running() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(ns(MUTEX))).is_ok() }
}

/// Is the C# DomGlass running? Two shells would fight over the Windows key and the taskbar, so the Rust one leaves those alone.
pub fn csharp_running() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from("DomGlass.SingleInstance")).is_ok() } // SYNCHRONIZE
}

fn signal(name: &str) -> bool {
    unsafe {
        match OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(name)) {
            Ok(h) => SetEvent(h).is_ok(),
            Err(_) => false,
        }
    }
}

/// `--exit`: asks the running instance to close cleanly.
pub fn send_exit() -> bool {
    signal(&ns(EXIT_EVENT))
}

/// The queue `--open-folder` writes for the running instance (a file, since an event carries no path).
fn folder_queue() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("{}.txt", ns("DomGlass.Rs.Folders")))
}

/// `--open-folder <path>`: hands the folder to the running instance. False when none runs (nothing is written then).
pub fn send_folder(path: &str) -> bool {
    use std::io::Write;
    if unsafe { OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(Cmd::Folder.event())) }.is_err() {
        return false;
    }
    let ok = std::fs::OpenOptions::new().create(true).append(true).open(folder_queue()).and_then(|mut f| writeln!(f, "{path}")).is_ok();
    ok && send(Cmd::Folder)
}

/// The queued folders, oldest first; the queue is emptied (renamed away first, so a writer meanwhile starts a fresh one).
fn take_folders() -> Vec<String> {
    let q = folder_queue();
    let taken = q.with_extension("taking");
    if std::fs::rename(&q, &taken).is_err() {
        return Vec::new();
    }
    let text = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    parse_queue(&text)
}

/// One folder per line, blank lines ignored.
pub fn parse_queue(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// `--open <panel>`: asks the running instance to show a panel.
pub fn send(c: Cmd) -> bool {
    signal(&c.event())
}

/// The waiter thread: blocks on the events and posts what it hears to the UI thread `tid`.
pub fn serve(tid: u32) {
    let names: Vec<String> = std::iter::once(ns(EXIT_EVENT)).chain(Cmd::ALL.iter().map(|c| c.event())).collect();
    let mut handles: Vec<isize> = Vec::new();
    for n in &names {
        match unsafe { CreateEventW(None, false, false, &HSTRING::from(n.as_str())) } {
            Ok(h) => handles.push(h.0 as isize),
            Err(e) => {
                log::warn!("ipc: event {n}: {e}");
                return;
            }
        }
    }
    let _ = std::thread::Builder::new().name("DomGlass.Ipc".into()).spawn(move || {
        let hs: Vec<HANDLE> = handles.iter().map(|&h| HANDLE(h as *mut _)).collect();
        loop {
            let r = unsafe { WaitForMultipleObjects(&hs, false, INFINITE) };
            let i = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if i >= hs.len() {
                break;
            }
            unsafe {
                let _ = PostThreadMessageW(tid, WM_OPEN, windows::Win32::Foundation::WPARAM(i), windows::Win32::Foundation::LPARAM(0));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_panel_name_round_trips() {
        for c in Cmd::ALL {
            assert_eq!(Cmd::parse(c.name()), Some(c));
        }
        assert_eq!(Cmd::parse(""), None);
        assert_eq!(Cmd::ALL.len(), 11);
        assert_eq!(parse_queue("C:\\a\r\n\r\n  D:\\b c  \n"), ["C:\\a", "D:\\b c"]);
    }

    #[test]
    fn rust_and_csharp_instances_do_not_share_names() {
        assert!(Cmd::Search.event().starts_with("DomGlass.Rs.Open."));
        assert_ne!(MUTEX, "DomGlass.SingleInstance");
    }

    #[test]
    fn signalling_nobody_is_not_an_error() {
        assert!(!signal("DomGlass.Rs.Test.Nobody.Listens"));
    }
}
