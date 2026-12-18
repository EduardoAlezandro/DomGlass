//! Hovering a dock icon: live thumbnails of the app's windows through DWM, the same ones the Windows taskbar shows (C#: Previews.cs).
//! A click on a card brings the window up, the cross closes it. The panel never takes focus. DWM draws a thumbnail on top of
//! everything in the destination window, so each card leaves a box for it and puts its text around the box
//! (rustyfiles' switcher/thumbs.rs documents the same rule).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rf_glass::GlassOptions;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::{DWM_THUMBNAIL_PROPERTIES, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::lucide::Icon;
use crate::ui::{self, Align, Panel, R, Style, Weight, Win, white};

const CARD_W: f32 = 232.0;
const THUMB_W: f32 = 216.0;
const THUMB_H: f32 = 136.0;
const TITLE_H: f32 = 26.0;
const PAD: f32 = 8.0;
const T_WATCH: usize = 1;
const RADIUS: f32 = 12.0;

/// The source size scaled to fit the box, keeping its aspect ratio and never enlarged (C#: Previews.Fit).
pub fn fit(src_w: i32, src_h: i32, box_w: f64, box_h: f64) -> (f64, f64) {
    if src_w <= 0 || src_h <= 0 {
        return (0.0, 0.0);
    }
    let k = (box_w / src_w as f64).min(box_h / src_h as f64).min(1.0);
    ((src_w as f64 * k).floor(), (src_h as f64 * k).floor())
}

/// Panel size in DIP for `n` cards (C#: (n * CardW + Pad + 2) x (TitleH + ThumbH + Pad * 3 + 2)).
pub fn panel_size(n: usize) -> (f32, f32) {
    (n as f32 * CARD_W + PAD + 2.0, TITLE_H + THUMB_H + PAD * 3.0 + 2.0)
}

/// Where card `i` sits in DIP: the card, its picture box and its cross.
pub fn card_rects(i: usize) -> (R, R, R) {
    let card = R::new(PAD + 1.0 + i as f32 * CARD_W, 11.0, CARD_W - PAD, TITLE_H + THUMB_H + 4.0);
    let thumb = R::new(card.x + 4.0, card.y + TITLE_H, THUMB_W, THUMB_H);
    let close = R::new(card.right() - 28.0, card.y, 24.0, TITLE_H);
    (card, thumb, close)
}

struct Card {
    hwnd: HWND,
    title: String,
    exe: String,
    /// DWM thumbnail, or None when the card shows the app's icon instead
    thumb: Option<isize>,
}

pub struct Previews {
    win: Win,
    cards: Vec<Card>,
    /// the dock icon and the panel, physical px (l, t, r, b)
    anchor: (i32, i32, i32, i32),
    rect: (i32, i32, i32, i32),
    last_inside: Instant,
    sticky_until: Option<Instant>,
    hover: Option<usize>,
    tracking: bool,
    visible: bool,
    icons: HashMap<(String, u32), Option<ID2D1Bitmap1>>,
}

thread_local! {
    static INSTANCE: RefCell<Option<Rc<RefCell<Previews>>>> = const { RefCell::new(None) };
}

fn instance() -> Option<Rc<RefCell<Previews>>> {
    INSTANCE.with_borrow_mut(|i| {
        if i.is_none() {
            match Previews::create() {
                Ok(p) => *i = Some(p),
                Err(e) => log::error!("previews: {e}"),
            }
        }
        i.clone()
    })
}

/// A thumbnail is showing (the dock stays up meanwhile).
pub fn is_open() -> bool {
    INSTANCE.with_borrow(|i| i.as_ref().is_some_and(|rc| rc.try_borrow().map_or(true, |p| p.visible)))
}

/// `wins`: the app's windows; `anchor`: the dock icon (physical px); `bottom`: the y the panel sits on; `sticky`: stays a few
/// seconds without the mouse (`--open previews`).
pub fn show_for(wins: &[HWND], exe: &str, anchor: (i32, i32, i32, i32), bottom: i32, scale: f32, sticky: bool) {
    let Some(rc) = instance() else { return };
    let Ok(mut p) = rc.try_borrow_mut() else { return };
    p.anchor = anchor;
    p.last_inside = Instant::now();
    p.sticky_until = sticky.then(|| Instant::now() + Duration::from_secs(6));
    if p.visible && p.cards.iter().map(|c| c.hwnd).eq(wins.iter().copied()) {
        return;
    }
    p.win.scale = scale;
    p.build(wins, exe, bottom);
}

pub fn dismiss() {
    if let Some(rc) = INSTANCE.with_borrow(|i| i.clone())
        && let Ok(mut p) = rc.try_borrow_mut()
    {
        p.hide();
    }
}

pub fn close_all() {
    INSTANCE.with_borrow_mut(|i| {
        if let Some(rc) = i.take()
            && let Ok(mut p) = rc.try_borrow_mut()
        {
            p.hide();
            crate::pop::cut(p.win.hwnd);
            rf_glass::detach(p.win.hwnd.0 as isize);
            ui::unregister_panel(p.win.hwnd);
            unsafe {
                let _ = DestroyWindow(p.win.hwnd);
            }
        }
    });
}

impl Previews {
    fn create() -> windows::core::Result<Rc<RefCell<Previews>>> {
        let hwnd = ui::create_popup((0, 0, 100, 100), false)?;
        let p = Previews {
            win: Win::new(hwnd, 1.0)?,
            cards: Vec::new(),
            anchor: (0, 0, 0, 0),
            rect: (0, 0, 0, 0),
            last_inside: Instant::now(),
            sticky_until: None,
            hover: None,
            tracking: false,
            visible: false,
            icons: HashMap::new(),
        };
        let rc = Rc::new(RefCell::new(p));
        ui::register_panel(hwnd, rc.clone());
        if !rf_glass::attach_with(hwnd.0 as isize, GlassOptions { cut_corners: true, ..GlassOptions::window(true) }) {
            log::warn!("previews: rf-glass did not attach, the panel has no glass");
        }
        Ok(rc)
    }

    fn clear_thumbs(&mut self) {
        for c in &mut self.cards {
            if let Some(t) = c.thumb.take() {
                unsafe {
                    let _ = DwmUnregisterThumbnail(t);
                }
            }
        }
    }

    fn build(&mut self, wins: &[HWND], exe: &str, bottom: i32) {
        self.clear_thumbs();
        self.cards = wins
            .iter()
            .map(|&hwnd| {
                let mut buf = [0u16; 256];
                let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
                Card { hwnd, title: String::from_utf16_lossy(&buf[..n.max(0) as usize]), exe: exe.to_string(), thumb: None }
            })
            .collect();
        if self.cards.is_empty() {
            self.hide();
            return;
        }
        let s = self.win.scale;
        let (wd, hd) = panel_size(self.cards.len());
        let (pw, ph) = ((wd * s).ceil() as i32, (hd * s).ceil() as i32);
        let mid = ((self.anchor.0 + self.anchor.2) / 2, (self.anchor.1 + self.anchor.3) / 2);
        let screen = ui::monitor_at(mid.0, mid.1).map(|m| m.full).unwrap_or(RECT { left: 0, top: 0, right: 1920, bottom: 1080 });
        let x = (mid.0 - pw / 2).clamp(screen.left + 8, (screen.right - pw - 8).max(screen.left + 8));
        self.rect = (x, bottom - ph, x + pw, bottom);
        unsafe {
            let _ = SetWindowPos(self.win.hwnd, Some(HWND_TOPMOST), x, bottom - ph, pw, ph, SWP_NOACTIVATE);
        }
        self.win.resized(pw, ph);
        rf_glass::set_options(self.win.hwnd.0 as isize, GlassOptions { radius_px: Some(RADIUS * s), cut_corners: true, ..GlassOptions::window(true) });
        if !self.visible {
            self.visible = true;
            unsafe {
                let _ = ShowWindow(self.win.hwnd, SW_SHOWNOACTIVATE);
                SetTimer(Some(self.win.hwnd), T_WATCH, 100, None);
            }
            let opts = GlassOptions { radius_px: Some(RADIUS * s), cut_corners: true, ..GlassOptions::window(true) };
            crate::pop::show(self.win.hwnd, &self.win.gfx.visual, &self.win.gfx.dcomp, opts, crate::pop::PREVIEW);
            rf_glass::shown(self.win.hwnd.0 as isize);
        }
        self.place_thumbs();
        self.paint();
    }

    /// Registers each window's thumbnail into its box, fitted; a minimized window that only reports its title strip gets the icon.
    fn place_thumbs(&mut self) {
        let s = self.win.scale;
        for (i, c) in self.cards.iter_mut().enumerate() {
            let b = card_rects(i).1;
            let Ok(t) = (unsafe { DwmRegisterThumbnail(self.win.hwnd, c.hwnd) }) else { continue };
            let src = unsafe { DwmQueryThumbnailSourceSize(t) }.unwrap_or_default();
            if src.cy < 60 {
                unsafe {
                    let _ = DwmUnregisterThumbnail(t);
                }
                continue;
            }
            let (fw, fh) = fit(src.cx, src.cy, (b.w * s) as f64, (b.h * s) as f64);
            let left = (b.x * s) as f64 + ((b.w * s) as f64 - fw) / 2.0;
            let top = (b.y * s) as f64 + ((b.h * s) as f64 - fh) / 2.0;
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: 0x1 | 0x4 | 0x8 | 0x10, // RECTDESTINATION | OPACITY | VISIBLE | SOURCECLIENTAREAONLY
                rcDestination: RECT { left: left.round() as i32, top: top.round() as i32, right: left.round() as i32 + fw as i32, bottom: top.round() as i32 + fh as i32 },
                opacity: 255,
                fVisible: true.into(),
                fSourceClientAreaOnly: false.into(),
                ..Default::default()
            };
            unsafe {
                let _ = DwmUpdateThumbnailProperties(t, &props);
            }
            c.thumb = Some(t);
        }
    }

    fn hide(&mut self) {
        self.clear_thumbs();
        self.cards.clear();
        if !self.visible {
            return;
        }
        self.visible = false;
        self.hover = None;
        self.icons.clear();
        unsafe {
            let _ = KillTimer(Some(self.win.hwnd), T_WATCH);
        }
        crate::pop::hide(self.win.hwnd);
    }

    fn paint(&mut self) {
        if !self.visible {
            return;
        }
        let (cards, hover) = (&self.cards, self.hover);
        let icons = &mut self.icons;
        let r = self.win.draw(1.0, |c, w, h| {
            let full = R::new(0.0, 0.0, w, h);
            c.round(full, RADIUS, white(0x12));
            c.outline(full, RADIUS, white(0x50), 1.0);
            for (i, card) in cards.iter().enumerate() {
                let (cr, tr, xr) = card_rects(i);
                if hover == Some(i) {
                    c.round(cr, 8.0, white(0x26));
                }
                c.text(&card.title, Style::new(12.5, Weight::Normal, Align::Left), R::new(cr.x + 8.0, cr.y, cr.w - 40.0, TITLE_H), 0xFFFF_FFFF);
                if hover == Some(i) {
                    c.icon(Icon::X, Style::icons(10.0, Align::Center), xr, white(0xE6));
                }
                if card.thumb.is_none()
                    && let Some(b) = ui::icon_bitmap(&c.dc, icons, &card.exe, crate::icons::SMALL)
                {
                    c.bitmap(b, R::new(tr.x + (tr.w - 48.0) / 2.0, tr.y + (tr.h - 48.0) / 2.0, 48.0, 48.0), 1.0);
                }
            }
        });
        if let Err(e) = r {
            log::warn!("previews: draw failed: {e}");
        }
    }

    fn card_under(&self, lp: LPARAM) -> Option<(usize, bool)> {
        let s = self.win.scale;
        let (x, y) = ((((lp.0 & 0xFFFF) as i16) as f32) / s, ((((lp.0 >> 16) & 0xFFFF) as i16) as f32) / s);
        (0..self.cards.len()).find_map(|i| {
            let (card, _, close) = card_rects(i);
            card.contains(x, y).then(|| (i, close.contains(x, y)))
        })
    }

    /// Stays while the mouse is on the panel or the icon (with a little slack between them), then goes after 300 ms.
    fn watch(&mut self) {
        let p = ui::cursor();
        let inside = |r: (i32, i32, i32, i32), dx: i32, dy: i32| p.x >= r.0 - dx && p.x < r.2 + dx && p.y >= r.1 - dy && p.y < r.3 + dy;
        let s = self.win.scale;
        let (dx, dy) = ((6.0 * s) as i32, (12.0 * s) as i32);
        if inside(self.anchor, (6.0 * s) as i32, (6.0 * s) as i32) || inside(self.rect, dx, dy) {
            self.last_inside = Instant::now();
        }
        if self.sticky_until.is_none_or(|u| Instant::now() >= u) && self.last_inside.elapsed() > Duration::from_millis(300) {
            self.hide();
        }
    }
}

impl Panel for Previews {
    fn msg(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_NCCALCSIZE if wp.0 != 0 => return Some(LRESULT(0)),
            WM_TIMER if wp.0 == T_WATCH => self.watch(),
            WM_MOUSEMOVE => {
                if !self.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    self.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
                }
                let h = self.card_under(lp).map(|c| c.0);
                if h != self.hover {
                    self.hover = h;
                    self.paint();
                }
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                self.hover = None;
                self.paint();
            }
            WM_LBUTTONUP => {
                if let Some((i, on_close)) = self.card_under(lp) {
                    let w = self.cards[i].hwnd;
                    if on_close {
                        unsafe {
                            let _ = PostMessageW(Some(w), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                        let rest: Vec<HWND> = self.cards.iter().filter(|c| c.hwnd != w).map(|c| c.hwnd).collect();
                        let exe = self.cards[i].exe.clone();
                        let bottom = self.rect.3;
                        self.build(&rest, &exe, bottom);
                    } else {
                        unsafe {
                            if IsIconic(w).as_bool() {
                                let _ = ShowWindow(w, SW_RESTORE);
                            }
                            let _ = SetForegroundWindow(w);
                        }
                        self.hide();
                    }
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

#[allow(dead_code)]
fn _unused(_: POINT) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_fit_their_box_without_growing() {
        assert_eq!(fit(1920, 1080, 216.0, 136.0), (216.0, 121.0));
        assert_eq!(fit(800, 1600, 216.0, 136.0), (68.0, 136.0));
        assert_eq!(fit(100, 50, 216.0, 136.0), (100.0, 50.0));
        assert_eq!(fit(0, 0, 216.0, 136.0), (0.0, 0.0));
    }

    #[test]
    fn the_panel_grows_by_one_card_per_window() {
        assert_eq!(panel_size(1), (242.0, 188.0));
        assert_eq!(panel_size(3).0, 3.0 * 232.0 + 10.0);
    }

    #[test]
    fn cards_sit_side_by_side_and_keep_a_box_for_dwm() {
        let (c0, t0, x0) = card_rects(0);
        let (c1, _, _) = card_rects(1);
        assert_eq!(c1.x - c0.x, CARD_W);
        assert!(t0.x >= c0.x && t0.right() <= c0.right() && t0.bottom() <= c0.bottom(), "the picture is inside the card");
        assert!(x0.x >= c0.x && x0.right() <= c0.right() && x0.bottom() <= t0.y + 0.001, "the cross is in the title row");
        assert!(c1.right() + 1.0 <= panel_size(2).0);
    }
}
