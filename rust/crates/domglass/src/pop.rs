//! Open and close transition of every glass window (panels, search, Launchpad, previews, settings): the glass and the content grow
//! from a point of the window (the corner of its button, the middle of the screen) while they fade in, on a spring, at the display's
//! refresh rate; closing runs it backwards and hides the window at the end.
//!
//! The window keeps its full size the whole time, so the content is never laid out again: the content visual is scaled with a
//! DirectComposition transform, and the glass with rf-glass's `shape` (a rectangle inside the window, the cheap path made for
//! animation) and `GlassEffects::opacity`. At rest the window's own glass options come back exactly as they were.
//!
//! Usage: `pop::show(..)` right after `ShowWindow`, `pop::hide(hwnd)` instead of `ShowWindow(SW_HIDE)`, and `pop::frame(hwnd)` on
//! `anim::WM_FRAME` (before anything else, it needs no borrow of the window's state).
use std::cell::RefCell;

use rf_glass::{GlassEffects, GlassOptions};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::DirectComposition::{IDCompositionDesktopDevice, IDCompositionVisual2, IDCompositionVisual3};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, SW_HIDE, ShowWindow};
use windows::core::Interface;
use windows_numerics::Matrix3x2;

use crate::anim::{self, Clock, Spring};

/// Where the window grows from, as a fraction of its size: (1, 0) the top right corner, (0.5, 0.5) the middle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub anchor: (f32, f32),
    /// Scale at the start of the opening (0.9 = grows from 90 %; above 1 = shrinks into place, like a zoom from the screen).
    pub from: f32,
}

pub const PANEL_RIGHT: Style = Style { anchor: (1.0, 0.0), from: 0.9 };
pub const PANEL_CENTER_TOP: Style = Style { anchor: (0.5, 0.0), from: 0.9 };
pub const SEARCH: Style = Style { anchor: (0.5, 0.25), from: 0.94 };
pub const LAUNCHPAD: Style = Style { anchor: (0.5, 0.5), from: 1.06 };
pub const DIALOG: Style = Style { anchor: (0.5, 0.5), from: 0.94 };
pub const PREVIEW: Style = Style { anchor: (0.5, 1.0), from: 0.86 };
pub const TIP: Style = Style { anchor: (0.5, 1.0), from: 0.8 };

/// The frame clock's id of this animation (the window's content may animate too).
const POP: u8 = 1;

/// Opening: a touch of overshoot. Closing: quicker, none.
const OPEN: (f32, f32) = (0.34, 0.78);
const CLOSE: (f32, f32) = (0.2, 1.0);

struct Pop {
    hwnd: isize,
    visual: IDCompositionVisual2,
    dcomp: IDCompositionDesktopDevice,
    opts: GlassOptions,
    style: Style,
    t: Spring,
    clock: Clock,
    running: bool,
}

thread_local! {
    static POPS: RefCell<Vec<Pop>> = const { RefCell::new(Vec::new()) };
}

/// Scale and opacity at progress `t` (0 = closed, 1 = open; the spring may pass 1 a little).
pub fn at(style: Style, t: f32) -> (f32, f32) {
    (anim::lerp(style.from, 1.0, t), t.clamp(0.0, 1.0))
}

/// The rectangle (x, y, w, h) of a `w` x `h` window scaled by `k` around `anchor`.
pub fn scaled(w: f32, h: f32, anchor: (f32, f32), k: f32) -> [f32; 4] {
    let (ax, ay) = (anchor.0 * w, anchor.1 * h);
    [ax - ax * k, ay - ay * k, w * k, h * k]
}

/// Starts (or turns around) the opening of a window that was just shown.
pub fn show(hwnd: HWND, visual: &IDCompositionVisual2, dcomp: &IDCompositionDesktopDevice, opts: GlassOptions, style: Style) {
    POPS.with_borrow_mut(|v| {
        let i = match v.iter().position(|p| p.hwnd == hwnd.0 as isize) {
            Some(i) => i,
            None => {
                v.push(Pop {
                    hwnd: hwnd.0 as isize,
                    visual: visual.clone(),
                    dcomp: dcomp.clone(),
                    opts,
                    style,
                    t: Spring::new(0.0, OPEN),
                    clock: Clock::new(),
                    running: false,
                });
                v.len() - 1
            }
        };
        let p = &mut v[i];
        p.opts = opts;
        p.style = style;
        p.visual = visual.clone();
        if !p.running {
            p.t.snap(0.0); // a fresh opening; one that is closing turns around from where it is
        }
        (p.t.response, p.t.damping) = OPEN;
        p.t.to(1.0);
        p.clock.tick();
        p.running = true;
        p.apply();
    });
    anim::frames_on_for(hwnd, POP);
}

/// Starts the closing; the window is hidden when it ends. A window that never opened through `show` is hidden at once.
pub fn hide(hwnd: HWND) {
    let known = POPS.with_borrow_mut(|v| {
        let Some(p) = v.iter_mut().find(|p| p.hwnd == hwnd.0 as isize) else { return false };
        (p.t.response, p.t.damping) = CLOSE;
        p.t.to(0.0);
        p.clock.tick();
        p.running = true;
        true
    });
    if known {
        anim::frames_on_for(hwnd, POP);
    } else {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Hides at once, no closing (the window is about to be destroyed).
pub fn cut(hwnd: HWND) {
    POPS.with_borrow_mut(|v| v.retain(|p| p.hwnd != hwnd.0 as isize));
    anim::frames_off_for(hwnd, POP);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Whether the window is in the middle of its transition.
pub fn running(hwnd: HWND) -> bool {
    POPS.with_borrow(|v| v.iter().any(|p| p.hwnd == hwnd.0 as isize && p.running))
}

/// One display frame (`anim::WM_FRAME`). Returns false for a window this module does not animate.
pub fn frame(hwnd: HWND) -> bool {
    // Some(true): the closing ended, hide
    let end = POPS.with_borrow_mut(|v| {
        let p = v.iter_mut().find(|p| p.hwnd == hwnd.0 as isize)?;
        if !p.running {
            return Some(false);
        }
        let dt = p.clock.tick();
        if p.t.step(dt) {
            p.apply();
            return None;
        }
        p.running = false;
        p.rest();
        Some(p.t.pos <= 0.0)
    });
    if !running(hwnd) {
        anim::frames_off_for(hwnd, POP);
    }
    if end == Some(true) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    POPS.with_borrow(|v| v.iter().any(|p| p.hwnd == hwnd.0 as isize))
}

impl Pop {
    fn size(&self) -> (f32, f32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(HWND(self.hwnd as *mut _), &mut r);
        }
        ((r.right - r.left) as f32, (r.bottom - r.top) as f32)
    }

    fn apply(&self) {
        let (k, alpha) = at(self.style, self.t.pos);
        let (w, h) = self.size();
        let shape = scaled(w, h, self.style.anchor, k);
        // a window whose corners the system cuts reports none: Windows 11's 8 px
        let radius = self.opts.radius_px.unwrap_or(8.0) * k;
        rf_glass::set_options(self.hwnd, GlassOptions { shape: Some(shape), radius_px: Some(radius), cut_corners: true, ..self.opts });
        rf_glass::set_effects(self.hwnd, GlassEffects { opacity: alpha, ..GlassEffects::default() });
        unsafe {
            let m = Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: shape[0], M32: shape[1] };
            let _ = self.visual.SetTransform2(&m);
            if let Ok(v3) = self.visual.cast::<IDCompositionVisual3>() {
                let _ = v3.SetOpacity2(alpha);
            }
            let _ = self.dcomp.Commit();
        }
    }

    /// The window's own look back, the content untouched.
    fn rest(&self) {
        rf_glass::set_options(self.hwnd, self.opts);
        rf_glass::set_effects(self.hwnd, GlassEffects::default());
        unsafe {
            let _ = self.visual.SetTransform2(&Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 });
            if let Ok(v3) = self.visual.cast::<IDCompositionVisual3>() {
                let _ = v3.SetOpacity2(1.0);
            }
            let _ = self.dcomp.Commit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_keeps_the_anchor_still() {
        // top right corner: the right edge and the top stay where they are
        assert_eq!(scaled(400.0, 300.0, (1.0, 0.0), 0.5), [200.0, 0.0, 200.0, 150.0]);
        // middle: centred
        assert_eq!(scaled(400.0, 300.0, (0.5, 0.5), 0.5), [100.0, 75.0, 200.0, 150.0]);
        // full size is the window
        assert_eq!(scaled(400.0, 300.0, (0.3, 0.7), 1.0), [0.0, 0.0, 400.0, 300.0]);
    }

    #[test]
    fn closed_is_invisible_and_small_open_is_whole() {
        assert_eq!(at(PANEL_RIGHT, 0.0), (0.9, 0.0));
        assert_eq!(at(PANEL_RIGHT, 1.0), (1.0, 1.0));
        // overshoot grows a little past full size but never past full opacity
        let (k, a) = at(PANEL_RIGHT, 1.05);
        assert!(k > 1.0 && a == 1.0);
        // the Launchpad comes from a larger size
        assert!(at(LAUNCHPAD, 0.0).0 > 1.0);
    }
}
