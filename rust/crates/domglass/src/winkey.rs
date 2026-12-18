//! Tapping the Windows key alone opens DomGlass's search instead of Start (C#: WinKey.cs). Win+anything (Win+D, Win+R...) still goes
//! to Windows untouched (Win+E too, unless folders open in DomGlass: then it opens DomGlass's file manager), and Ctrl+Esc opens Start (Esc without the Win key is not ours). A low-level keyboard hook on its own thread
//! with its own message loop, so a busy UI thread never delays typing system-wide.
//!
//! Off unless asked for (`--winkey`) or in a normal run with no C# DomGlass around: two hooks on one key would fight.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, keybd_event};
use windows::Win32::UI::WindowsAndMessaging::{CallNextHookEx, GetMessageW, KBDLLHOOKSTRUCT, MSG, PostThreadMessageW, SetWindowsHookExW, WH_KEYBOARD_LL};

use crate::ipc::{Cmd, WM_OPEN};

static UI_THREAD: AtomicU32 = AtomicU32::new(0);
static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static COMBO_USED: AtomicBool = AtomicBool::new(false);
/// E is down from a Win+E we took (its repeats are not new presses).
static E_HELD: AtomicBool = AtomicBool::new(false);

const LLKHF_INJECTED: u32 = 0x10;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
const VK_E: u32 = 0x45;

/// What a key event does to the tap state. Returns true when the Windows key was released with nothing pressed in between.
pub fn step(win_down: &mut bool, combo_used: &mut bool, vk: u32, down: bool, injected: bool) -> bool {
    if injected {
        return false;
    }
    if vk == VK_LWIN || vk == VK_RWIN {
        if down && !*win_down {
            *win_down = true;
            *combo_used = false;
        } else if !down {
            let tap = *win_down && !*combo_used;
            *win_down = false;
            return tap;
        }
    } else if down && *win_down {
        *combo_used = true;
    }
    false
}

pub fn start(ui_thread: u32) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return; // one hook (Settings turning Win+E on starts it if launch did not)
    }
    UI_THREAD.store(ui_thread, Ordering::Relaxed);
    let _ = std::thread::Builder::new().name("DomGlass.WinKey".into()).spawn(|| unsafe {
        let hmod = GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default();
        if SetWindowsHookExW(WH_KEYBOARD_LL, Some(callback), Some(hmod), 0).is_err() {
            log::warn!("winkey: could not hook the keyboard");
            return;
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
    });
}

unsafe extern "system" fn callback(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let down = wp.0 == 0x100 || wp.0 == 0x104; // WM_KEYDOWN, WM_SYSKEYDOWN
        let (mut w, mut c) = (WIN_DOWN.load(Ordering::Relaxed), COMBO_USED.load(Ordering::Relaxed));
        let was_down = w;
        let tap = step(&mut w, &mut c, k.vkCode, down, k.flags.0 & LLKHF_INJECTED != 0);
        WIN_DOWN.store(w, Ordering::Relaxed);
        // Win+E opens DomGlass's file manager when folders open here; the E never reaches Windows (down and up both kept)
        if k.vkCode == VK_E && !down {
            E_HELD.store(false, Ordering::Relaxed); // whatever let go first, the next press is a new one
        }
        COMBO_USED.store(c, Ordering::Relaxed); // before the return below too: the Win key's release is then no tap (no search)
        if k.vkCode == VK_E && was_down && k.flags.0 & LLKHF_INJECTED == 0 && crate::explorer::FOLDERS_HERE.load(Ordering::Relaxed) {
            // held down, E repeats: one tab per press, not one per repeat
            if down && !E_HELD.swap(true, Ordering::Relaxed) {
                unsafe {
                    // the Win key's release must not open Start: an unassigned key "uses" it, as for the search
                    keybd_event(0xE8, 0, KEYBD_EVENT_FLAGS(0), 0);
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                    let _ = PostThreadMessageW(UI_THREAD.load(Ordering::Relaxed), WM_OPEN, WPARAM(Cmd::ALL.iter().position(|c| *c == Cmd::ExplorerNew).map_or(0, |i| i + 1)), LPARAM(0));
                }
            }
            return LRESULT(1);
        }
        if tap && crate::settings::win_key_opens_search() {
            // A "used" unassigned key between the Win down and up makes Windows skip opening Start.
            unsafe {
                keybd_event(0xE8, 0, KEYBD_EVENT_FLAGS(0), 0);
                keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                let _ = PostThreadMessageW(UI_THREAD.load(Ordering::Relaxed), WM_OPEN, WPARAM(Cmd::ALL.iter().position(|c| *c == Cmd::Search).map_or(1, |i| i + 1)), LPARAM(0));
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[(u32, bool)]) -> Vec<bool> {
        let (mut w, mut c) = (false, false);
        events.iter().map(|&(vk, down)| step(&mut w, &mut c, vk, down, false)).collect()
    }

    #[test]
    fn a_lone_tap_opens_the_search_on_release() {
        assert_eq!(run(&[(0x5B, true), (0x5B, false)]), [false, true]);
        assert_eq!(run(&[(0x5C, true), (0x5C, true), (0x5C, false)]), [false, false, true], "key repeat is one tap");
    }

    #[test]
    fn win_plus_a_key_stays_with_windows() {
        assert_eq!(run(&[(0x5B, true), (0x45, true), (0x45, false), (0x5B, false)]), [false, false, false, false]);
    }

    #[test]
    fn a_key_before_the_win_key_does_not_cancel_the_next_tap() {
        assert_eq!(run(&[(0x41, true), (0x41, false), (0x5B, true), (0x5B, false)]), [false, false, false, true]);
        assert_eq!(run(&[(0x11, true), (0x1B, true), (0x1B, false), (0x11, false)]), [false; 4], "Ctrl+Esc never reaches the tap");
    }

    #[test]
    fn injected_keys_are_ignored() {
        let (mut w, mut c) = (false, false);
        assert!(!step(&mut w, &mut c, 0x5B, true, true));
        assert!(!w, "our own 0xE8 and other tools' keys do not count");
    }
}
