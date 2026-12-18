//! The Launchpad (C#: Launchpad.cs): a sheet with the grid of every installed app, a search pill and smooth scrolling. Opened from the
//! last dock item. Type to filter, Enter opens the first, Esc or a click outside a tile closes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use rf_glass::GlassOptions;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::dock::HELD;
use crate::lucide::Icon;
use crate::search;
use crate::ui::{self, Align, Panel, R, Style, TextBox, Weight, Win, white};

const CELL: f32 = 132.0;
const DOCK_ZONE: f32 = 84.0;
const SHEET_W: f32 = 1500.0;
const PILL_TOP: f32 = 36.0;
const PILL_W: f32 = 288.0;
const PILL_H: f32 = 36.0;
const GRID_TOP: f32 = PILL_TOP + PILL_H + 28.0;
const BOTTOM: f32 = 24.0;
const T_CARET: usize = 1;
const GLIDE: u8 = 4;

/// `DOMGLASS_SCROLL_TRACE` set: every wheel (with how long it waited in the queue) and every frame of a glide go to the log, on
/// the performance counter a screen recorder can share.
fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DOMGLASS_SCROLL_TRACE").is_some())
}

/// The performance counter in seconds.
fn qpc_s() -> f64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut c, mut f) = (0i64, 1i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    c as f64 / f as f64
}

/// How many columns fit a sheet of `w` DIP (3 to 8).
pub fn cols_for(w: f32) -> usize {
    (((w - 80.0) / CELL) as i32).clamp(3, 8) as usize
}

/// The sheet's size and top margin in physical px: wide screens get a centered sheet instead of a wall of glass, and leave the dock
/// visible underneath.
pub fn sheet(work_w: i32, work_h: i32, s: f32) -> (i32, i32, i32) {
    let w = work_w.min((SHEET_W * s) as i32);
    let top = if w < work_w { (16.0 * s) as i32 } else { 0 };
    (w, work_h - (DOCK_ZONE * s) as i32 - top, top)
}

/// The tile at (x, y) DIP of the sheet for a grid of `cols` columns and `n` tiles, scrolled by `scroll`.
pub fn tile_at(x: f32, y: f32, w: f32, cols: usize, n: usize, scroll: f32) -> Option<usize> {
    let x0 = (w - cols as f32 * CELL) / 2.0;
    let (gx, gy) = (x - x0, y - GRID_TOP + scroll);
    if gx < 0.0 || gy < 0.0 || gx >= cols as f32 * CELL {
        return None;
    }
    let i = (gy / CELL) as usize * cols + (gx / CELL) as usize;
    (i < n).then_some(i)
}

pub struct Launchpad {
    win: Win,
    tb: TextBox,
    /// (name, target)
    tiles: Vec<(String, String)>,
    cols: usize,
    scroll: f32,
    target: f32,
    gliding: bool,
    last_frame: Instant,
    hover: Option<usize>,
    visible: bool,
    caret_on: bool,
    high: Option<u16>,
    icons: HashMap<(String, u32), Option<ID2D1Bitmap1>>,
    /// one glide, for the log line at its end: frames, paint ms (sum, max), worst gap between frames (ms), frames that came
    /// less than 2 ms after the one before (queued behind a slow paint)
    stats: (u32, f32, f32, f32, u32),
}

thread_local! {
    static INSTANCE: RefCell<Option<Rc<RefCell<Launchpad>>>> = const { RefCell::new(None) };
}

pub fn toggle() {
    let rc = INSTANCE.with_borrow_mut(|i| {
        if i.is_none() {
            match Launchpad::create() {
                Ok(l) => *i = Some(l),
                Err(e) => log::error!("launchpad: {e}"),
            }
        }
        i.clone()
    });
    if let Some(rc) = rc
        && let Ok(mut l) = rc.try_borrow_mut()
    {
        if l.visible { l.hide() } else { l.open() }
    }
}

pub fn close_all() {
    INSTANCE.with_borrow_mut(|i| {
        if let Some(rc) = i.take()
            && let Ok(l) = rc.try_borrow()
        {
            crate::pop::cut(l.win.hwnd);
            rf_glass::detach(l.win.hwnd.0 as isize);
            ui::unregister_panel(l.win.hwnd);
            unsafe {
                let _ = DestroyWindow(l.win.hwnd);
            }
        }
    });
}

impl Launchpad {
    fn create() -> windows::core::Result<Rc<RefCell<Launchpad>>> {
        let hwnd = ui::create_popup((0, 0, 800, 600), true)?;
        let l = Launchpad {
            win: Win::new(hwnd, 1.0)?,
            tb: TextBox::default(),
            tiles: Vec::new(),
            cols: 3,
            scroll: 0.0,
            target: 0.0,
            gliding: false,
            last_frame: Instant::now(),
            hover: None,
            visible: false,
            caret_on: true,
            high: None,
            icons: HashMap::new(),
            stats: Default::default(),
        };
        let rc = Rc::new(RefCell::new(l));
        ui::register_panel(hwnd, rc.clone());
        if !rf_glass::attach_with(hwnd.0 as isize, GlassOptions::window(true)) {
            log::warn!("launchpad: rf-glass did not attach, the sheet has no glass");
        }
        Ok(rc)
    }

    fn open(&mut self) {
        search::refresh_apps();
        let Some(mon) = ui::under_mouse() else { return };
        let (ww, wh) = (mon.work.right - mon.work.left, mon.work.bottom - mon.work.top);
        let (w, h, top) = sheet(ww, wh, mon.scale);
        self.win.scale = mon.scale;
        self.cols = cols_for(w as f32 / mon.scale);
        self.tb.clear();
        self.fill();
        self.scroll = 0.0;
        self.target = 0.0;
        unsafe {
            let _ = SetWindowPos(self.win.hwnd, Some(HWND_TOPMOST), mon.work.left + (ww - w) / 2, mon.work.top + top, w, h, SWP_NOACTIVATE);
        }
        self.win.resized(w, h);
        self.visible = true;
        self.caret_on = true;
        HELD.store(true, Ordering::Relaxed);
        unsafe {
            let _ = ShowWindow(self.win.hwnd, SW_SHOW);
            SetTimer(Some(self.win.hwnd), T_CARET, 530, None);
        }
        crate::pop::show(self.win.hwnd, &self.win.gfx.visual, &self.win.gfx.dcomp, GlassOptions::window(true), crate::pop::LAUNCHPAD);
        rf_glass::shown(self.win.hwnd.0 as isize);
        ui::force_foreground(self.win.hwnd);
        self.paint();
    }

    fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.gliding = false;
        HELD.store(false, Ordering::Relaxed);
        unsafe {
            let _ = KillTimer(Some(self.win.hwnd), T_CARET);
        }
        crate::anim::frames_off_for(self.win.hwnd, GLIDE);
        crate::pop::hide(self.win.hwnd);
        self.icons.clear();
    }

    /// Real apps only, filtered by the pill's text.
    fn fill(&mut self) {
        let q = self.tb.text.trim();
        let apps = if q.is_empty() { search::apps() } else { search::match_apps(q) };
        self.tiles = apps.into_iter().filter(|a| search::is_app(&a.1, &a.0)).map(|(n, id)| (n, format!("{}{id}", search::APPS_PREFIX))).collect();
        self.scroll = 0.0;
        self.target = 0.0;
    }

    fn view_h(&self) -> f32 {
        self.win.px.1 as f32 / self.win.scale - GRID_TOP - BOTTOM
    }

    fn max_scroll(&self) -> f32 {
        let rows = self.tiles.len().div_ceil(self.cols.max(1)) as f32;
        (rows * CELL - self.view_h()).max(0.0)
    }

    fn launch(&mut self, target: String) {
        self.hide();
        search::open(&target);
    }

    fn paint(&mut self) {
        if !self.visible {
            return;
        }
        let max_scroll = self.max_scroll();
        let (tb, tiles, cols, scroll, hover, caret_on) = (&self.tb, &self.tiles, self.cols, self.scroll, self.hover, self.caret_on);
        let icons = &mut self.icons;
        let r = self.win.draw(1.0, |c, w, h| {
            c.fill(R::new(0.0, 0.0, w, h), 0x3000_0000); // a touch of dim so the icons pop over busy wallpapers
            let pill = R::new((w - PILL_W) / 2.0, PILL_TOP, PILL_W, PILL_H);
            c.round(pill, 12.0, white(0x1C));
            c.outline(pill, 12.0, white(0x2A), 1.0);
            c.icon(Icon::Search, Style::icons(14.0, Align::Center), R::new(pill.x + 12.0, pill.y, 20.0, PILL_H), white(0xB3));
            let f = R::new(pill.x + 44.0, pill.y + 4.0, PILL_W - 56.0, PILL_H - 8.0);
            let style = Style::new(15.0, Weight::Normal, Align::Left);
            if tb.text.is_empty() {
                c.text("Buscar", style, f.offset(3.0, 0.0), white(0x73));
            } else {
                c.text(&tb.text, style, f, 0xFFFF_FFFF);
            }
            if caret_on {
                c.fill(R::new(f.x + ui::text_width(tb.before_caret(), style), f.y + 4.0, 1.5, f.h - 8.0), 0xFFFF_FFFF);
            }
            let view = R::new(0.0, GRID_TOP, w, h - GRID_TOP - BOTTOM);
            let layered = c.fade_clip(view, scroll.clamp(0.0, 32.0), (max_scroll - scroll).clamp(0.0, 32.0)); // edges fade only with tiles beyond them;
            let x0 = (w - cols as f32 * CELL) / 2.0;
            for (i, (name, target)) in tiles.iter().enumerate() {
                let (cx, cy) = (x0 + (i % cols) as f32 * CELL, GRID_TOP - scroll + (i / cols) as f32 * CELL);
                if cy + CELL < view.y || cy > view.bottom() {
                    continue;
                }
                let tile = R::new(cx + 6.0, cy + 6.0, CELL - 12.0, CELL - 12.0);
                if hover == Some(i) {
                    c.round(tile, 18.0, white(0x1A));
                }
                let big = ui::icon_bitmap(&c.dc, icons, target, crate::icons::LARGE).cloned();
                let img = match big {
                    Some(b) => Some(b),
                    None => ui::icon_bitmap(&c.dc, icons, target, crate::icons::SMALL).cloned(),
                };
                if let Some(b) = img {
                    c.bitmap(&b, R::new(cx + (CELL - 60.0) / 2.0, cy + 20.0, 60.0, 60.0), 1.0);
                }
                let label = R::new(cx + 12.0, cy + 86.0, CELL - 24.0, 34.0);
                c.clip(label);
                c.text(name, Style::new(12.0, Weight::Normal, Align::Center).wrapped(), label, 0xFFFF_FFFF);
                c.unclip();
            }
            c.unfade_clip(layered);
        });
        if let Err(e) = r {
            log::warn!("launchpad: draw failed: {e}");
        }
    }

    fn tile_under(&self, lp: LPARAM) -> Option<usize> {
        let s = self.win.scale;
        let (x, y) = ((((lp.0 & 0xFFFF) as i16) as f32) / s, ((((lp.0 >> 16) & 0xFFFF) as i16) as f32) / s);
        tile_at(x, y, self.win.px.0 as f32 / s, self.cols, self.tiles.len(), self.scroll)
    }

    fn retext(&mut self) {
        self.fill();
        self.caret_on = true;
        self.paint();
    }

    fn key(&mut self, vk: u16) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let ctrl = ui::key_down(ui::VK_CONTROL);
        match VIRTUAL_KEY(vk) {
            VK_ESCAPE => self.hide(),
            VK_RETURN => {
                if let Some(t) = self.tiles.first().map(|t| t.1.clone()) {
                    self.launch(t);
                }
                return true;
            }
            VK_BACK => {
                if self.tb.backspace() {
                    self.retext();
                }
            }
            VK_DELETE => {
                if self.tb.delete() {
                    self.retext();
                }
            }
            VK_LEFT => self.tb.left(),
            VK_RIGHT => self.tb.right(),
            VK_HOME => self.tb.home(),
            VK_END => self.tb.end(),
            VK_A if ctrl => self.tb.select_all(),
            VK_V if ctrl => {
                if let Some(t) = ui::get_clipboard(self.win.hwnd)
                    && self.tb.insert(t.lines().next().unwrap_or(""))
                {
                    self.retext();
                }
            }
            _ => return false,
        }
        self.paint();
        true
    }
}

impl Panel for Launchpad {
    fn msg(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_NCCALCSIZE if wp.0 != 0 => return Some(LRESULT(0)),
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => self.hide(),
            WM_SIZE => {
                self.win.resized((lp.0 & 0xFFFF) as i32, ((lp.0 >> 16) & 0xFFFF) as i32);
                self.paint();
            }
            WM_DPICHANGED => {
                self.win.scale = (wp.0 & 0xFFFF) as f32 / 96.0;
                return Some(LRESULT(0));
            }
            WM_TIMER => match wp.0 {
                T_CARET => {
                    self.caret_on = !self.caret_on;
                    self.paint();
                }
                _ => return None,
            },
            crate::anim::WM_FRAME => {
                if self.gliding {
                    let now = Instant::now();
                    let gap = now.duration_since(self.last_frame).as_secs_f32();
                    let dt = gap.min(0.05);
                    self.last_frame = now;
                    self.scroll = ui::glide(self.scroll, self.target, dt);
                    if self.scroll == self.target {
                        self.gliding = false;
                    }
                    self.paint();
                    if tracing() {
                        log::info!("trace frame {:.4} {:.1}", qpc_s(), self.scroll);
                    }
                    let st = &mut self.stats;
                    let ms = now.elapsed().as_secs_f32() * 1000.0;
                    st.0 += 1;
                    st.1 += ms;
                    st.2 = st.2.max(ms);
                    st.3 = st.3.max(gap * 1000.0);
                    st.4 += (gap < 0.002) as u32;
                    if !self.gliding {
                        log::info!(
                            "launchpad: glide {} frames, paint avg {:.1} max {:.1} ms, worst gap {:.1} ms, {} stale frames",
                            st.0,
                            st.1 / st.0 as f32,
                            st.2,
                            st.3,
                            st.4
                        );
                        self.stats = Default::default();
                    }
                }
                if !self.gliding {
                    crate::anim::frames_off_for(hwnd, GLIDE);
                }
                return Some(LRESULT(0));
            }
            WM_CHAR => {
                let u = wp.0 as u16;
                let ch = if (0xD800..0xDC00).contains(&u) {
                    self.high = Some(u);
                    return Some(LRESULT(0));
                } else if let Some(h) = self.high.take() {
                    String::from_utf16_lossy(&[h, u])
                } else {
                    String::from_utf16_lossy(&[u])
                };
                if !ui::key_down(ui::VK_CONTROL) && self.tb.insert(&ch) {
                    self.retext();
                }
                return Some(LRESULT(0));
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if self.key(wp.0 as u16) {
                    return Some(LRESULT(0));
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
                if tracing() {
                    let waited = unsafe { windows::Win32::System::SystemInformation::GetTickCount().wrapping_sub(GetMessageTime() as u32) };
                    log::info!("trace wheel {:.4} {delta} waited {waited} ms", qpc_s());
                }
                self.target = (if self.gliding { self.target } else { self.scroll } - delta * 1.2).clamp(0.0, self.max_scroll());
                if !self.gliding {
                    self.gliding = true;
                    self.last_frame = Instant::now();
                    crate::anim::frames_on_for(hwnd, GLIDE);
                }
                return Some(LRESULT(0));
            }
            WM_MOUSEMOVE => {
                let h = self.tile_under(lp);
                if h != self.hover {
                    self.hover = h;
                    self.paint();
                }
            }
            WM_LBUTTONUP => {
                match self.tile_under(lp) {
                    Some(i) => {
                        let t = self.tiles[i].1.clone();
                        self.launch(t);
                    }
                    None => {
                        // empty glass closes, like macOS (the pill is not empty glass)
                        let s = self.win.scale;
                        let (x, y) = ((((lp.0 & 0xFFFF) as i16) as f32) / s, ((((lp.0 >> 16) & 0xFFFF) as i16) as f32) / s);
                        let w = self.win.px.0 as f32 / s;
                        if !R::new((w - PILL_W) / 2.0, PILL_TOP, PILL_W, PILL_H).contains(x, y) {
                            self.hide();
                        }
                    }
                }
                return Some(LRESULT(0));
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_follow_the_width_between_3_and_8() {
        assert_eq!(cols_for(300.0), 3);
        assert_eq!(cols_for(1500.0), 8);
        assert_eq!(cols_for(1000.0), 6);
        assert_eq!(cols_for(5000.0), 8);
    }

    #[test]
    fn ultrawide_screens_get_a_centered_sheet() {
        // 3440x1400 work area at 100 %: the sheet is 1500 wide with a 16 px margin above
        assert_eq!(sheet(3440, 1400, 1.0), (1500, 1400 - 84 - 16, 16));
        // a narrow screen uses its whole width and no margin
        assert_eq!(sheet(1280, 720, 1.0), (1280, 720 - 84, 0));
        assert_eq!(sheet(1920, 1040, 1.5), (1920, 1040 - 126, 0));
    }

    #[test]
    fn tiles_are_found_by_row_and_column() {
        // 1500 wide, 8 columns: the grid fills 1056, starts at x = 222
        let (w, cols) = (1500.0, 8);
        let x0 = (w - 8.0 * CELL) / 2.0;
        assert_eq!(tile_at(x0 + 10.0, GRID_TOP + 10.0, w, cols, 20, 0.0), Some(0));
        assert_eq!(tile_at(x0 + CELL + 1.0, GRID_TOP + 1.0, w, cols, 20, 0.0), Some(1));
        assert_eq!(tile_at(x0 + 1.0, GRID_TOP + CELL + 1.0, w, cols, 20, 0.0), Some(8));
        assert_eq!(tile_at(x0 + 1.0, GRID_TOP + 1.0, w, cols, 20, CELL), Some(8), "scrolled one row");
        assert_eq!(tile_at(x0 + 5.0 * CELL, GRID_TOP + 2.0 * CELL + 1.0, w, cols, 20, 0.0), None, "past the last tile");
        assert_eq!(tile_at(x0 - 1.0, GRID_TOP + 1.0, w, cols, 20, 0.0), None, "left of the grid");
        assert_eq!(tile_at(x0 + 1.0, GRID_TOP - 1.0, w, cols, 20, 0.0), None, "above the grid");
    }
}
