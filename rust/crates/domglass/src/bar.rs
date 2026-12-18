//! The top bar of one monitor (C#: ShellWindow + TopBar). A topmost tool window with no redirection bitmap, registered as an AppBar
//! so maximised windows stop under it. rf-glass draws the glass behind it; Direct2D draws the content into a DirectComposition
//! surface on top. Left: menu and the active window's title. Right: tray icons, arrow, now playing, battery, sound and network
//! (opens the control center), bell and clock (opens the notifications).
use std::cell::RefCell;
use std::sync::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_POSCHANGED, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, Result, w};

use crate::logic::{Rect, clock_text, top_strip};
use crate::media::{self, Cmd};
use crate::panel::{self, Kind};
use crate::topbar::{self, BTN_PAD, TRAY_CELL_H, TRAY_CELL_W, TRAY_ICON, Widths};
use crate::tray::{self, Click};
use crate::draw::{ACCENT, Fonts, R, T, Ui, white};
use crate::{actions, notif, sys};

/// What the pointer can be over.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Menu,
    Chevron,
    Tray(usize),
    Prev,
    Play,
    Next,
    Status,
    Notif,
}

/// Everything the bar shows: it redraws only when this changes.
#[derive(PartialEq)]
struct Shown {
    title: String,
    clock: String,
    battery: String,
    sound: &'static str,
    net: sys::Net,
    badge: bool,
    media: media::Snap,
    tray: Vec<(String, usize)>,
    hover: Option<Hit>,
    dragging: Option<String>,
    /// control center, notifications, tray flyout
    open: (bool, bool, bool),
}

pub struct Bar {
    pub hwnd: HWND,
    monitor: Rect,
    /// Hidden while an app is in full screen on this monitor (fullscreen.rs).
    game: bool,
    hmon: HMONITOR,
    scale: f32,
    size: (u32, u32),
    gfx: Gfx,
    fonts: Fonts,
    shown: Option<Shown>,
    n: u32,
    net: sys::Net,
    /// Where things were on the last draw (DIP), for the pointer.
    rects: Vec<(R, Hit)>,
    hover: Option<Hit>,
    /// A left press: what was under it, where, and the tray key when it was an icon.
    press: Option<(Hit, (f32, f32), Option<String>)>,
    drag: Option<String>,
}

pub(crate) struct Gfx {
    pub(crate) dcomp: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    pub(crate) visual: IDCompositionVisual2,
    pub(crate) surface: Option<IDCompositionSurface>,
    pub(crate) icon_big: IDWriteTextFormat,
}

/// What an event asks for once the bars are no longer borrowed (a menu, a panel, a click handed to an app).
enum Act {
    None,
    Menu(i32, i32),
    Toggle(Kind, HMONITOR, f32),
    Media(Cmd),
    Forward(String, Click),
    Drop(String, (i32, i32)),
}

thread_local! {
    pub static BARS: RefCell<Vec<Bar>> = const { RefCell::new(Vec::new()) };
    /// The arrow buttons in screen pixels: dropping an icon on one puts it inside the arrow.
    static CHEVRONS: RefCell<Vec<(isize, RECT)>> = const { RefCell::new(Vec::new()) };
}

/// Window handles of the bars, so other modules can ask for a redraw from anywhere (a panel closed itself).
static HWNDS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

const CLASS: PCWSTR = w!("DomGlass.Bar");
const APPBAR_MSG: u32 = WM_APP + 1;
const REFRESH_MSG: u32 = WM_APP + 2;
const MENU_Y: f32 = 3.0;
const MENU_H: f32 = 28.0;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// The bars, unless a call of ours up the stack has them borrowed (a message sent from inside ShowWindow, SetWindowPos, a menu).
fn try_bars<T>(f: impl FnOnce(&mut Vec<Bar>) -> T) -> Option<T> {
    BARS.with(|b| b.try_borrow_mut().ok().map(|mut v| f(&mut v)))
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

/// Asks every bar to look at its state again (a panel opened or closed, a tray icon changed).
pub fn invalidate() {
    if let Ok(h) = HWNDS.lock() {
        for &w in h.iter() {
            unsafe {
                let _ = PostMessageW(Some(HWND(w as *mut _)), REFRESH_MSG, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub fn chevron_rects() -> Vec<RECT> {
    CHEVRONS.with_borrow(|c| c.iter().map(|(_, r)| *r).collect())
}

/// `--open control|notifications|tray|menu`: opens a panel on the first bar's monitor without a click (tests).
pub fn open_panel(name: &str) {
    let first = BARS.with_borrow(|bars| bars.first().map(|b| (b.hmon, b.scale, b.hwnd)));
    let Some((hmon, scale, hwnd)) = first else { return };
    panel::PINNED.store(true, std::sync::atomic::Ordering::Relaxed);
    match name {
        "control" => panel::toggle(Kind::Control, hmon, scale),
        "notifications" => panel::toggle(Kind::Notifications, hmon, scale),
        "tray" => panel::toggle(Kind::Tray, hmon, scale),
        "menu" => {
            let mut wr = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut wr);
            }
            run_menu(hwnd, wr.left + (6.0 * scale) as i32, wr.top + (34.0 * scale) as i32);
        }
        other => log::warn!("--open {other}: unknown panel"),
    }
    refresh_all();
}

fn refresh_all() {
    BARS.with_borrow_mut(|bars| bars.iter_mut().for_each(Bar::refresh));
}

impl Bar {
    pub fn open(monitor: Rect, hmon: HMONITOR, scale: f32) -> Result<Bar> {
        let strip = top_strip(monitor, scale);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS,
                w!("DomGlass"),
                WS_POPUP,
                strip.l,
                strip.t,
                strip.r - strip.l,
                strip.b - strip.t,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        let gfx = Gfx::new(hwnd)?;
        let mut bar = Bar {
            hwnd,
            monitor,
            game: false,
            hmon,
            scale,
            size: (0, 0),
            gfx,
            fonts: Fonts::new()?,
            shown: None,
            n: 0,
            net: sys::net_kind(&sys::adapters()),
            rects: Vec::new(),
            hover: None,
            press: None,
            drag: None,
        };
        bar.reserve();
        // the glass goes behind our DirectComposition content (its own target, topmost = false)
        if !rf_glass::attach(hwnd.0 as isize, true) {
            log::warn!("bar: rf-glass did not attach, the bar has no glass");
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        rf_glass::shown(hwnd.0 as isize);
        if let Ok(mut h) = HWNDS.lock() {
            h.push(hwnd.0 as isize);
        }
        sys::volume_reload();
        bar.refresh();
        Ok(bar)
    }

    /// Asks the shell for the strip (C#: ShellWindow.Reposition) and moves into what it gives.
    fn reserve(&mut self) {
        let strip = top_strip(self.monitor, self.scale);
        let t = strip.b - strip.t;
        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: self.hwnd,
            uCallbackMessage: APPBAR_MSG,
            uEdge: ABE_TOP,
            rc: RECT { left: strip.l, top: strip.t, right: strip.r, bottom: strip.b },
            ..Default::default()
        };
        unsafe {
            if self.size == (0, 0) {
                SHAppBarMessage(ABM_NEW, &mut abd);
            }
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            abd.rc.bottom = abd.rc.top + t;
            SHAppBarMessage(ABM_SETPOS, &mut abd);
            let (w, h) = ((abd.rc.right - abd.rc.left) as u32, t as u32);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), abd.rc.left, abd.rc.top, w as i32, h as i32, SWP_NOACTIVATE);
            if (w, h) != self.size {
                self.size = (w, h);
                self.gfx.surface = None;
                self.shown = None;
            }
        }
    }

    fn close(&self) {
        let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        rf_glass::detach(self.hwnd.0 as isize);
        if let Ok(mut h) = HWNDS.lock() {
            h.retain(|w| *w != self.hwnd.0 as isize);
        }
        tray::forget_zones(self.hwnd.0 as isize);
    }

    /// Every 500 ms (C#: TopBar.Tick): clock, title, battery, volume, network, notifications badge, now playing.
    pub fn tick(&mut self) {
        let game = crate::fullscreen::covered(self.monitor);
        if game != self.game {
            self.game = game;
            unsafe {
                let _ = ShowWindow(self.hwnd, if game { SW_HIDE } else { SW_SHOWNOACTIVATE });
            }
            if !game {
                rf_glass::shown(self.hwnd.0 as isize);
            }
            log::info!("bar: full-screen app {}", if game { "in front, bar hidden" } else { "gone, bar back" });
        }
        if game {
            return;
        }
        if self.n % 4 == 0 {
            sys::volume_reload(); // the default output may change (headset, USB)
        }
        if self.n % 10 == 0 {
            self.net = sys::net_kind(&sys::adapters());
        }
        self.n += 1;
        self.refresh();
    }

    // ponytail: no tooltips (C#: "Central de controle", "Notificações", the song, each tray icon's title); a tooltips_class32 window
    // fed from `rects` on hover would add them. The arrow flips instead of turning over 220 ms.
    fn state(&self) -> Shown {
        let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let (no_batt, pct, online) = sys::power_status();
        let bar_icons = tray::on_bar();
        Shown {
            title: active_title(self.hmon),
            clock: clock_text(now.wDayOfWeek, now.wDay, now.wMonth, now.wHour, now.wMinute),
            battery: sys::battery_text(no_batt, pct, online),
            sound: sys::sound_glyph(if sys::volume_muted() { 0.0 } else { sys::volume_level() }),
            net: self.net,
            badge: notif::count() > 0,
            media: media::snapshot(),
            tray: bar_icons.iter().map(|i| (i.key.clone(), i.img.as_ref().map_or(0, |p| std::rc::Rc::as_ptr(p) as usize))).collect(),
            hover: self.hover,
            dragging: self.drag.clone(),
            open: (panel::is_open(Kind::Control), panel::is_open(Kind::Notifications), panel::is_open(Kind::Tray)),
        }
    }

    /// Redraws when something it shows changed.
    pub fn refresh(&mut self) {
        let s = self.state();
        if self.shown.as_ref() == Some(&s) {
            return;
        }
        if let Err(e) = self.draw(&s) {
            log::warn!("bar: draw failed: {e}");
            self.gfx.surface = None;
        }
        self.shown = Some(s);
    }

    fn draw(&mut self, s: &Shown) -> Result<()> {
        let (w, h) = self.size;
        let scale = self.scale;
        let hwnd = self.hwnd;
        let g = &mut self.gfx;
        let mut rects: Vec<(R, Hit)> = Vec::new();
        let zone: (RECT, Vec<(i32, i32, i32, i32)>, Vec<String>);
        let chevron: RECT;
        unsafe {
            if g.surface.is_none() {
                let sf = g.dcomp.CreateSurface(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
                g.visual.SetContent(&sf)?;
                g.surface = Some(sf);
            }
            let Some(surface) = g.surface.as_ref() else { return Ok(()) };
            let mut off = Default::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut off)?;
            // draw in DIP: the monitor's scale is the context's DPI
            let dpi = 96.0 * scale;
            dc.SetDpi(dpi, dpi);
            let mut ui = Ui::new(&dc, &self.fonts, off.x as f32 / scale, off.y as f32 / scale)?;
            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            ui.origin = (wr.left, wr.top);
            ui.scale = scale;
            ui.window = hwnd.0 as isize;
            ui.clear();
            let (wd, hd) = (w as f32 / scale, h as f32 / scale);
            let fonts = &self.fonts;
            let width_of = |s: &str, t: T| fonts.measure(s, &t, 2000.0).0.ceil();
            let plate = |ui: &Ui, r: R, hit: Hit| {
                if s.hover == Some(hit) {
                    ui.fill(r, 10.0, white(0x24 as f32 / 255.0));
                }
            };

            // left: the ≡ menu (Segoe Fluent Icons GlobalNavButton)
            let menu = R::new(6.0, MENU_Y, 32.0, MENU_H);
            plate(&ui, menu, Hit::Menu);
            ui.text("\u{E700}", menu, T::icon(14.0));
            rects.push((menu, Hit::Menu));

            // right: measure, then place from the right edge
            let bar_icons = tray::on_bar();
            let clock_w = width_of(&s.clock, T::ui(13.0));
            let status_content = width_of(s.sound, T::icon(14.0)) + 10.0 + width_of(sys::net_glyph(s.net), T::icon(14.0));
            let battery_w = if s.battery.is_empty() { 0.0 } else { width_of(&s.battery, T::ui(13.0)) };
            let song_w = if s.media.has() { width_of(&s.media.title, T::ui(12.0)).min(120.0) } else { 0.0 };
            let media_w = if s.media.has() {
                // border 1 + padding 8, icon, 6, song, prev/play/next (21 each, prev and next only when the player has them), padding 2, border 1
                1.0 + 8.0 + 12.0 + 6.0 + song_w + 21.0 * (1.0 + s.media.prev as u8 as f32 + s.media.next as u8 as f32) + 2.0 + 1.0
            } else {
                0.0
            };
            let p = topbar::place(
                wd,
                &Widths {
                    notif_content: 14.0 + 8.0 + clock_w,
                    status_content,
                    battery: battery_w,
                    media: media_w,
                    chevron_content: 14.0,
                    tray_icons: bar_icons.len(),
                },
            );

            // the active window's title, up to where the right side starts
            let title_l = 6.0 + 32.0 + 6.0;
            ui.text(&s.title, R::new(title_l, 0.0, topbar::title_width(title_l, p.tray.0), hd), T::ui(13.0).bold());

            // tray icons on the bar
            let mut cells = Vec::new();
            for (i, icon) in bar_icons.iter().enumerate() {
                let cell = R::new(p.tray.0 + i as f32 * TRAY_CELL_W, (hd - TRAY_CELL_H) / 2.0, TRAY_CELL_W, TRAY_CELL_H);
                plate(&ui, cell, Hit::Tray(i));
                if let Some(img) = &icon.img {
                    let a = if s.dragging.as_deref() == Some(icon.key.as_str()) { 0.35 } else { 1.0 };
                    ui.bitmap_alpha(R::new(cell.l + (TRAY_CELL_W - TRAY_ICON) / 2.0, cell.t + (TRAY_CELL_H - TRAY_ICON) / 2.0, TRAY_ICON, TRAY_ICON), img, a);
                }
                rects.push((cell, Hit::Tray(i)));
                let sc = ui.to_screen(cell);
                cells.push(sc);
            }
            let strip = R::new(p.tray.0, 0.0, p.tray.1 - p.tray.0, hd);
            let ss = ui.to_screen(strip);
            zone = (RECT { left: ss.0, top: ss.1, right: ss.2, bottom: ss.3 }, cells, bar_icons.iter().map(|i| i.key.clone()).collect());

            // the arrow, turned over while the flyout is open
            let chev = R::new(p.chevron.0, MENU_Y, p.chevron.1 - p.chevron.0, MENU_H);
            plate(&ui, chev, Hit::Chevron);
            ui.text(if s.open.2 { "\u{E70E}" } else { "\u{E70D}" }, chev, T::icon(14.0));
            rects.push((chev, Hit::Chevron));
            let cs = ui.to_screen(chev);
            chevron = RECT { left: cs.0, top: cs.1, right: cs.2, bottom: cs.3 };

            // now playing: a pill with the song and the buttons the player supports
            if let Some((l, r)) = p.media {
                let pill = R::new(l, (hd - 22.0) / 2.0, r - l, 22.0);
                ui.fill(pill, 11.0, white(0x1C as f32 / 255.0));
                ui.stroke(pill.inset(0.5), 11.0, white(0x22 as f32 / 255.0));
                let mut x = pill.l + 1.0 + 8.0;
                ui.text("\u{EC4F}", R::new(x, pill.t, 12.0, 22.0), T::icon(11.0).alpha(0.8));
                x += 12.0 + 6.0;
                ui.text(&s.media.title, R::new(x, pill.t, song_w, 22.0), T::ui(12.0));
                x += song_w;
                let mut small = |ui: &Ui, glyph: &str, hit: Hit| {
                    let b = R::new(x, pill.t, 21.0, 22.0);
                    plate(ui, b, hit);
                    ui.text(glyph, b, T::icon(11.0));
                    rects.push((b, hit));
                    x += 21.0;
                };
                if s.media.prev {
                    small(&ui, "\u{E892}", Hit::Prev);
                }
                small(&ui, if s.media.playing { "\u{E769}" } else { "\u{E768}" }, Hit::Play);
                if s.media.next {
                    small(&ui, "\u{E893}", Hit::Next);
                }
            }

            // battery
            if let Some((l, r)) = p.battery {
                ui.text(&s.battery, R::new(l, 0.0, r - l, hd), T::ui(13.0));
            }

            // sound + network: one tab, one click (opens the control center)
            let status = R::new(p.status.0, MENU_Y, p.status.1 - p.status.0, MENU_H);
            plate(&ui, status, Hit::Status);
            let sw = width_of(s.sound, T::icon(14.0));
            let nw = width_of(sys::net_glyph(s.net), T::icon(14.0));
            ui.text(s.sound, R::new(status.l + BTN_PAD, 0.0, sw, hd), T::icon(14.0).left());
            ui.text(sys::net_glyph(s.net), R::new(status.l + BTN_PAD + sw + 10.0, 0.0, nw, hd), T::icon(14.0).left());
            rects.push((status, Hit::Status));

            // bell + clock: one button; while the panel is open the clock lives in it (big), so the bar's fades out
            let notif_r = R::new(p.notif.0, MENU_Y, p.notif.1 - p.notif.0, MENU_H);
            plate(&ui, notif_r, Hit::Notif);
            let bell = R::new(notif_r.l + BTN_PAD, 0.0, 14.0, hd);
            ui.text("\u{EA8F}", bell, T::icon(14.0).left());
            if s.badge {
                ui.dot(bell.r - 0.5, hd / 2.0 - 9.5 + 2.5, 3.5, D2D1_ACCENT());
            }
            ui.text(&s.clock, R::new(bell.r + 8.0, 0.0, clock_w, hd), T::ui(13.0).alpha(if s.open.1 { 0.0 } else { 1.0 }));
            rects.push((notif_r, Hit::Notif));

            drop(ui);
            surface.EndDraw()?;
            g.dcomp.Commit()?;
        }
        self.rects = rects;
        let (rect, cells, keys) = zone;
        tray::register_zone(hwnd.0 as isize, rect, true, cells, keys);
        CHEVRONS.with_borrow_mut(|v| {
            v.retain(|(w, _)| *w != hwnd.0 as isize);
            v.push((hwnd.0 as isize, chevron));
        });
        Ok(())
    }

    fn hit_at(&self, at: (f32, f32)) -> Option<Hit> {
        self.rects.iter().rev().find(|(r, _)| r.contains(at.0, at.1)).map(|(_, h)| *h)
    }

    fn hit_key(&self, hit: Hit) -> Option<String> {
        match hit {
            Hit::Tray(i) => tray::on_bar().get(i).map(|v| v.key.clone()),
            _ => None,
        }
    }

    fn dip(&self, lp: LPARAM) -> (f32, f32) {
        let x = (lp.0 & 0xFFFF) as i16 as f32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
        (x / self.scale, y / self.scale)
    }

    fn cursor() -> (i32, i32) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        (p.x, p.y)
    }

    /// Mouse messages. Returns what to do once the bars are not borrowed, or None to leave the message to the default handler.
    fn on_mouse(&mut self, msg: u32, lp: LPARAM) -> Option<Act> {
        let at = self.dip(lp);
        match msg {
            WM_MOUSEMOVE => {
                let hit = self.hit_at(at);
                let mut act = Act::None;
                // a press that moves becomes a drag instead of a click on the app
                if self.drag.is_none() {
                    if let Some((Hit::Tray(_), from, Some(key))) = &self.press {
                        if (at.0 - from.0).abs() >= 6.0 || (at.1 - from.1).abs() >= 6.0 {
                            self.drag = Some(key.clone());
                            tray::DRAGGING.set(true);
                        }
                    }
                }
                // dragging an icon onto the arrow opens it
                if self.drag.is_some() && hit == Some(Hit::Chevron) && !panel::is_open(Kind::Tray) {
                    act = Act::Toggle(Kind::Tray, self.hmon, self.scale);
                }
                self.hover = hit;
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                unsafe {
                    let _ = TrackMouseEvent(&mut t);
                }
                self.refresh();
                Some(act)
            }
            WM_MOUSELEAVE => {
                if self.press.is_none() {
                    self.hover = None;
                    self.refresh();
                }
                Some(Act::None)
            }
            WM_LBUTTONDOWN => {
                let hit = self.hit_at(at);
                self.press = hit.map(|h| (h, at, self.hit_key(h)));
                unsafe {
                    SetCapture(self.hwnd);
                }
                Some(Act::None)
            }
            WM_LBUTTONUP => {
                unsafe {
                    let _ = ReleaseCapture();
                }
                let press = self.press.take();
                let hit = self.hit_at(at);
                self.hover = hit;
                if let Some(key) = self.drag.take() {
                    tray::DRAGGING.set(false);
                    self.refresh();
                    return Some(Act::Drop(key, Self::cursor()));
                }
                let (pressed, key) = match press {
                    Some((h, _, k)) => (Some(h), k),
                    None => (None, None),
                };
                if pressed.is_none() || pressed != hit {
                    self.refresh();
                    return Some(Act::None);
                }
                let wr = {
                    let mut r = RECT::default();
                    unsafe {
                        let _ = GetWindowRect(self.hwnd, &mut r);
                    }
                    r
                };
                Some(match hit {
                    Some(Hit::Menu) => Act::Menu(wr.left + (6.0 * self.scale) as i32, wr.top + ((MENU_Y + MENU_H + 3.0) * self.scale) as i32),
                    Some(Hit::Chevron) => Act::Toggle(Kind::Tray, self.hmon, self.scale),
                    Some(Hit::Status) => Act::Toggle(Kind::Control, self.hmon, self.scale),
                    Some(Hit::Notif) => Act::Toggle(Kind::Notifications, self.hmon, self.scale),
                    Some(Hit::Prev) => Act::Media(Cmd::Prev),
                    Some(Hit::Play) => Act::Media(Cmd::Toggle),
                    Some(Hit::Next) => Act::Media(Cmd::Next),
                    Some(Hit::Tray(_)) => key.map_or(Act::None, |k| Act::Forward(k, Click::Left)),
                    None => Act::None,
                })
            }
            WM_RBUTTONUP => {
                // right click on an icon goes to its app; anywhere else is the standard menu, like the Windows taskbar
                if let Some(Hit::Tray(i)) = self.hit_at(at) {
                    return Some(tray::on_bar().get(i).map_or(Act::None, |v| Act::Forward(v.key.clone(), Click::Right)));
                }
                let c = Self::cursor();
                Some(Act::Menu(c.0, c.1))
            }
            _ => None,
        }
    }
}

/// Runs what a mouse message asked for, with the bars free to be borrowed again (a menu runs its own message loop).
fn run(act: Act, hwnd: HWND) {
    match act {
        Act::None => {}
        Act::Menu(x, y) => run_menu(hwnd, x, y),
        Act::Toggle(kind, hmon, scale) => panel::toggle(kind, hmon, scale),
        Act::Media(c) => media::command(c),
        Act::Forward(key, click) => tray::forward(&key, click),
        Act::Drop(key, at) => tray::drop_at(&key, at, &chevron_rects()),
    }
    refresh_all();
}

/// The standard menu (C#: ShellWindow.StandardMenu): Task Manager, search, Launchpad, the two settings and quit.
// ponytail: a native Win32 menu: no glyph beside each item (the C# one had them) and it follows the system theme, not the glass. A menu
// popup of our own over `panel` would fix both.
fn run_menu(hwnd: HWND, x: i32, y: i32) {
    const ITEMS: [(u32, PCWSTR); 6] = [
        (1, w!("Gerenciador de Tarefas")),
        (2, w!("Pesquisar")),
        (3, w!("Launchpad")),
        (4, w!("Configurações do Windows")),
        (5, w!("Configurações do DomGlass")),
        (6, w!("Sair do DomGlass")),
    ];
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (id, text) in ITEMS {
            if id == 4 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let _ = AppendMenuW(menu, MF_STRING, id as usize, text);
        }
        // a menu only closes by itself when its owner is the foreground window
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN, x, y, Some(0), hwnd, None);
        let _ = DestroyMenu(menu);
        match cmd.0 {
            1 => sys::launch("taskmgr.exe"),
            2 => actions::open_search(),
            3 => actions::open_launchpad(),
            4 => sys::launch("ms-settings:"),
            5 => actions::open_settings(),
            6 => PostQuitMessage(0),
            _ => {}
        }
    }
}

#[allow(non_snake_case)]
fn D2D1_ACCENT() -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
    windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { r: ACCENT.0, g: ACCENT.1, b: ACCENT.2, a: 1.0 }
}

thread_local! {
    /// One D3D11 + Direct2D device for every window (the bar, the dock, the panels): a device of its own costs about 30 MB each.
    static D2D: RefCell<Option<ID2D1Device>> = const { RefCell::new(None) };
}

fn shared_d2d() -> Result<ID2D1Device> {
    if let Some(d) = D2D.with_borrow(|d| d.clone()) {
        return Ok(d);
    }
    unsafe {
        let mut d3d: Option<ID3D11Device> = None;
        D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
        let dxgi: IDXGIDevice = d3d.ok_or_else(windows::core::Error::empty)?.cast()?;
        let d2f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let d2d: ID2D1Device = d2f.CreateDevice(&dxgi)?;
        D2D.set(Some(d2d.clone()));
        Ok(d2d)
    }
}

impl Gfx {
    pub(crate) fn new(hwnd: HWND) -> Result<Gfx> {
        unsafe {
            let d2d = shared_d2d()?;
            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d)?;
            // topmost = true: above rf-glass's own target on this window
            let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = dcomp.CreateVisual()?;
            target.SetRoot(&visual)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fmt = |family: PCWSTR, weight, size: f32, align| -> Result<IDWriteTextFormat> {
                let f = dw.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("pt-BR"))?;
                f.SetTextAlignment(align)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                let sign = dw.CreateEllipsisTrimmingSign(&f)?;
                f.SetTrimming(&trim, &sign)?;
                Ok(f)
            };
            Ok(Gfx {
                icon_big: fmt(w!("Segoe Fluent Icons"), DWRITE_FONT_WEIGHT_NORMAL, 26.0, DWRITE_TEXT_ALIGNMENT_CENTER)?,
                dcomp,
                _target: target,
                visual,
                surface: None,
            })
        }
    }
}

/// The foreground window's title when it is an app window on this monitor (C#: WindowList.IsAppWindow && IsOn).
fn active_title(hmon: HMONITOR) -> String {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || !IsWindowVisible(fg).as_bool() || MonitorFromWindow(fg, MONITOR_DEFAULTTONULL) != hmon {
            return String::new();
        }
        let ex = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 || GetWindow(fg, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
            return String::new();
        }
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(fg, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        APPBAR_MSG if wp.0 as u32 == ABN_POSCHANGED => {
            let _ = try_bars(|bars| bars.iter_mut().filter(|b| b.hwnd == hwnd).for_each(Bar::reserve));
            LRESULT(0)
        }
        REFRESH_MSG => {
            let _ = try_bars(|bars| bars.iter_mut().filter(|b| b.hwnd == hwnd).for_each(Bar::refresh));
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP => {
            // a message sent from inside one of our own calls finds the bars borrowed: ignore it
            let act = try_bars(|bars| bars.iter_mut().find(|b| b.hwnd == hwnd).and_then(|b| b.on_mouse(msg, lp)));
            if let Some(Some(act)) = act {
                run(act, hwnd);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Takes every bar off the screen and gives the strip back to the shell.
pub fn close_all() {
    BARS.with_borrow_mut(|bars| {
        for b in bars.drain(..) {
            b.close();
            unsafe {
                let _ = DestroyWindow(b.hwnd);
            }
        }
    });
}
