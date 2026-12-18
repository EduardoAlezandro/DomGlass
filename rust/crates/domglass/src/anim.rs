//! Animation core for every piece of the shell: an iOS-like spring and a frame clock tied to the display's vsync.
//!
//! SPRING. A damped harmonic oscillator stepped with semi-implicit Euler in small fixed sub-steps, so it is stable at any frame
//! rate (60, 120, 144 Hz) and lands at the same place whatever the rate. Tuned like SwiftUI's `.spring(response:dampingFraction:)`:
//! `response` is the period in seconds of the undamped motion (how quick), `damping` the fraction of critical damping (1 = no
//! overshoot, < 1 = a little bounce).
//!
//! FRAME CLOCK. One thread for the process waits on the compositor (`DwmFlush`: returns at the next composition, i.e. vsync of
//! the primary display) and posts `WM_FRAME` to every window that asked for frames. A window asks with [`frames_on`] when an
//! animation starts and [`frames_off`] when it settles; with no window asking, the thread sleeps on a condvar and costs nothing.
//! Every message loop of the UI thread hands its messages to [`dispatch`], which keeps the frames behind the user's input.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, TranslateMessage, WM_APP, WM_MOUSEFIRST, WM_MOUSELAST,
};

/// Posted to a window once per display frame while it asked for frames. wParam/lParam unused.
pub const WM_FRAME: u32 = WM_APP + 0x2F0;

/// How long a frame waits at most for the input queued before it (a pointer moving all the time must not hold the animation).
const INPUT_FIRST: Duration = Duration::from_millis(3);

/// Dispatches one message of a message loop (the main one, the menu's). Windows hands out posted messages before input, and the
/// clock posts a frame at every composition (~3.6 ms with a 280 Hz monitor): a window whose frame takes longer than that (the
/// Launchpad's grid, ~4 ms) always had the next frame waiting, so the wheel sat in the queue until the glide ended and then came
/// in all at once, notches merged (a stall, then a jump). So before a frame: the mouse input already waiting, then this frame, and
/// the frames for the same window that queued behind it are dropped (one frame, not a backlog; every animation steps by real time).
/// Only the mouse: a key taken early would pass the WM_CHAR its predecessor already posted (a, Backspace typed fast would delete
/// the letter before the a).
pub fn dispatch(msg: &MSG) {
    unsafe {
        if msg.message == WM_FRAME {
            let mut m = MSG::default();
            let t0 = Instant::now();
            while t0.elapsed() < INPUT_FIRST && PeekMessageW(&mut m, None, WM_MOUSEFIRST, WM_MOUSELAST, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            while PeekMessageW(&mut m, Some(msg.hwnd), WM_FRAME, WM_FRAME, PM_REMOVE).as_bool() {}
        }
        let _ = TranslateMessage(msg);
        DispatchMessageW(msg);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub pos: f32,
    pub vel: f32,
    pub target: f32,
    /// Seconds: the period of the undamped motion.
    pub response: f32,
    /// Fraction of critical damping.
    pub damping: f32,
}

/// Quick, no overshoot: panels, selection, hover.
pub const SNAPPY: (f32, f32) = (0.28, 0.92);
/// A little bounce: the dock, a window flying to or from the dock, icons.
pub const BOUNCY: (f32, f32) = (0.38, 0.72);

impl Spring {
    pub fn new(pos: f32, (response, damping): (f32, f32)) -> Spring {
        Spring { pos, vel: 0.0, target: pos, response, damping }
    }

    pub fn to(&mut self, target: f32) {
        self.target = target;
    }

    /// Jumps without animating.
    pub fn snap(&mut self, pos: f32) {
        self.pos = pos;
        self.target = pos;
        self.vel = 0.0;
    }

    /// Advances by `dt` seconds (clamped to 0.1 s so a stall does not fling it). Returns true while still moving.
    pub fn step(&mut self, dt: f32) -> bool {
        let w = std::f32::consts::TAU / self.response.max(0.01);
        let (k, c) = (w * w, 2.0 * self.damping * w);
        let mut left = dt.clamp(0.0, 0.1);
        while left > 0.0 {
            let h = left.min(1.0 / 480.0);
            let a = -k * (self.pos - self.target) - c * self.vel;
            self.vel += a * h;
            self.pos += self.vel * h;
            left -= h;
        }
        if self.settled() {
            self.snap(self.target);
            return false;
        }
        true
    }

    /// Close enough to rest: under a hundredth of a unit away and nearly still (units are DIP, px or 0..1 fractions scaled up).
    pub fn settled(&self) -> bool {
        (self.pos - self.target).abs() < 0.01 && self.vel.abs() < 0.05
    }
}

/// Seconds since the last call, for stepping springs on `WM_FRAME`.
pub struct Clock(Instant);

impl Clock {
    pub fn new() -> Clock {
        Clock(Instant::now())
    }
    pub fn tick(&mut self) -> f32 {
        let now = Instant::now();
        let dt = now.duration_since(self.0).as_secs_f32();
        self.0 = now;
        dt
    }
}

impl Default for Clock {
    fn default() -> Self {
        Clock::new()
    }
}

/// (window, who asked): two animations of one window (its transition, its content) ask and stop on their own.
static WANT: Mutex<Vec<(isize, u8)>> = Mutex::new(Vec::new());
static WAKE: Condvar = Condvar::new();
static STARTED: std::sync::Once = std::sync::Once::new();

/// `hwnd` gets `WM_FRAME` at every display frame until [`frames_off`].
pub fn frames_on(hwnd: HWND) {
    frames_on_for(hwnd, 0);
}

pub fn frames_off(hwnd: HWND) {
    frames_off_for(hwnd, 0);
}

/// The same, for one of several animations of a window (`who`): the window gets frames while any of them asks.
pub fn frames_on_for(hwnd: HWND, who: u8) {
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("domglass-frames".into()).spawn(frame_thread);
    });
    if let Ok(mut v) = WANT.lock() {
        if !v.contains(&(hwnd.0 as isize, who)) {
            v.push((hwnd.0 as isize, who));
        }
        WAKE.notify_one();
    }
}

pub fn frames_off_for(hwnd: HWND, who: u8) {
    if let Ok(mut v) = WANT.lock() {
        v.retain(|&w| w != (hwnd.0 as isize, who));
    }
}

fn frame_thread() {
    loop {
        let mut targets: Vec<isize> = {
            let Ok(mut v) = WANT.lock() else { return };
            while v.is_empty() {
                v = match WAKE.wait(v) {
                    Ok(v) => v,
                    Err(_) => return,
                };
            }
            v.iter().map(|w| w.0).collect()
        };
        targets.sort_unstable();
        targets.dedup();
        // vsync of the compositor; if DWM cannot say (no composition), fall back to ~120 Hz
        if unsafe { DwmFlush() }.is_err() {
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        for h in targets {
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_FRAME, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Linear interpolation, for mapping a 0..1 spring onto anything.
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// One bounce lasts this long (s); an app that has not shown a window after `BOUNCE_MAX_S` stops bouncing anyway.
pub const BOUNCE_S: f32 = 0.62;
pub const BOUNCE_MAX_S: f32 = 5.0;

/// Height (0..1) of a launching icon `t` seconds in: arcs like a thrown ball, landing every `BOUNCE_S`.
pub fn bounce(t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    let f = (t / BOUNCE_S).fract();
    1.0 - (2.0 * f - 1.0).powi(2)
}

/// When the bounce under way at `t` lands: the icon never stops in mid-air.
pub fn bounce_end(t: f32) -> f32 {
    (t / BOUNCE_S).ceil().max(1.0) * BOUNCE_S
}

/// How much an icon `d` icon widths from the pointer grows (1 under it, 0 from 1.6 widths away), smooth at both ends.
pub fn falloff(d: f32) -> f32 {
    let v = (1.0 - d / 1.6).clamp(0.0, 1.0);
    v * v * (3.0 - 2.0 * v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(mut s: Spring, hz: f32) -> (f32, f32, usize) {
        let mut peak = s.pos;
        let mut frames = 0;
        while s.step(1.0 / hz) {
            peak = peak.max(s.pos);
            frames += 1;
            assert!(frames < 10_000, "never settles");
        }
        (s.pos, peak, frames)
    }

    /// The wheel waiting in the queue goes before the frame, a key does not (its WM_CHAR order); a window that fell behind gets
    /// one frame, not the backlog; another window's frame and other messages stay queued.
    #[test]
    fn a_frame_goes_after_the_mouse_and_once() {
        use std::cell::RefCell;
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        thread_local!(static SEEN: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) });
        unsafe extern "system" fn count(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if m == WM_FRAME || m == WM_MOUSEWHEEL || m == WM_KEYDOWN {
                SEEN.with_borrow_mut(|v| v.push(m));
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        unsafe {
            let inst = GetModuleHandleW(None).unwrap();
            let class = w!("DomGlass.Test.Frames");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(count), hInstance: inst.into(), lpszClassName: class, ..Default::default() });
            let make = || CreateWindowExW(Default::default(), class, w!(""), Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(inst.into()), None).unwrap();
            let (a, b) = (make(), make());
            for _ in 0..3 {
                PostMessageW(Some(a), WM_FRAME, WPARAM(0), LPARAM(0)).unwrap();
            }
            PostMessageW(Some(b), WM_FRAME, WPARAM(0), LPARAM(0)).unwrap();
            PostMessageW(Some(a), WM_APP + 1, WPARAM(0), LPARAM(0)).unwrap();
            PostMessageW(Some(a), WM_KEYDOWN, WPARAM(0x41), LPARAM(0)).unwrap();
            PostMessageW(Some(a), WM_MOUSEWHEEL, WPARAM(0xFF88_0000), LPARAM(0)).unwrap();
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool());
            assert_eq!(msg.message, WM_FRAME);
            dispatch(&msg);
            assert_eq!(SEEN.with_borrow(|v| v.clone()), vec![WM_MOUSEWHEEL, WM_FRAME], "the wheel first, the key keeps its place, one frame");
            assert!(PeekMessageW(&mut msg, Some(a), WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE).as_bool(), "the key is still queued");
            assert!(!PeekMessageW(&mut msg, Some(a), WM_FRAME, WM_FRAME, PM_REMOVE).as_bool(), "a's backlog is gone");
            assert!(PeekMessageW(&mut msg, Some(b), WM_FRAME, WM_FRAME, PM_REMOVE).as_bool(), "b keeps its frame");
            assert!(PeekMessageW(&mut msg, Some(a), WM_APP + 1, WM_APP + 1, PM_REMOVE).as_bool(), "other messages stay");
            let _ = DestroyWindow(a);
            let _ = DestroyWindow(b);
        }
    }

    #[test]
    fn lands_on_target_at_any_refresh_rate() {
        for hz in [60.0, 120.0, 144.0, 240.0] {
            let mut s = Spring::new(0.0, SNAPPY);
            s.to(100.0);
            let (end, _, frames) = run(s, hz);
            assert_eq!(end, 100.0);
            // about the same duration whatever the rate (within one frame of 60 Hz)
            let secs = frames as f32 / hz;
            assert!((0.2..1.2).contains(&secs), "{hz} Hz took {secs} s");
        }
    }

    #[test]
    fn critical_does_not_overshoot_and_bouncy_does() {
        let mut a = Spring::new(0.0, (0.45, 1.0));
        a.to(100.0);
        assert!(run(a, 120.0).1 <= 100.0 + 0.01);
        let mut b = Spring::new(0.0, BOUNCY);
        b.to(100.0);
        assert!(run(b, 120.0).1 > 101.0);
    }

    #[test]
    fn a_stall_does_not_fling_it() {
        let mut s = Spring::new(0.0, BOUNCY);
        s.to(10.0);
        s.step(5.0); // a 5 s hitch counts as 0.1 s
        assert!(s.pos.is_finite() && s.pos < 20.0);
    }

    #[test]
    fn bounce_lands_on_the_ground() {
        assert_eq!(bounce(0.0), 0.0);
        assert!((bounce(BOUNCE_S / 2.0) - 1.0).abs() < 1e-4);
        assert!(bounce(BOUNCE_S * 0.999) < 0.01);
        assert_eq!(bounce_end(0.1), BOUNCE_S);
        assert_eq!(bounce_end(BOUNCE_S * 1.5), BOUNCE_S * 2.0);
        assert!(bounce(bounce_end(1.37) - 1e-3) < 0.01);
    }

    #[test]
    fn falloff_is_one_under_the_pointer_and_none_far_away() {
        assert_eq!(falloff(0.0), 1.0);
        assert_eq!(falloff(1.6), 0.0);
        assert_eq!(falloff(5.0), 0.0);
        assert!(falloff(0.5) > falloff(1.0));
    }

    #[test]
    fn lerp_maps() {
        assert_eq!(lerp(10.0, 20.0, 0.5), 15.0);
    }
}
