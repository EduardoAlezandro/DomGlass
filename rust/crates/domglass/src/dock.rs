//! The dock of one monitor (C#: Dock). Bottom centre, floats over windows (reserves no space), hides below the edge and slides up
//! when the pointer touches the bottom edge. Pinned apps, then open apps, one icon per exe; a dot under open apps, an accent pill
//! under the focused one; click launches, focuses, cycles or minimises; right click opens the menu; drag reorders; the Launchpad
//! tile ends the row; resting on an icon shows its windows (previews.rs). rf-glass behind, Direct2D in front (see bar.rs).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT, ID2D1Bitmap1,
    ID2D1DeviceContext,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, HGDIOBJ, ReleaseDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::bar::Gfx;
use crate::lucide::{self, Icon};
use crate::logic::{self, Click, DOCK_DIP, DOCK_GAP, DOCK_PAD, ICON, ITEM_W, Rect};
use crate::{launchpad, previews, settings, winlist};

/// The Launchpad tile's grid icon, in DIP (the Segoe glyph it replaces was drawn at 26).
const LAUNCHPAD_GLYPH: f32 = 26.0;
const CLASS: PCWSTR = w!("DomGlass.Dock");
const HOVER_TIMER: usize = 1;
const ANIM_TIMER: usize = 2;
const SLIDE_MS: f32 = 230.0;
/// The pointer rests this long on an icon before its windows show (C#: Previews).
const REST_MS: u128 = 450;
/// Movement (DIP) before a press becomes a drag.
const DRAG_DIP: f32 = 8.0;

/// A panel that must keep the dock up while it is open (search, Launchpad).
pub static HELD: AtomicBool = AtomicBool::new(false);
/// The context menu is open.
static MENU: AtomicBool = AtomicBool::new(false);

struct Item {
    exe: String,
    launch: String,
    wins: Vec<HWND>,
    from_taskbar: bool,
    pinned: bool,
}

/// An icon being dragged: where it came from, where it would land, and the pointer's x (DIP from the glass's left edge).
#[derive(Clone, Copy)]
struct Drag {
    from: usize,
    to: usize,
    x: f32,
}

pub struct Dock {
    hwnd: HWND,
    monitor: Rect,
    /// Hidden while an app is in full screen on this monitor (fullscreen.rs).
    game: bool,
    scale: f32,
    fixed: bool,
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
    /// slot and x (px) of the button press, until release
    press: Option<(usize, i32)>,
    drag: Option<Drag>,
    /// slot the pointer rests on, and since when
    rest: (Option<usize>, Instant),
    /// a click dismissed the previews: none again until the pointer moves to another slot
    quiet: bool,
}

thread_local! {
    pub static DOCKS: RefCell<Vec<Dock>> = const { RefCell::new(Vec::new()) };
    /// The order of the icons, shared by every dock (C#: Dock.Order); saved in `settings.dock_order`.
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

/// The accent colour from `settings.json` (C#: Config.Accent), not the system's.
fn accent() -> D2D1_COLOR_F {
    let (r, g, b) = settings::with(|s| s.accent_rgb());
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }
}

/// `--open previews`: shows the windows of the first app that has some, and keeps them up for a few seconds.
pub fn peek() {
    DOCKS.with(|c| {
        let Ok(mut v) = c.try_borrow_mut() else { return };
        for d in v.iter_mut() {
            if let Some(i) = d.items.iter().position(|it| !it.wins.is_empty()) {
                if !d.shown {
                    d.slide(true);
                }
                d.show_preview(i, true);
                return;
            }
        }
    });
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
            game: false,
            scale,
            fixed,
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
            press: None,
            drag: None,
            rest: (None, Instant::now()),
            quiet: false,
        };
        d.refresh();
        d.cur_y = d.shown_y();
        d.place();
        if !rf_glass::attach(hwnd.0 as isize, true) {
            log::warn!("dock: rf-glass did not attach, dock has no glass");
        }
        unsafe {
            // (a full-screen app already in front: refresh() hid it; stay hidden)
            if !d.game {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            // the timer also drives the previews; a fixed dock (tests) only skips the hiding
            SetTimer(Some(hwnd), HOVER_TIMER, 80, None);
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

    /// The window list and the pins (C#: Dock.Refresh, twice a second): redraws only when something on the dock changed.
    /// Steps aside while an app is in full screen on this monitor; comes back as it was (shown or tucked away).
    /// Returns true while the dock is out of the way.
    fn game_check(&mut self) -> bool {
        let game = crate::fullscreen::covered(self.monitor);
        if game != self.game {
            self.game = game;
            unsafe {
                if game {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                } else if self.shown {
                    let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                    rf_glass::shown(self.hwnd.0 as isize);
                }
            }
        }
        game
    }

    pub fn refresh(&mut self) {
        if self.game_check() {
            return;
        }
        let wins = winlist::windows();
        let pins = winlist::all_pins();
        let pinned: Vec<String> = pins.iter().map(|p| p.exe.clone()).collect();
        let running: Vec<String> = wins.iter().map(|w| w.exe.clone()).collect();
        let order = ORDER.with_borrow_mut(|o| {
            if o.is_empty() {
                *o = settings::with(|s| s.dock_order.clone());
            }
            let before = o.len();
            logic::remember(o, &pinned);
            logic::remember(o, &running);
            if o.len() != before {
                let saved = o.clone();
                settings::update(|s| s.dock_order = saved);
            }
            o.clone()
        });
        let groups = logic::groups(&pinned, &running, &order);
        let fg = unsafe { GetForegroundWindow() };
        let accent = accent();
        let sig = format!(
            "{}#{}#{:?}#{:?}{:?}{:?}",
            groups.iter().map(|g| g.0.as_str()).collect::<Vec<_>>().join("|"),
            wins.iter().map(|w| format!("{:?}", w.hwnd.0)).collect::<Vec<_>>().join(","),
            fg.0,
            accent.r,
            accent.g,
            accent.b
        );
        if sig == self.signature {
            return;
        }
        self.signature = sig;
        self.accent = accent;
        self.items = groups
            .into_iter()
            .map(|(exe, _)| {
                let pin = pins.iter().find(|p| p.exe.eq_ignore_ascii_case(&exe));
                Item {
                    launch: pin.map_or_else(|| exe.clone(), |p| p.launch.clone()),
                    wins: wins.iter().filter(|w| w.exe.eq_ignore_ascii_case(&exe)).map(|w| w.hwnd).collect(),
                    from_taskbar: pin.is_some_and(|p| p.from_taskbar),
                    pinned: pin.is_some(),
                    exe,
                }
            })
            .collect();
        self.focused = Some(fg);
        let size = ((logic::dock_width(self.items.len()) * self.scale).ceil() as i32, (DOCK_DIP * self.scale).round() as i32);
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
            // the icon (34), its gap (4) and its dot (4) centred in the dock's height (C#: the item centred vertically)
            let top = logic::dock_top();
            let icon_rect = |x: f32| D2D_RECT_F { left: x + 7.0, top: oy + top, right: x + 7.0 + ICON, bottom: oy + top + ICON };
            for (i, item) in self.items.iter().enumerate() {
                if !self.icons.contains_key(&item.exe) {
                    let bmp = icon_bitmap(&dc, &item.exe, (ICON * self.scale).round() as u32, dpi);
                    self.icons.insert(item.exe.clone(), bmp);
                }
                if self.drag.is_some_and(|d| d.from == i) {
                    continue; // drawn under the pointer below
                }
                let x = ox + DOCK_PAD + ITEM_W * i as f32;
                if let Some(Some(b)) = self.icons.get(&item.exe) {
                    let r = icon_rect(x);
                    if let Err(e) = glow_and_reflection(&dc, b, r, oy + DOCK_DIP) {
                        log::warn!("dock: glow: {e}");
                    }
                    dc.DrawBitmap(b, Some(&r), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                }
                // open: small dot; focused: wider accent pill (C#: Dock.Item)
                if !item.wins.is_empty() {
                    let active = self.focused.is_some_and(|f| item.wins.contains(&f));
                    let pw = if active { 14.0 } else { 4.0 };
                    let cx = x + ITEM_W / 2.0;
                    let y = oy + top + ICON + 4.0;
                    let r = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: cx - pw / 2.0, top: y, right: cx + pw / 2.0, bottom: y + 4.0 },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    };
                    white.SetOpacity(0.6);
                    if active {
                        dc.FillRoundedRectangle(&r, &accent)
                    } else {
                        dc.FillRoundedRectangle(&r, &white)
                    }
                }
            }
            // the dragged icon follows the pointer; a bar marks where it would land
            if let Some(d) = self.drag {
                if let Some(Some(b)) = self.items.get(d.from).and_then(|it| self.icons.get(&it.exe)) {
                    let x = ox + d.x - ITEM_W / 2.0;
                    dc.DrawBitmap(b, Some(&icon_rect(x)), 0.85, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                }
                let edge = ox + DOCK_PAD + ITEM_W * if d.to > d.from { d.to + 1 } else { d.to } as f32;
                dc.FillRectangle(&D2D_RECT_F { left: edge - 1.0, top: oy + top, right: edge + 1.0, bottom: oy + top + ICON }, &accent);
            }
            // separator, then the Launchpad tile: accent square with 3x3 dots
            let sx = ox + DOCK_PAD + ITEM_W * self.items.len() as f32 + 6.0;
            white.SetOpacity(0.25);
            dc.FillRectangle(&D2D_RECT_F { left: sx, top: oy + 14.0, right: sx + 1.0, bottom: oy + 50.0 }, &white);
            let tile = icon_rect(sx + 7.0);
            dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tile, radiusX: 8.0, radiusY: 8.0 }, &accent);
            // ponytail: the C# tile is an accent gradient with 3x3 drawn dots; flat with the Lucide layout-grid here
            white.SetOpacity(0.95);
            let cell = D2D_RECT_F { left: sx + 7.0, top: oy + top, right: sx + 7.0 + ITEM_W, bottom: oy + top + ICON };
            let side = LAUNCHPAD_GLYPH;
            let glyph = D2D_RECT_F {
                left: (cell.left + cell.right - side) / 2.0,
                top: (cell.top + cell.bottom - side) / 2.0,
                right: (cell.left + cell.right + side) / 2.0,
                bottom: (cell.top + cell.bottom + side) / 2.0,
            };
            lucide::draw(&dc, Icon::LayoutGrid, glyph, &white);
            surface.EndDraw()?;
            self.gfx.dcomp.Commit()?;
        }
        Ok(())
    }

    fn on_click(&mut self, x_px: i32) {
        previews::dismiss();
        let x = x_px as f32 / self.scale;
        let slot = logic::slot_at(x, self.items.len());
        self.rest = (slot, Instant::now());
        self.quiet = true;
        match slot {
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
            Some(_) => launchpad::toggle(),
            None => {}
        }
        self.signature.clear(); // focus changed: redraw at next refresh
    }

    fn down(&mut self, x_px: i32) {
        let n = self.items.len();
        if let Some(i) = logic::slot_at(x_px as f32 / self.scale, n).filter(|&i| i < n) {
            self.press = Some((i, x_px));
            unsafe {
                SetCapture(self.hwnd);
            }
        }
    }

    fn moved(&mut self, x_px: i32) {
        let Some((from, x0)) = self.press else { return };
        if self.drag.is_none() && ((x_px - x0).abs() as f32) < DRAG_DIP * self.scale {
            return;
        }
        previews::dismiss();
        let x = x_px as f32 / self.scale;
        self.drag = Some(Drag { from, to: logic::drop_slot(x, self.items.len()), x });
        self.draw_logged();
    }

    fn up(&mut self, x_px: i32) {
        unsafe {
            let _ = ReleaseCapture();
        }
        self.press = None;
        match self.drag.take() {
            Some(d) => self.reorder(d.from, d.to),
            None => self.on_click(x_px),
        }
    }

    /// Moves an icon and saves the order (C#: Dock drag; `settings.dock_order`). The other docks follow at their next refresh.
    fn reorder(&mut self, from: usize, to: usize) {
        if from != to {
            let shown: Vec<String> = self.items.iter().map(|i| i.exe.clone()).collect();
            let mut order = logic::reorder(&shown, from, to);
            ORDER.with_borrow_mut(|o| {
                // apps that are not on the dock now keep their slot, after the visible ones
                let rest: Vec<String> = o.iter().filter(|e| !order.iter().any(|m| m.eq_ignore_ascii_case(e))).cloned().collect();
                order.extend(rest);
                *o = order.clone();
            });
            let saved = ORDER.with_borrow(|o| o.clone());
            settings::update(|s| s.dock_order = saved);
        }
        self.signature.clear();
        self.refresh();
    }

    /// What the menu is about: the icon at `x_px`, or nothing (the empty space and the separator).
    fn target_at(&self, x_px: i32) -> Target {
        let n = self.items.len();
        match logic::slot_at(x_px as f32 / self.scale, n).filter(|&i| i < n) {
            Some(i) => {
                let it = &self.items[i];
                Target::App { exe: it.exe.clone(), launch: it.launch.clone(), wins: it.wins.clone(), from_taskbar: it.from_taskbar, pinned: it.pinned }
            }
            None => Target::Empty,
        }
    }

    fn show_preview(&self, i: usize, sticky: bool) {
        let Some(it) = self.items.get(i) else { return };
        let s = self.scale;
        let l = self.x + ((DOCK_PAD + ITEM_W * i as f32) * s) as i32;
        let top = self.shown_y();
        previews::show_for(&it.wins, &it.exe, (l, top, l + (ITEM_W * s) as i32, top + self.size.1), top, s, sticky);
    }

    /// Every 80 ms (C#: Dock.Hover): bottom edge or dock under pointer keeps it up; 700 ms away tucks it; resting on an icon
    /// shows its windows.
    fn hover(&mut self) {
        if self.game_check() {
            return;
        }
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        let m = self.monitor;
        let on = m.contains(p.x, p.y);
        let at_edge = on && p.y >= m.b - 2;
        let pad = (24.0 * self.scale) as i32;
        let over = on && self.shown && p.x >= self.x - pad && p.x <= self.x + self.size.0 + pad && p.y >= self.shown_y() - pad;
        let busy = HELD.load(Ordering::Relaxed) || MENU.load(Ordering::Relaxed) || self.press.is_some() || previews::is_open();
        if at_edge || over || busy {
            self.last_near = Instant::now();
        }
        if !self.fixed {
            // the search or the Launchpad open (the Win key) brings every dock up, as the C# (Dock.Held)
            if !self.shown && (at_edge || HELD.load(Ordering::Relaxed)) {
                self.slide(true);
            } else if self.shown && self.last_near.elapsed().as_millis() > 700 {
                self.slide(false);
            }
        }
        // resting on an icon with windows
        let inside = self.shown && self.anim.is_none() && p.x >= self.x && p.x < self.x + self.size.0 && p.y >= self.cur_y && p.y < self.cur_y + self.size.1;
        let slot = if inside && self.press.is_none() { logic::slot_at((p.x - self.x) as f32 / self.scale, self.items.len()) } else { None };
        if slot != self.rest.0 {
            self.rest = (slot, Instant::now());
            self.quiet = false;
        } else if let Some(i) = slot.filter(|&i| i < self.items.len() && !self.items[i].wins.is_empty())
            && !self.quiet
            && self.rest.1.elapsed().as_millis() >= REST_MS
        {
            self.show_preview(i, false);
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
            // ponytail: 16 ms timer, not the display's vsync as C# (CompositionTarget.Rendering); time-based, so the speed is right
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

// ---------------------------------------------------------------- context menu (C#: Dock.OnContextMenu)

enum Target {
    App { exe: String, launch: String, wins: Vec<HWND>, from_taskbar: bool, pinned: bool },
    Empty,
}

const ID_PIN: usize = 1;
const ID_NEW: usize = 2;
const ID_CLOSE: usize = 3;
const ID_TASKMGR: usize = 10;
const ID_SEARCH: usize = 11;
const ID_LAUNCHPAD: usize = 12;
const ID_WINSET: usize = 13;
const ID_OWN: usize = 14;
const ID_QUIT: usize = 15;

/// Shows the menu at the pointer and runs the choice. Called with no borrow of `DOCKS` held: the menu loop pumps messages.
// ponytail: the Win32 menu, not the glass one of the C#; draw it with ui::Win when it must match.
fn context_menu(hwnd: HWND, target: Target) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
            let _ = AppendMenuW(menu, MF_STRING | flags, id, &HSTRING::from(text));
        };
        match &target {
            Target::App { exe, launch, wins, from_taskbar, pinned } => {
                if *from_taskbar {
                    add(ID_PIN, "Fixado na barra do Windows", MF_GRAYED);
                } else if *pinned {
                    add(ID_PIN, "Desafixar do dock", MF_ENABLED);
                } else {
                    add(ID_PIN, "Fixar no dock", MF_ENABLED);
                }
                let can_launch = std::path::Path::new(launch).exists() || std::path::Path::new(exe).exists();
                add(ID_NEW, "Nova janela", if can_launch { MF_ENABLED } else { MF_GRAYED });
                match wins.len() {
                    0 => {}
                    1 => add(ID_CLOSE, "Fechar janela", MF_ENABLED),
                    _ => add(ID_CLOSE, "Fechar todas as janelas", MF_ENABLED),
                }
            }
            Target::Empty => {
                add(ID_TASKMGR, "Gerenciador de Tarefas", MF_ENABLED);
                add(ID_SEARCH, "Pesquisar", MF_ENABLED);
                add(ID_LAUNCHPAD, "Launchpad", MF_ENABLED);
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                add(ID_WINSET, "Configurações do Windows", MF_ENABLED);
                add(ID_OWN, "Configurações do DomGlass", MF_ENABLED);
                add(ID_QUIT, "Sair do DomGlass", MF_ENABLED);
            }
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd); // a menu closes on a click outside only when its owner is in front
        MENU.store(true, Ordering::Relaxed);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, Some(0), hwnd, None);
        MENU.store(false, Ordering::Relaxed);
        let _ = DestroyMenu(menu);
        let run = |file: &str| {
            ShellExecuteW(None, w!("open"), &HSTRING::from(file), None, None, SW_SHOWNORMAL);
        };
        match (cmd.0 as usize, target) {
            (ID_PIN, Target::App { exe, .. }) => {
                settings::update(|s| match s.pinned.iter().position(|p| p.eq_ignore_ascii_case(&exe)) {
                    Some(i) => {
                        s.pinned.remove(i);
                    }
                    None => s.pinned.push(exe.clone()),
                });
                with_dock(hwnd, |d| d.signature.clear());
            }
            (ID_NEW, Target::App { launch, .. }) => run(&launch),
            (ID_CLOSE, Target::App { wins, .. }) => {
                for h in wins {
                    let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            (ID_TASKMGR, _) => run("taskmgr.exe"),
            (ID_SEARCH, _) => crate::launcher::toggle(),
            (ID_LAUNCHPAD, _) => launchpad::toggle(),
            (ID_WINSET, _) => run("ms-settings:"),
            (ID_OWN, _) => crate::settings_win::open(),
            (ID_QUIT, _) => PostQuitMessage(0),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- icons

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
pub(crate) fn premultiply_if_straight(bgra: &mut [u8]) {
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

// ---------------------------------------------------------------- window procedure

/// Runs `f` on the dock of `hwnd`. A nested message (a menu or `ShowWindow` pumping messages while a dock is borrowed) finds the
/// list busy and is skipped, not a panic.
fn query<R>(hwnd: HWND, f: impl FnOnce(&mut Dock) -> R) -> Option<R> {
    DOCKS.with(|c| {
        let mut v = c.try_borrow_mut().ok()?;
        v.iter_mut().find(|d| d.hwnd == hwnd).map(f)
    })
}

fn with_dock(hwnd: HWND, f: impl FnOnce(&mut Dock)) {
    query(hwnd, f);
}

fn lo(lp: LPARAM) -> i32 {
    (lp.0 & 0xFFFF) as i16 as i32
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == HOVER_TIMER => with_dock(hwnd, Dock::hover),
        WM_TIMER if wp.0 == ANIM_TIMER => with_dock(hwnd, Dock::step),
        WM_LBUTTONDOWN => with_dock(hwnd, |d| d.down(lo(lp))),
        WM_MOUSEMOVE => with_dock(hwnd, |d| d.moved(lo(lp))),
        WM_LBUTTONUP => with_dock(hwnd, |d| d.up(lo(lp))),
        WM_CAPTURECHANGED => with_dock(hwnd, |d| {
            if d.drag.take().is_some() || d.press.take().is_some() {
                d.draw_logged();
            }
        }),
        WM_RBUTTONUP => {
            if let Some(t) = query(hwnd, |d| d.target_at(lo(lp))) {
                context_menu(hwnd, t);
            }
        }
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

/// The icon's colour in the glass: a soft blurred copy behind it and a mirrored copy under it that fades out towards the dock's
/// bottom edge (the look a test run got by accident when the capture saw the dock's own icons; drawn on purpose here).
fn glow_and_reflection(dc: &ID2D1DeviceContext, icon: &ID2D1Bitmap1, r: D2D_RECT_F, bottom: f32) -> Result<()> {
    use windows::Win32::Graphics::Direct2D::Common::{D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_GRADIENT_STOP};
    use windows::Win32::Graphics::Direct2D::{
        CLSID_D2D1GaussianBlur, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
        D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1,
        D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PROPERTY_TYPE_FLOAT, ID2D1Image,
    };
    use windows::core::Interface;
    use windows_numerics::{Matrix3x2, Vector2};

    let blurred = |sd: f32| -> Result<ID2D1Image> {
        unsafe {
            let fx = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
            fx.SetInput(0, &icon.cast::<ID2D1Image>()?, true);
            fx.SetValue(D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &sd.to_le_bytes())?;
            fx.GetOutput()
        }
    };
    let layer = |bounds: D2D_RECT_F, opacity: f32, mask: Option<&windows::Win32::Graphics::Direct2D::ID2D1Brush>| D2D1_LAYER_PARAMETERS1 {
        contentBounds: bounds,
        geometricMask: std::mem::ManuallyDrop::new(None),
        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        maskTransform: Matrix3x2::identity(),
        opacity,
        opacityBrush: std::mem::ManuallyDrop::new(mask.cloned()),
        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
    };
    let everywhere = D2D_RECT_F { left: -1e6, top: -1e6, right: 1e6, bottom: 1e6 };
    unsafe {
        // glow: wide blur, behind the icon
        let glow = blurred(9.0)?;
        dc.PushLayer(&layer(everywhere, 0.75, None), None);
        dc.SetTransform(&Matrix3x2::translation(r.left, r.top));
        dc.DrawImage(&glow, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
        dc.SetTransform(&Matrix3x2::identity());
        dc.PopLayer();

        // reflection: mirrored about a line just under the icon, fading to nothing before the bottom edge
        let m = r.bottom + 1.0;
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.5 } },
            D2D1_GRADIENT_STOP { position: 1.0, color: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.0 } },
        ];
        let coll = (**dc).CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?; // the ID2D1RenderTarget one
        let fade = dc.CreateLinearGradientBrush(
            &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: m }, endPoint: Vector2 { X: 0.0, Y: bottom - 2.0 } },
            None,
            &coll,
        )?;
        let below = D2D_RECT_F { left: r.left - 2.0, top: m, right: r.right + 2.0, bottom };
        dc.PushLayer(&layer(below, 1.0, Some(&fade.cast()?)), None);
        let mirror = Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: -1.0, M31: r.left, M32: m + (r.bottom - r.top) };
        dc.SetTransform(&mirror);
        dc.DrawImage(&blurred(1.2)?, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
        dc.SetTransform(&Matrix3x2::identity());
        dc.PopLayer();
    }
    Ok(())
}
