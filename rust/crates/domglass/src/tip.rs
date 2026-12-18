//! A small glass label over whatever the pointer is on (the dock's app names, as macOS shows them). One window for the process,
//! created on first use, never activated; it pops in and out like the panels (pop.rs).
use std::cell::RefCell;

use rf_glass::GlassOptions;
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, HWND_TOPMOST, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetWindowPos, ShowWindow};

use crate::ui::{self, Align, R, Style, Weight, Win, white};

const TEXT: Style = Style::new(13.0, Weight::Normal, Align::Center);
const PAD_X: f32 = 12.0;
const H: f32 = 28.0;
const RADIUS: f32 = 9.0;

struct Tip {
    win: Win,
    text: String,
    shown: bool,
}

thread_local! {
    static TIP: RefCell<Option<Tip>> = const { RefCell::new(None) };
}

/// The label's size in DIP for `text`.
pub fn size(text: &str) -> (f32, f32) {
    ((ui::text_width(text, TEXT) + 2.0 * PAD_X).ceil(), H)
}

/// Where the label goes (px): centred on `cx`, its bottom at `bottom`, kept inside `screen` (left, right).
pub fn place(cx: i32, bottom: i32, w: i32, h: i32, screen: (i32, i32)) -> (i32, i32) {
    let x = (cx - w / 2).clamp(screen.0 + 4, (screen.1 - w - 4).max(screen.0 + 4));
    (x, bottom - h)
}

/// Shows `text` centred over `cx`, its bottom edge at `bottom` (screen px), at the monitor's `scale`. The same text again does nothing.
pub fn show(text: &str, cx: i32, bottom: i32, scale: f32) {
    TIP.with_borrow_mut(|slot| {
        if slot.is_none() {
            match ui::create_popup((0, 0, 10, 10), false).and_then(|h| Win::new(h, scale)) {
                Ok(win) => {
                    if !rf_glass::attach_with(win.hwnd.0 as isize, glass(scale)) {
                        log::warn!("tip: rf-glass did not attach");
                    }
                    *slot = Some(Tip { win, text: String::new(), shown: false });
                }
                Err(e) => {
                    log::warn!("tip: {e}");
                    return;
                }
            }
        }
        let Some(t) = slot.as_mut() else { return };
        if t.shown && t.text == text {
            return;
        }
        t.text = text.to_string();
        t.win.scale = scale;
        let (w, h) = size(text);
        let (wp, hp) = ((w * scale).round() as i32, (h * scale).round() as i32);
        let screen = ui::monitor_at(cx, bottom - 1).map_or((cx - 2000, cx + 2000), |m| (m.full.left, m.full.right));
        let (x, y) = place(cx, bottom, wp, hp, screen);
        unsafe {
            let _ = SetWindowPos(t.win.hwnd, Some(HWND_TOPMOST), x, y, wp, hp, SWP_NOACTIVATE);
        }
        t.win.resized(wp, hp);
        rf_glass::set_options(t.win.hwnd.0 as isize, glass(scale));
        let label = t.text.clone();
        let r = t.win.draw(1.0, |c, w, h| {
            let full = R::new(0.0, 0.0, w, h);
            c.round(full, RADIUS, 0x9E1E_1818);
            c.outline(full, RADIUS, white(0x40), 1.0);
            c.text(&label, TEXT, full, 0xFFFF_FFFF);
        });
        if let Err(e) = r {
            log::warn!("tip: draw: {e}");
        }
        if !t.shown {
            t.shown = true;
            unsafe {
                let _ = ShowWindow(t.win.hwnd, SW_SHOWNOACTIVATE);
            }
            crate::pop::show(t.win.hwnd, &t.win.gfx.visual, &t.win.gfx.dcomp, glass(scale), crate::pop::TIP);
            rf_glass::shown(t.win.hwnd.0 as isize);
        }
    });
}

pub fn hide() {
    TIP.with_borrow_mut(|slot| {
        if let Some(t) = slot.as_mut().filter(|t| t.shown) {
            t.shown = false;
            crate::pop::hide(t.win.hwnd);
        }
    });
}

pub fn close_all() {
    TIP.with_borrow_mut(|slot| {
        if let Some(t) = slot.take() {
            crate::pop::cut(t.win.hwnd);
            rf_glass::detach(t.win.hwnd.0 as isize);
            unsafe {
                let _ = DestroyWindow(t.win.hwnd);
            }
        }
    });
}

fn glass(scale: f32) -> GlassOptions {
    GlassOptions { radius_px: Some(RADIUS * scale), cut_corners: true, ..GlassOptions::window(true) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_label_stays_on_the_screen() {
        // centred when there is room
        assert_eq!(place(500, 900, 100, 28, (0, 1920)), (450, 872));
        // pushed in at the edges
        assert_eq!(place(10, 900, 100, 28, (0, 1920)), (4, 872));
        assert_eq!(place(1915, 900, 100, 28, (0, 1920)), (1816, 872));
    }
}
