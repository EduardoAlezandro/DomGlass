//! The shell's context menus in glass (C#: the glass popup menus), in place of the grey Win32 ones: a Lucide icon beside each item,
//! a highlight that slides from row to row on a spring, the pop transition (pop.rs) in and out.
//!
//! `pick` is modal like `TrackPopupMenu(TPM_RETURNCMD)`: it runs the message loop until a choice is made or the menu loses the
//! focus, and returns the chosen id. Call it with no borrow held that a message could need (the loop dispatches everything).
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rf_glass::GlassOptions;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::anim::{self, Clock, Spring};
use crate::lucide::Icon;
use crate::ui::{self, Align, Panel, R, Style, Weight, Win, white};

const ROW: f32 = 30.0;
const SEP: f32 = 9.0;
const PAD: f32 = 6.0;
const RADIUS: f32 = 12.0;
const LABEL: Style = Style::new(13.5, Weight::Normal, Align::Left);
const ICON: Style = Style::icons(15.0, Align::Center);
/// The frame clock's id of the sliding highlight.
const HL: u8 = 3;

/// One line of a menu. A separator has no label.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: usize,
    pub label: String,
    pub icon: Option<Icon>,
    pub enabled: bool,
}

pub fn item(id: usize, label: &str, icon: Option<Icon>) -> Entry {
    Entry { id, label: label.into(), icon, enabled: true }
}

pub fn disabled(id: usize, label: &str, icon: Option<Icon>) -> Entry {
    Entry { enabled: false, ..item(id, label, icon) }
}

pub fn sep() -> Entry {
    Entry { id: 0, label: String::new(), icon: None, enabled: false }
}

impl Entry {
    fn is_sep(&self) -> bool {
        self.label.is_empty()
    }
    fn h(&self) -> f32 {
        if self.is_sep() { SEP } else { ROW }
    }
}

/// Which corner of the menu sits at the point it is shown at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
}

/// A label and its shortcut: "Copiar\tCtrl+C" (the Win32 menu convention) shows "Ctrl+C" dimmed at the right.
pub fn split(label: &str) -> (&str, &str) {
    label.split_once('\t').unwrap_or((label, ""))
}

/// The menu's size in DIP.
pub fn size(items: &[Entry]) -> (f32, f32) {
    let text = items
        .iter()
        .map(|e| {
            let (l, k) = split(&e.label);
            ui::text_width(l, LABEL) + if k.is_empty() { 0.0 } else { 28.0 + ui::text_width(k, LABEL) }
        })
        .fold(0.0, f32::max);
    ((PAD + 8.0 + 30.0 + text + 24.0 + PAD).max(200.0).ceil(), (2.0 * PAD + items.iter().map(Entry::h).sum::<f32>()).ceil())
}

/// The top of each row, from the menu's top (DIP).
pub fn tops(items: &[Entry]) -> Vec<f32> {
    items
        .iter()
        .scan(PAD, |y, e| {
            let t = *y;
            *y += e.h();
            Some(t)
        })
        .collect()
}

/// The row at `y` that can be chosen.
pub fn row_at(items: &[Entry], y: f32) -> Option<usize> {
    let t = tops(items);
    (0..items.len()).find(|&i| items[i].enabled && !items[i].is_sep() && y >= t[i] && y < t[i] + items[i].h())
}

/// The next row that can be chosen `dir` (+1 / -1) from `from`, round the menu.
pub fn step(items: &[Entry], from: Option<usize>, dir: i32) -> Option<usize> {
    let n = items.len() as i32;
    if n == 0 {
        return None;
    }
    let mut i = from.map_or(if dir > 0 { -1 } else { n }, |f| f as i32);
    for _ in 0..n {
        i = (i + dir).rem_euclid(n);
        if items[i as usize].enabled && !items[i as usize].is_sep() {
            return Some(i as usize);
        }
    }
    from
}

/// The menu's top-left (px) for `at` and `corner`, kept inside `work` (l, t, r, b).
pub fn place(at: (i32, i32), corner: Corner, w: i32, h: i32, work: (i32, i32, i32, i32)) -> (i32, i32) {
    let (x, y) = match corner {
        Corner::TopLeft => (at.0, at.1),
        Corner::TopRight => (at.0 - w, at.1),
        Corner::BottomLeft => (at.0, at.1 - h),
    };
    (x.clamp(work.0, (work.2 - w).max(work.0)), y.clamp(work.1, (work.3 - h).max(work.1)))
}

struct Menu {
    win: Win,
    items: Vec<Entry>,
    hover: Option<usize>,
    /// the highlight's top (DIP), sliding
    hl: Spring,
    clock: Clock,
    /// set when the menu is done: the chosen id, or None
    done: Rc<Cell<Option<Option<usize>>>>,
    open: bool,
}

thread_local! {
    static MENU: RefCell<Option<Rc<RefCell<Menu>>>> = const { RefCell::new(None) };
}

fn glass(scale: f32) -> GlassOptions {
    GlassOptions { radius_px: Some(RADIUS * scale), cut_corners: true, ..GlassOptions::window(true) }
}

fn instance() -> Option<Rc<RefCell<Menu>>> {
    MENU.with_borrow_mut(|m| {
        if m.is_none() {
            let made = ui::create_popup((0, 0, 10, 10), true).and_then(|h| {
                let win = Win::new(h, 1.0)?;
                Ok(Menu { win, items: Vec::new(), hover: None, hl: Spring::new(0.0, anim::SNAPPY), clock: Clock::new(), done: Rc::new(Cell::new(None)), open: false })
            });
            match made {
                Ok(menu) => {
                    let hwnd = menu.win.hwnd;
                    let rc = Rc::new(RefCell::new(menu));
                    ui::register_panel(hwnd, rc.clone());
                    if !rf_glass::attach_with(hwnd.0 as isize, glass(1.0)) {
                        log::warn!("menu: rf-glass did not attach");
                    }
                    *m = Some(rc);
                }
                Err(e) => log::warn!("menu: {e}"),
            }
        }
        m.clone()
    })
}

/// Shows `items` with `corner` at `at` (screen px) and waits for the choice. None: closed without one.
pub fn pick(at: (i32, i32), corner: Corner, items: Vec<Entry>) -> Option<usize> {
    let rc = instance()?;
    let (hwnd, done) = {
        let mut m = rc.try_borrow_mut().ok()?;
        let mon = ui::monitor_at(at.0, at.1)?;
        let s = mon.scale;
        let (w, h) = size(&items);
        let (wp, hp) = ((w * s).round() as i32, (h * s).round() as i32);
        let work = (mon.work.left + 4, mon.work.top + 4, mon.work.right - 4, mon.work.bottom - 4);
        let (x, y) = place(at, corner, wp, hp, work);
        m.items = items;
        m.hover = None;
        m.win.scale = s;
        m.open = true;
        m.done.set(None);
        unsafe {
            let _ = SetWindowPos(m.win.hwnd, Some(HWND_TOPMOST), x, y, wp, hp, SWP_NOACTIVATE);
        }
        m.win.resized(wp, hp);
        rf_glass::set_options(m.win.hwnd.0 as isize, glass(s));
        m.paint();
        unsafe {
            let _ = ShowWindow(m.win.hwnd, SW_SHOW);
        }
        let anchor = match corner {
            Corner::TopLeft => (0.0, 0.0),
            Corner::TopRight => (1.0, 0.0),
            Corner::BottomLeft => (0.0, 1.0),
        };
        crate::pop::show(m.win.hwnd, &m.win.gfx.visual, &m.win.gfx.dcomp, glass(s), crate::pop::Style { anchor, from: 0.92 });
        rf_glass::shown(m.win.hwnd.0 as isize);
        (m.win.hwnd, m.done.clone())
    };
    ui::force_foreground(hwnd);
    // the menu's own loop, like TrackPopupMenu's
    let mut msg = MSG::default();
    while done.get().is_none() {
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            unsafe { PostQuitMessage(msg.wParam.0 as i32) }; // WM_QUIT belongs to the main loop: hand it back
            if let Ok(mut m) = rc.try_borrow_mut() {
                m.close(None);
            }
            break;
        }
        // a command for the main loop (--exit, --open) closes the menu and goes on to it, instead of being lost here
        if msg.hwnd.is_invalid() && msg.message == crate::ipc::WM_OPEN {
            unsafe {
                let _ = PostThreadMessageW(windows::Win32::System::Threading::GetCurrentThreadId(), msg.message, msg.wParam, msg.lParam);
            }
            if let Ok(mut m) = rc.try_borrow_mut() {
                m.close(None);
            }
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    done.get().flatten()
}

impl Menu {
    fn close(&mut self, choice: Option<usize>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.done.set(Some(choice));
        anim::frames_off_for(self.win.hwnd, HL);
        crate::pop::hide(self.win.hwnd);
    }

    fn set_hover(&mut self, i: Option<usize>) {
        if i == self.hover {
            return;
        }
        let first = self.hover.is_none();
        self.hover = i;
        if let Some(i) = i {
            let y = tops(&self.items)[i];
            if first {
                self.hl.snap(y);
            } else {
                self.hl.to(y);
                self.clock.tick();
                anim::frames_on_for(self.win.hwnd, HL);
            }
        }
        self.paint();
    }

    fn paint(&mut self) {
        let (items, hover, hl) = (&self.items, self.hover, self.hl.pos);
        let r = self.win.draw(1.0, |c, w, h| {
            let full = R::new(0.0, 0.0, w, h);
            c.round(full, RADIUS, 0xA61E_1818);
            c.outline(full, RADIUS, white(0x40), 1.0);
            if hover.is_some() {
                c.round(R::new(PAD, hl, w - 2.0 * PAD, ROW), 7.0, white(0x2A));
            }
            for (e, y) in items.iter().zip(tops(items)) {
                if e.is_sep() {
                    c.fill(R::new(PAD + 10.0, y + SEP / 2.0, w - 2.0 * PAD - 20.0, 1.0), white(0x26));
                    continue;
                }
                let ink = if e.enabled { 0xFFFF_FFFF } else { white(0x66) };
                if let Some(icon) = e.icon {
                    c.icon(icon, ICON, R::new(PAD + 8.0, y, 22.0, ROW), if e.enabled { white(0xE0) } else { white(0x55) });
                }
                let (label, keys) = split(&e.label);
                let row = R::new(PAD + 8.0 + 30.0, y, w - 2.0 * PAD - 46.0, ROW);
                c.text(label, LABEL, row, ink);
                if !keys.is_empty() {
                    c.text(keys, Style { align: Align::Right, ..LABEL }, row, white(if e.enabled { 0x80 } else { 0x40 }));
                }
            }
        });
        if let Err(e) = r {
            log::warn!("menu: draw: {e}");
        }
    }

    fn at(&self, lp: LPARAM) -> (f32, f32) {
        let s = self.win.scale;
        (((lp.0 & 0xFFFF) as i16) as f32 / s, (((lp.0 >> 16) & 0xFFFF) as i16) as f32 / s)
    }
}

impl Panel for Menu {
    fn msg(&mut self, _hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            anim::WM_FRAME => {
                let dt = self.clock.tick();
                if !self.hl.step(dt) {
                    anim::frames_off_for(self.win.hwnd, HL);
                }
                self.paint();
            }
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => self.close(None),
            WM_MOUSEMOVE if self.open => {
                let (_, y) = self.at(lp);
                let i = row_at(&self.items, y);
                if i.is_some() {
                    self.set_hover(i);
                }
            }
            WM_LBUTTONUP | WM_RBUTTONUP if self.open => {
                let (_, y) = self.at(lp);
                if let Some(i) = row_at(&self.items, y) {
                    let id = self.items[i].id;
                    self.close(Some(id));
                }
            }
            WM_KEYDOWN if self.open => match wp.0 as u16 {
                k if k == VK_DOWN.0 => self.set_hover(step(&self.items, self.hover, 1)),
                k if k == VK_UP.0 => self.set_hover(step(&self.items, self.hover, -1)),
                k if k == VK_RETURN.0 || k == VK_SPACE.0 => {
                    let choice = self.hover.map(|i| self.items[i].id);
                    if choice.is_some() {
                        self.close(choice);
                    }
                }
                k if k == VK_ESCAPE.0 => self.close(None),
                _ => return None,
            },
            WM_MOUSEACTIVATE => return Some(LRESULT(MA_ACTIVATE as isize)),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

pub fn close_all() {
    MENU.with_borrow_mut(|m| {
        if let Some(rc) = m.take()
            && let Ok(mut menu) = rc.try_borrow_mut()
        {
            menu.close(None);
            crate::pop::cut(menu.win.hwnd);
            rf_glass::detach(menu.win.hwnd.0 as isize);
            ui::unregister_panel(menu.win.hwnd);
            unsafe {
                let _ = DestroyWindow(menu.win.hwnd);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_splits_label_and_shortcut() {
        assert_eq!(split("Copiar\tCtrl+C"), ("Copiar", "Ctrl+C"));
        assert_eq!(split("Sair"), ("Sair", ""));
    }

    fn sample() -> Vec<Entry> {
        vec![item(1, "Um", None), disabled(2, "Dois", None), sep(), item(3, "Três", Some(Icon::X))]
    }

    #[test]
    fn rows_stack_with_thin_separators() {
        let v = sample();
        assert_eq!(tops(&v), vec![PAD, PAD + ROW, PAD + 2.0 * ROW, PAD + 2.0 * ROW + SEP]);
        assert_eq!(size(&v).1, (2.0 * PAD + 3.0 * ROW + SEP).ceil());
        assert!(size(&v).0 >= 200.0);
    }

    #[test]
    fn only_enabled_rows_are_picked() {
        let v = sample();
        assert_eq!(row_at(&v, PAD + 1.0), Some(0));
        assert_eq!(row_at(&v, PAD + ROW + 1.0), None, "disabled");
        assert_eq!(row_at(&v, PAD + 2.0 * ROW + 1.0), None, "separator");
        assert_eq!(row_at(&v, PAD + 2.0 * ROW + SEP + 1.0), Some(3));
        assert_eq!(row_at(&v, 0.0), None);
    }

    #[test]
    fn keys_skip_what_cannot_be_chosen_and_wrap() {
        let v = sample();
        assert_eq!(step(&v, None, 1), Some(0));
        assert_eq!(step(&v, Some(0), 1), Some(3));
        assert_eq!(step(&v, Some(3), 1), Some(0));
        assert_eq!(step(&v, None, -1), Some(3));
        assert_eq!(step(&[sep()], None, 1), None);
    }

    #[test]
    fn the_menu_stays_in_the_work_area() {
        let work = (0, 34, 1920, 1080);
        assert_eq!(place((100, 100), Corner::TopLeft, 200, 150, work), (100, 100));
        assert_eq!(place((100, 100), Corner::TopRight, 200, 150, work), (0, 100));
        assert_eq!(place((1900, 1060), Corner::BottomLeft, 200, 150, work), (1720, 910));
        assert_eq!(place((10, 0), Corner::TopLeft, 200, 150, work), (10, 34));
    }
}
