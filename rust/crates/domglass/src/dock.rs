//! The dock of one monitor (C#: Dock). Bottom centre, floats over windows (reserves no space), hides below the edge and slides up
//! when the pointer touches the bottom edge. Pinned apps, then open apps, one icon per exe; a dot under open apps, an accent pill
//! under the focused one; a click launches, focuses, cycles or minimises. rf-glass behind, Direct2D in front (see bar.rs).

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
    D2D1_ROUNDED_RECT, ID2D1Bitmap1, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL;
use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, HGDIOBJ, ReleaseDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::bar::Gfx;
use crate::logic::{self, Click, DOCK_DIP, DOCK_GAP, DOCK_PAD, ICON, ITEM_W, Rect};
use crate::winlist::{self, Pins};

const CLASS: PCWSTR = w!("DomGlass.Dock");
const HOVER_TIMER: usize = 1;
const ANIM_TIMER: usize = 2;
const SLIDE_MS: f32 = 230.0;

struct Item {
    exe: String,
    launch: String,
    wins: Vec<HWND>,
}

pub struct Dock {
    hwnd: HWND,
    monitor: Rect,
    scale: f32,
    gfx: Gfx,
    items: Vec<Item>,
    focused: Option<HWND>,
    icons: HashMap<String, Option<ID2D1Bitmap1>>,
    signature: String,
    size: (i32, i32),
    x: i32,
    cur_y: i32,
    shown: bool,
    anim: Option<(Instant, i32, i32)>,
    last_near: Instant,
    accent: D2D1_COLOR_F,
}

thread_local! {
    pub static DOCKS: RefCell<Vec<Dock>> = const { RefCell::new(Vec::new()) };
    static PINS: RefCell<Pins> = const { RefCell::new(Pins::new()) };
    /// The session's order, shared by every dock (C#: Dock.Order).
    // ponytail: not saved yet; the C# keeps it in settings.json (DockOrder). Port with Settings.
    static ORDER: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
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

fn accent() -> D2D1_COLOR_F {
    let (mut c, mut opaque) = (0u32, windows::core::BOOL(0));
    if unsafe { DwmGetColorizationColor(&mut c, &mut opaque) }.is_err() {
        return D2D1_COLOR_F { r: 0.0, g: 0.47, b: 0.84, a: 1.0 };
    }
    let ch = |s: u32| ((c >> s) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r: ch(16), g: ch(8), b: ch(0), a: 1.0 }
}

impl Dock {
    pub fn open(monitor: Rect, scale: f32, fixed: bool) -> Result<Dock> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS,
                w!("DomGlass Dock"),
                WS_POPUP,
                monitor.l,
                monitor.b,
                100,
                100,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        let gfx = Gfx::new(hwnd)?;
        let mut d = Dock {
            hwnd,
            monitor,
            scale,
            gfx,
            items: Vec::new(),
            focused: None,
            icons: HashMap::new(),
            signature: String::new(),
            size: (0, 0),
            x: 0,
            cur_y: monitor.b,
            shown: true,
            anim: None,
            last_near: Instant::now(),
            accent: accent(),
        };
        d.refresh();
        d.cur_y = d.shown_y();
        d.place();
        if !rf_glass::attach(hwnd.0 as isize, true) {
            log::warn!("dock: rf-glass did not attach, the dock has no glass");
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // shows at start, then tucks away (C#); a fixed dock (tests) stays
            if !fixed {
                SetTimer(Some(hwnd), HOVER_TIMER, 80, None);
            }
        }
        rf_glass::shown(hwnd.0 as isize);
        d.draw_logged();
        Ok(d)
    }

    fn shown_y(&self) -> i32 {
        self.monitor.b - self.size.1 - (DOCK_GAP * self.scale).round() as i32
    }

    fn place(&self) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), self.x, self.cur_y, self.size.0, self.size.1, SWP_NOACTIVATE);
        }
    }

    /// The window list and the pins (C#: Dock.Refresh, every second): redraws only when something on the dock changed.
    pub fn refresh(&mut self) {
        let wins = winlist::windows();
        let pins: Vec<(String, String)> = PINS.with_borrow_mut(|p| p.get().iter().map(|p| (p.exe.clone(), p.launch.clone())).collect());
        let pinned: Vec<String> = pins.iter().map(|p| p.0.clone()).collect();
        let running: Vec<String> = wins.iter().map(|w| w.exe.clone()).collect();
        let order = ORDER.with_borrow_mut(|o| {
            logic::remember(o, &pinned);
            logic::remember(o, &running);
            o.clone()
        });
        let groups = logic::groups(&pinned, &running, &order);
        let fg = unsafe { GetForegroundWindow() };
        let sig = format!(
            "{}#{}#{:?}",
            groups.iter().map(|g| g.0.as_str()).collect::<Vec<_>>().join("|"),
            wins.iter().map(|w| format!("{:?}", w.hwnd.0)).collect::<Vec<_>>().join(","),
            fg.0
        );
        if sig == self.signature {
            return;
        }
        self.signature = sig;
        self.items = groups
            .into_iter()
            .map(|(exe, _)| Item {
                launch: pins.iter().find(|p| p.0.eq_ignore_ascii_case(&exe)).map_or_else(|| exe.clone(), |p| p.1.clone()),
                wins: wins.iter().filter(|w| w.exe.eq_ignore_ascii_case(&exe)).map(|w| w.hwnd).collect(),
                exe,
            })
            .collect();
        self.focused = Some(fg);
        let size = (
            (logic::dock_width(self.items.len()) * self.scale).ceil() as i32,
            (DOCK_DIP * self.scale).round() as i32,
        );
        if size != self.size {
            self.size = size;
            self.gfx.surface = None;
        }
        self.x = (self.monitor.l + self.monitor.r - size.0) / 2;
        if self.anim.is_none() {
            self.cur_y = if self.shown { self.shown_y() } else { self.monitor.b };
        }
        self.place();
        self.draw_logged();
    }

    fn draw_logged(&mut self) {
        if let Err(e) = self.draw() {
            log::warn!("dock: draw failed: {e}");
            self.gfx.surface = None;
        }
    }

    fn draw(&mut self) -> Result<()> {
        let (w, h) = (self.size.0 as u32, self.size.1 as u32);
        if w == 0 || h == 0 {
            return Ok(());
        }
        unsafe {
            if self.gfx.surface.is_none() {
                let s = self.gfx.dcomp.CreateSurface(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
                self.gfx.visual.SetContent(&s)?;
                self.gfx.surface = Some(s);
            }
            let surface = self.gfx.surface.clone().unwrap();
            let mut off = Default::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut off)?;
            let dpi = 96.0 * self.scale;
            dc.SetDpi(dpi, dpi);
            let (ox, oy) = (off.x as f32 / self.scale, off.y as f32 / self.scale);
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let white = dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
            let accent = dc.CreateSolidColorBrush(&self.accent, None)?;
            let top = 6.0;
            for (i, item) in self.items.iter().enumerate() {
                let x = ox + DOCK_PAD + ITEM_W * i as f32;
                if !self.icons.contains_key(&item.exe) {
                    let bmp = icon_bitmap(&dc, &item.exe, (ICON * self.scale).round() as u32, dpi);
                    self.icons.insert(item.exe.clone(), bmp);
                }
                if let Some(Some(b)) = self.icons.get(&item.exe) {
                    let dest = D2D_RECT_F { left: x + 7.0, top: oy + top, right: x + 7.0 + ICON, bottom: oy + top + ICON };
                    dc.DrawBitmap(b, Some(&dest), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                }
                // open: a small dot; focused: a wider accent pill (C#: Dock.Item)
                if !item.wins.is_empty() {
                    let active = self.focused.is_some_and(|f| item.wins.contains(&f));
                    let pw = if active { 14.0 } else { 4.0 };
                    let cx = x + ITEM_W / 2.0;
                    let y = oy + top + ICON + 4.0;
                    let r = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: cx - pw / 2.0, top: y, right: cx + pw / 2.0, bottom: y + 4.0 }, radiusX: 2.0, radiusY: 2.0 };
                    white.SetOpacity(0.6);
                    if active { dc.FillRoundedRectangle(&r, &accent) } else { dc.FillRoundedRectangle(&r, &white) }
                }
            }
            // separator, then the Launchpad
            let sx = ox + DOCK_PAD + ITEM_W * self.items.len() as f32 + 6.0;
            white.SetOpacity(0.25);
            dc.FillRectangle(&D2D_RECT_F { left: sx, top: oy + 14.0, right: sx + 1.0, bottom: oy + 50.0 }, &white);
            white.SetOpacity(1.0);
            let lx = sx + 7.0;
            let glyph: Vec<u16> = "\u{F0E2}".encode_utf16().collect(); // Segoe Fluent Icons: GridView
            dc.DrawText(&glyph, &self.gfx.icon_big, &D2D_RECT_F { left: lx, top: oy + top, right: lx + ITEM_W, bottom: oy + top + ICON }, &white, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            surface.EndDraw()?;
            self.gfx.dcomp.Commit()?;
        }
        Ok(())
    }

    fn on_click(&mut self, x_px: i32) {
        let x = x_px as f32 / self.scale;
        match logic::slot_at(x, self.items.len()) {
            Some(i) if i < self.items.len() => {
                let item = &self.items[i];
                let fg = unsafe { GetForegroundWindow() };
                let focused = item.wins.iter().position(|&h| h == fg);
                unsafe {
                    match logic::click(item.wins.len(), focused) {
                        Click::Launch => {
                            ShellExecuteW(None, w!("open"), &HSTRING::from(item.launch.as_str()), None, None, SW_SHOWNORMAL);
                        }
                        Click::Minimize(i) => {
                            let _ = ShowWindow(item.wins[i], SW_MINIMIZE);
                        }
                        Click::Focus(i) => {
                            let h = item.wins[i];
                            if IsIconic(h).as_bool() {
                                let _ = ShowWindow(h, SW_RESTORE);
                            }
                            let _ = SetForegroundWindow(h);
                        }
                    }
                }
            }
            // ponytail: the Launchpad is not ported yet
            Some(_) => log::info!("dock: Launchpad (not ported yet)"),
            None => {}
        }
        self.signature.clear(); // the focus changed: redraw at the next refresh
    }

    /// Every 80 ms (C#: Dock.Hover): the bottom edge or the dock under the pointer keeps it up; 700 ms away tucks it.
    fn hover(&mut self) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        let m = self.monitor;
        let on = m.contains(p.x, p.y);
        let at_edge = on && p.y >= m.b - 2;
        let pad = (24.0 * self.scale) as i32;
        let over = on && self.shown && p.x >= self.x - pad && p.x <= self.x + self.size.0 + pad && p.y >= self.shown_y() - pad;
        if at_edge || over {
            self.last_near = Instant::now();
        }
        if !self.shown && at_edge {
            self.slide(true);
        } else if self.shown && self.last_near.elapsed().as_millis() > 700 {
            self.slide(false);
        }
    }

    fn slide(&mut self, show: bool) {
        self.shown = show;
        let to = if show { self.shown_y() } else { self.monitor.b };
        self.anim = Some((Instant::now(), self.cur_y, to));
        unsafe {
            if show {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                rf_glass::shown(self.hwnd.0 as isize);
            }
            // ponytail: a 16 ms timer, not the display's vsync as the C# (CompositionTarget.Rendering); time-based, so the speed is right
            SetTimer(Some(self.hwnd), ANIM_TIMER, 16, None);
        }
    }

    fn step(&mut self) {
        let Some((start, from, to)) = self.anim else { return };
        let p = start.elapsed().as_millis() as f32 / SLIDE_MS;
        self.cur_y = from + ((to - from) as f32 * logic::ease_out(p)).round() as i32;
        self.place();
        if p >= 1.0 {
            self.anim = None;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), ANIM_TIMER);
                if !self.shown {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            }
        }
    }

    fn close(&self) {
        rf_glass::detach(self.hwnd.0 as isize);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The app's icon at `px` px as a Direct2D bitmap (C#: Icons.For), through the shell's image factory: the same icon Explorer shows.
fn icon_bitmap(dc: &ID2D1DeviceContext, exe: &str, px: u32, dpi: f32) -> Option<ID2D1Bitmap1> {
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(exe), None).ok()?;
        let hbmp = factory.GetImage(windows::Win32::Foundation::SIZE { cx: px as i32, cy: px as i32 }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: px as i32,
                biHeight: -(px as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (px * px * 4) as usize];
        let screen = GetDC(None);
        let lines = GetDIBits(screen, hbmp, 0, px, Some(pixels.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, screen);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        if lines == 0 {
            return None;
        }
        premultiply_if_straight(&mut pixels);
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        dc.CreateBitmap(D2D_SIZE_U { width: px, height: px }, Some(pixels.as_ptr() as *const _), px * 4, &props).ok()
    }
}

/// The shell gives some icons straight alpha and some premultiplied: a colour above its alpha can only be straight.
fn premultiply_if_straight(bgra: &mut [u8]) {
    let straight = bgra.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    if straight {
        for p in bgra.chunks_exact_mut(4) {
            let a = p[3] as u16;
            for c in &mut p[..3] {
                *c = ((*c as u16 * a + 127) / 255) as u8;
            }
        }
    }
}

fn with_dock(hwnd: HWND, f: impl FnOnce(&mut Dock)) {
    DOCKS.with_borrow_mut(|v| {
        if let Some(d) = v.iter_mut().find(|d| d.hwnd == hwnd) {
            f(d)
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == HOVER_TIMER => with_dock(hwnd, Dock::hover),
        WM_TIMER if wp.0 == ANIM_TIMER => with_dock(hwnd, Dock::step),
        WM_LBUTTONUP => with_dock(hwnd, |d| d.on_click((lp.0 & 0xFFFF) as i16 as i32)),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

pub fn close_all() {
    DOCKS.with_borrow_mut(|v| v.drain(..).for_each(|d| d.close()));
}

#[cfg(test)]
mod tests {
    #[test]
    fn premultiplies_only_straight_alpha() {
        let mut straight = vec![200, 100, 50, 128];
        super::premultiply_if_straight(&mut straight);
        assert_eq!(straight, vec![100, 50, 25, 128]);
        let mut pre = vec![100, 50, 25, 128];
        super::premultiply_if_straight(&mut pre);
        assert_eq!(pre, vec![100, 50, 25, 128]);
    }
}
