//! A game (or any app) in full screen on a monitor: the bar and the dock of that monitor step aside until it leaves.
//! Exclusive and borderless ("windowed fullscreen") both show as a foreground window whose rectangle covers the whole monitor.
//! A maximised window does not: it stops at the work area (the bar's strip) and its frame overhangs by a few px only.

use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId};

use crate::logic::Rect;

/// True when the window rectangle `w` covers all of the monitor `m`.
pub fn covers(w: Rect, m: Rect) -> bool {
    w.l <= m.l && w.t <= m.t && w.r >= m.r && w.b >= m.b
}

/// True when the foreground window covers all of `monitor` and is not the desktop or ours.
// ponytail: polled (bar 500 ms, dock 80 ms); an EVENT_SYSTEM_FOREGROUND hook would make it instant.
pub fn covered(monitor: Rect) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == std::process::id() {
            return false;
        }
        let mut buf = [0u16; 32];
        let n = GetClassNameW(fg, &mut buf).max(0) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        // the desktop (wallpaper) covers every monitor and is not an app
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        covers(Rect { l: r.left, t: r.top, r: r.right, b: r.bottom }, monitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: Rect = Rect { l: 0, t: 0, r: 3440, b: 1440 };

    #[test]
    fn borderless_and_exclusive_full_screen_cover() {
        assert!(covers(MON, MON));
        assert!(covers(Rect { l: -1, t: -1, r: 3441, b: 1441 }, MON));
    }

    #[test]
    fn maximised_window_under_the_bar_does_not() {
        // work area starts under the 34 px bar; the frame overhangs by 8 px
        assert!(!covers(Rect { l: -8, t: 26, r: 3448, b: 1448 }, MON));
        assert!(!covers(Rect { l: 0, t: 0, r: 1720, b: 1440 }, MON));
    }

    #[test]
    fn a_window_on_another_monitor_does_not() {
        let sec = Rect { l: 836, t: -1080, r: 2756, b: 0 };
        assert!(!covers(sec, MON));
        assert!(covers(sec, sec));
    }
}
