//! Floating glass panels of the top (C#: GlassPopup): the control center, the notification panel and the tray flyout. One topmost
//! window each, created the first time it opens, glass from rf-glass behind and the content drawn with Direct2D (see `ui`) in front.
//! A panel hides when it loses focus (C#: Deactivated) and the bar's button toggles it.
use std::cell::{Cell, RefCell};
use std::time::Instant;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

use crate::bar::Gfx;
use crate::draw::{Fonts, R, Ui};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Control,
    Notifications,
    Tray,
}

/// What a panel shows. `frame` draws it and handles the pointer through `ui`; it runs on every redraw.
pub trait Content {
    /// Corner radius in DIP (C#: Surface(root, 18) for the control center, 8 for the others).
    fn radius(&self) -> f32;
    /// Width and height in DIP; the height may change between frames (rows that appear).
    fn size(&self) -> (f32, f32);
    /// About to show: refresh sources. `work_h` is the monitor's work area height in DIP.
    fn open(&mut self, work_h: f32, fonts: &Fonts);
    /// Every 250 ms while visible. True = redraw.
    fn tick(&mut self, fonts: &Fonts) -> bool;
    /// Hidden: stop what only runs while it is open.
    fn close(&mut self) {}
    fn frame(&mut self, ui: &Ui);
    /// Opens centred on the pointer instead of at the right edge (the tray flyout).
    fn centered_on_cursor(&self) -> bool {
        false
    }
    /// Stays open when it loses the focus (the app's own menu takes it); then it closes on a click outside.
    fn stay_open(&self) -> bool {
        false
    }
}

/// What the pointer did in one frame.
#[derive(Default, Clone, Copy)]
struct Ev {
    pressed: Option<(f32, f32)>,
    clicked: Option<(f32, f32)>,
    right: Option<(f32, f32)>,
    wheel: f32,
}

pub struct Panel {
    kind: Kind,
    hwnd: HWND,
    gfx: Gfx,
    fonts: Fonts,
    content: Box<dyn Content>,
    scale: f32,
    size_px: (u32, u32),
    visible: bool,
    glued: bool,
    mouse: Option<(f32, f32)>,
    down: bool,
    shown_at: Instant,
    /// Hover fades and sliding switches (`draw::Tweens`), and when the last frame was drawn.
    tweens: crate::draw::Tweens,
    painted: Instant,
}

thread_local! {
    static PANELS: RefCell<Vec<Panel>> = const { RefCell::new(Vec::new()) };
    /// Set when a panel opened or closed, so the bar redraws (chevron turned, clock faded).
    pub static CHANGED: Cell<bool> = const { Cell::new(false) };
}

const CLASS: PCWSTR = w!("DomGlass.Panel");
const POLL_TIMER: usize = 1;
/// Frame-clock id of the panels' little transitions (pop uses its own).
const TWEEN: u8 = 5;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// `--open` (tests): the panel opens without a click, so it never gets the focus; it stays until the program ends.
pub static PINNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The panels, unless a call of ours up the stack has them borrowed (a message sent from inside ShowWindow, SetWindowPos).
fn with_panels<T>(f: impl FnOnce(&mut Vec<Panel>) -> T) -> Option<T> {
    PANELS.with(|p| p.try_borrow_mut().ok().map(|mut v| f(&mut v)))
}

pub fn register_class() -> Result<()> {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
    }
    Ok(())
}

pub fn is_open(kind: Kind) -> bool {
    PANELS.try_with(|p| p.try_borrow().map(|ps| ps.iter().any(|p| p.kind == kind && p.visible)).unwrap_or(false)).unwrap_or(false)
}

/// Opens the panel on the monitor of `hmon`, or hides it when it is open (the bar's button).
pub fn toggle(kind: Kind, hmon: HMONITOR, scale: f32) {
    with_panels(|ps| {
    if let Some(p) = ps.iter_mut().find(|p| p.kind == kind) {
        if p.visible {
            p.hide();
        } else {
            p.show(hmon, scale);
        }
        return;
    }
    match Panel::create(kind) {
        Ok(mut p) => {
            p.show(hmon, scale);
            ps.push(p);
        }
        Err(e) => log::error!("panel {kind:?}: {e}"),
    }
    });
}

pub fn close_all() {
    PANELS.with_borrow_mut(|ps| {
        for p in ps.drain(..) {
            crate::pop::cut(p.hwnd);
            rf_glass::detach(p.hwnd.0 as isize);
            unsafe {
                let _ = DestroyWindow(p.hwnd);
            }
        }
    });
}

fn work_area(hmon: HMONITOR) -> RECT {
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return mi.rcWork;
        }
    }
    RECT { left: 0, top: 34, right: 1920, bottom: 1080 }
}

impl Panel {
    fn create(kind: Kind) -> Result<Panel> {
        let content: Box<dyn Content> = match kind {
            Kind::Control => Box::new(crate::control::ControlCenter::new()?),
            Kind::Notifications => Box::new(crate::notif::NotificationCenter::new()),
            Kind::Tray => Box::new(crate::tray::Flyout::new()),
        };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS,
                w!("DomGlass panel"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        let gfx = Gfx::new(hwnd)?;
        Ok(Panel {
            kind,
            hwnd,
            gfx,
            fonts: Fonts::new()?,
            content,
            scale: 1.0,
            size_px: (0, 0),
            visible: false,
            glued: false,
            mouse: None,
            down: false,
            shown_at: Instant::now(),
            tweens: Default::default(),
            painted: Instant::now(),
        })
    }

    fn show(&mut self, hmon: HMONITOR, scale: f32) {
        // the other panels give way, like the C# popups did by losing focus
        let work = work_area(hmon);
        self.scale = scale;
        self.content.open((work.bottom - work.top) as f32 / scale, &self.fonts);
        let (w, h) = self.content.size();
        let (wp, hp) = ((w * scale).round() as i32, (h * scale).ceil() as i32);
        let margin = (8.0 * scale) as i32;
        // C#: ShowAt(wa.Right - w - 8, wa.Top + 8)
        let mut x = work.right - wp - margin;
        if self.content.centered_on_cursor() {
            let mut c = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut c);
            }
            x = (c.x - wp / 2).clamp(work.left + margin, (work.right - wp - margin).max(work.left + margin));
        }
        let y = work.top + margin;
        self.size_px = (wp as u32, hp as u32);
        self.gfx.surface = None;
        unsafe {
            let pref = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, size_of_val(&pref) as u32);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, wp, hp, SWP_NOACTIVATE);
        }
        let radius_px = self.content.radius() * scale;
        let opts = rf_glass::GlassOptions { radius_px: Some(radius_px), cut_corners: true, ..rf_glass::GlassOptions::window(true) };
        if !self.glued {
            self.glued = rf_glass::attach_with(self.hwnd.0 as isize, opts);
            if !self.glued {
                log::warn!("panel {:?}: rf-glass did not attach", self.kind);
            }
        } else {
            rf_glass::set_options(self.hwnd.0 as isize, opts);
        }
        self.visible = true;
        self.shown_at = Instant::now();
        self.mouse = None;
        self.down = false;
        self.tweens.clear(); // a panel opens still: no fades left over from last time
        self.paint();
        let style = if self.content.centered_on_cursor() { crate::pop::PANEL_CENTER_TOP } else { crate::pop::PANEL_RIGHT };
        crate::pop::show(self.hwnd, &self.gfx.visual, &self.gfx.dcomp, opts, style);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            SetTimer(Some(self.hwnd), POLL_TIMER, if self.content.stay_open() { 100 } else { 250 }, None);
        }
        rf_glass::shown(self.hwnd.0 as isize);
        CHANGED.set(true);
    }

    fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.content.close();
        unsafe {
            let _ = KillTimer(Some(self.hwnd), POLL_TIMER);
        }
        crate::pop::hide(self.hwnd);
        crate::anim::frames_off_for(self.hwnd, TWEEN);
        self.tweens.moving = false;
        CHANGED.set(true);
    }

    /// One frame. `clicked`/`pressed` are only set for the frame that carries that event.
    fn frame(&mut self, ev: Ev) {
        if !self.visible {
            return;
        }
        self.paint_with(ev);
        // a row appeared or went away: grow or shrink downward
        let (w, h) = self.content.size();
        let (wp, hp) = ((w * self.scale).round() as u32, (h * self.scale).ceil() as u32);
        if (wp, hp) != self.size_px {
            self.size_px = (wp, hp);
            self.gfx.surface = None;
            unsafe {
                let _ = SetWindowPos(self.hwnd, None, 0, 0, wp as i32, hp as i32, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            self.paint();
        }
    }

    fn paint(&mut self) {
        self.paint_with(Ev::default());
    }

    fn paint_with(&mut self, ev: Ev) {
        let mut close = false;
        if let Err(e) = self.draw(ev, &mut close) {
            log::warn!("panel {:?}: draw failed: {e}", self.kind);
            self.gfx.surface = None;
        }
        if close {
            self.hide();
        }
    }

    fn draw(&mut self, ev: Ev, close: &mut bool) -> Result<()> {
        let (w, h) = self.size_px;
        let scale = self.scale;
        let g = &mut self.gfx;
        unsafe {
            if g.surface.is_none() {
                let s = g.dcomp.CreateSurface(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
                g.visual.SetContent(&s)?;
                g.surface = Some(s);
            }
            let Some(surface) = g.surface.as_ref() else { return Ok(()) };
            let mut off = Default::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut off)?;
            let dpi = 96.0 * scale;
            dc.SetDpi(dpi, dpi);
            let mut ui = Ui::new(&dc, &self.fonts, off.x as f32 / scale, off.y as f32 / scale)?;
            ui.mouse = self.mouse;
            ui.down = self.down;
            ui.pressed = ev.pressed;
            ui.clicked = ev.clicked;
            ui.right_clicked = ev.right;
            ui.wheel = ev.wheel;
            ui.window = self.hwnd.0 as isize;
            ui.size = (w as f32 / scale, h as f32 / scale);
            ui.scale = scale;
            let mut wr = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut wr);
            ui.origin = (wr.left, wr.top);
            let mut cp = POINT::default();
            ui.cursor = GetCursorPos(&mut cp).ok().map(|_| (cp.x, cp.y));
            // a transition already running steps by the real time; one starting now takes a 60 Hz step, not the idle gap
            let now = Instant::now();
            let mut tw = std::mem::take(&mut self.tweens);
            tw.dt = if tw.moving { now.duration_since(self.painted).as_secs_f32().min(0.05) } else { 1.0 / 60.0 };
            tw.moving = false;
            self.painted = now;
            ui.tw = std::cell::RefCell::new(tw);
            ui.clear();
            let (wd, hd) = (w as f32 / scale, h as f32 / scale);
            ui.surface(R::new(0.0, 0.0, wd, hd), self.content.radius());
            self.content.frame(&ui);
            *close = ui.close.get();
            self.tweens = ui.tw.replace(Default::default());
            if self.tweens.moving {
                crate::anim::frames_on_for(self.hwnd, TWEEN);
            } else {
                crate::anim::frames_off_for(self.hwnd, TWEEN);
            }
            drop(ui);
            surface.EndDraw()?;
            g.dcomp.Commit()?;
        }
        Ok(())
    }

    /// The tray flyout stays open while an app's menu has the focus: it closes on a click outside, with no menu up (C#: the 100 ms watch).
    fn watch_outside(&mut self) {
        unsafe {
            let down = (GetAsyncKeyState(0x01) as u16 | GetAsyncKeyState(0x02) as u16) & 0x8000 != 0;
            if !down || crate::tray::DRAGGING.get() || FindWindowW(w!("#32768"), PCWSTR::null()).is_ok() {
                return;
            }
            let (mut c, mut r) = (POINT::default(), RECT::default());
            let _ = GetCursorPos(&mut c);
            let _ = GetWindowRect(self.hwnd, &mut r);
            if c.x < r.left || c.x >= r.right || c.y < r.top || c.y >= r.bottom {
                self.hide();
            }
        }
    }

    fn client_dip(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
        (x / self.scale, y / self.scale)
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == crate::anim::WM_FRAME {
        crate::pop::frame(hwnd);
        with_panels(|ps| {
            if let Some(p) = ps.iter_mut().find(|p| p.hwnd == hwnd && p.visible && p.tweens.moving) {
                p.frame(Ev::default());
            }
        });
        return LRESULT(0);
    }
    // a message sent from inside one of our own calls (ShowWindow, SetWindowPos) finds the list borrowed: default handling
    match with_panels(|ps| ps.iter_mut().find(|p| p.hwnd == hwnd).map(|p| on_message(p, hwnd, msg, wp, lp))) {
        Some(Some(r)) => r,
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn on_message(p: &mut Panel, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE if (wp.0 & 0xFFFF) == 0 => {
            if !p.content.stay_open() && !PINNED.load(std::sync::atomic::Ordering::Relaxed) {
                p.hide();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                POLL_TIMER => {
                    if p.content.stay_open() {
                        p.watch_outside();
                    }
                    // never got the focus (the foreground lock said no): do not stay open forever
                    if !p.content.stay_open() && !PINNED.load(std::sync::atomic::Ordering::Relaxed) && p.shown_at.elapsed().as_millis() > 600 && unsafe { GetForegroundWindow() } != p.hwnd {
                        p.hide();
                    } else if p.content.tick(&p.fonts) {
                        p.frame(Ev::default());
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            p.mouse = Some(p.client_dip(lp));
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut t);
            }
            p.frame(Ev::default());
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            p.mouse = None;
            p.frame(Ev::default());
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let at = p.client_dip(lp);
            p.mouse = Some(at);
            p.down = true;
            unsafe {
                SetCapture(hwnd);
            }
            p.frame(Ev { pressed: Some(at), ..Default::default() });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let at = p.client_dip(lp);
            p.mouse = Some(at);
            p.down = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            p.frame(Ev { clicked: Some(at), ..Default::default() });
            p.frame(Ev::default());
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let at = p.client_dip(lp);
            p.mouse = Some(at);
            p.frame(Ev { right: Some(at), ..Default::default() });
            p.frame(Ev::default());
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == 0x1B => {
            p.hide();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            p.mouse = Some((pt.x as f32 / p.scale, pt.y as f32 / p.scale));
            let notches = ((wp.0 >> 16) as i16) as f32 / 120.0;
            p.frame(Ev { wheel: notches, ..Default::default() });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
