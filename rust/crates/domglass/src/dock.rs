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

use crate::anim::{self, Clock, Spring};
use crate::bar::Gfx;
use crate::lucide::Icon;
use crate::logic::{self, Click, DOCK_DIP, DOCK_GAP, DOCK_PAD, ICON, ITEM_W, Rect};
use crate::{launchpad, previews, settings, winlist};

const CLASS: PCWSTR = w!("DomGlass.Dock");
const HOVER_TIMER: usize = 1;
/// Room above the glass (DIP) for an icon that grows under the pointer or bounces while its app starts; the window is that much
/// taller than the glass, and transparent there.
const HEAD: f32 = 22.0;
/// Corner radius of the glass (DIP).
const RADIUS: f32 = 18.0;
/// How much an icon grows under the pointer, and how far it rises (DIP).
const LIFT_SCALE: f32 = 0.16;
const LIFT_DIP: f32 = 4.0;
/// The bounce of an app that is starting (DIP).
const BOUNCE_DIP: f32 = 14.0;
/// The Launchpad tile's key in the animation map.
const TILE: &str = "\u{0}launchpad";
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

/// The motion of one icon: grows under the pointer, sinks while pressed, scales in when its app first shows up, bounces while its
/// app starts (C#: Dock's hover and launch animations).
struct Fx {
    lift: Spring,
    press: Spring,
    appear: Spring,
    /// started, and when it stops (set once the app has a window: the current bounce lands first)
    bounce: Option<(Instant, Option<f32>)>,
}

impl Fx {
    fn new(appear: f32) -> Fx {
        let mut a = Spring::new(appear, anim::BOUNCY);
        a.to(1.0);
        Fx { lift: Spring::new(0.0, anim::SNAPPY), press: Spring::new(0.0, (0.18, 1.0)), appear: a, bounce: None }
    }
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
    /// window y in px, on a spring (the slide)
    y: Spring,
    clock: Clock,
    fx: HashMap<String, Fx>,
    /// pointer x over the glass, DIP from its left edge
    pointer: Option<f32>,
    /// the apps' names for the label over the icon, read once (the exe's description)
    names: HashMap<String, String>,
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

/// `--open genie`: the first window on a dock's monitor goes into its icon, and comes back out 1.5 s later.
pub fn genie_demo() {
    let pick = DOCKS.with(|c| {
        let v = c.try_borrow().ok()?;
        v.iter().find_map(|d| {
            d.items.iter().enumerate().find_map(|(i, it)| {
                it.wins.iter().find(|&&h| unsafe { !IsIconic(h).as_bool() } && on_monitor(h, d.monitor)).map(|&h| (h, d.icon_screen_rect(i), d.hwnd))
            })
        })
    });
    let Some((h, icon, dock)) = pick else {
        log::info!("genie demo: no window on a dock's monitor");
        return;
    };
    log::info!("genie demo: {:?}", h.0);
    crate::genie::minimize(h, icon, dock);
    let (dock, h) = (dock.0 as isize, h.0 as usize);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        unsafe {
            let _ = PostMessageW(Some(HWND(dock as *mut _)), GENIE_BACK, WPARAM(h), LPARAM(0));
        }
    });
}

const GENIE_BACK: u32 = WM_APP + 0x31;

fn on_monitor(h: HWND, m: Rect) -> bool {
    let mut r = windows::Win32::Foundation::RECT::default();
    unsafe { GetWindowRect(h, &mut r) }.is_ok() && m.contains((r.left + r.right) / 2, (r.top + r.bottom) / 2)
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
            y: Spring::new(monitor.b as f32, anim::BOUNCY),
            clock: Clock::new(),
            fx: HashMap::new(),
            pointer: None,
            names: HashMap::new(),
            last_near: Instant::now(),
            accent: accent(),
            press: None,
            drag: None,
            rest: (None, Instant::now()),
            quiet: false,
        };
        d.refresh();
        d.cur_y = d.shown_y();
        d.y.snap(d.cur_y as f32);
        d.place();
        if !rf_glass::attach_with(hwnd.0 as isize, d.glass()) {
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

    fn head_px(&self) -> i32 {
        (HEAD * self.scale).round() as i32
    }

    /// The glass: the bottom DOCK_DIP of the window, rounded.
    fn glass(&self) -> rf_glass::GlassOptions {
        let h = self.head_px() as f32;
        rf_glass::GlassOptions {
            shape: Some([0.0, h, self.size.0 as f32, self.size.1 as f32 - h]),
            radius_px: Some(RADIUS * self.scale),
            cut_corners: true,
            ..rf_glass::GlassOptions::window(true)
        }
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
        let mut wins = winlist::windows();
        // the Windows Explorer's icon stands for DomGlass's file manager: its window is listed under that icon
        let files = crate::explorer::window();
        if let Some(h) = files {
            let exe = (winlist::all_pins().iter().map(|p| p.exe.clone()))
                .chain(wins.iter().map(|w| w.exe.clone()))
                .find(|e| crate::explorer::is_windows_explorer(e))
                .unwrap_or_else(|| {
                std::env::var("SystemRoot").map_or_else(|_| r"C:\Windows".to_string(), |r| r) + r"\explorer.exe"
            });
            wins.insert(0, winlist::AppWindow { hwnd: h, exe });
        }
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
        // a new app scales in (not at start: the dock's first icons are just there)
        let first = self.fx.is_empty();
        let mut fresh = false;
        for it in &self.items {
            if !self.fx.contains_key(&it.exe) {
                self.fx.insert(it.exe.clone(), Fx::new(if first { 1.0 } else { 0.0 }));
                fresh |= !first;
            }
        }
        self.fx.entry(TILE.to_string()).or_insert_with(|| Fx::new(1.0));
        let size = ((logic::dock_width(self.items.len()) * self.scale).ceil() as i32, ((DOCK_DIP + HEAD) * self.scale).round() as i32);
        if size != self.size {
            self.size = size;
            self.gfx.surface = None;
            rf_glass::set_options(self.hwnd.0 as isize, self.glass());
        }
        self.x = (self.monitor.l + self.monitor.r - size.0) / 2;
        if !self.sliding() {
            self.cur_y = if self.shown { self.shown_y() } else { self.monitor.b };
            self.y.snap(self.cur_y as f32);
        }
        self.place();
        self.draw_logged();
        if fresh {
            self.animate();
        }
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
            // the glass starts HEAD below the window's top
            let oy = oy + HEAD;
            // the icon (34), its gap (4) and its dot (4) centred in the dock's height (C#: the item centred vertically)
            let top = logic::dock_top();
            let icon_rect = |x: f32| D2D_RECT_F { left: x + 7.0, top: oy + top, right: x + 7.0 + ICON, bottom: oy + top + ICON };
            // the same, grown, sunk, lifted and bounced as its motion says; with its opacity
            let moved = |x: f32, fx: Option<&Fx>| -> (D2D_RECT_F, f32) {
                let r = icon_rect(x);
                let Some(f) = fx else { return (r, 1.0) };
                let (l, p, a) = (f.lift.pos, f.press.pos, f.appear.pos);
                let k = (1.0 + LIFT_SCALE * l) * (1.0 - 0.12 * p) * anim::lerp(0.3, 1.0, a);
                let up = LIFT_DIP * l + f.bounce.map_or(0.0, |(t0, _)| BOUNCE_DIP * anim::bounce(t0.elapsed().as_secs_f32()));
                let (cx, b) = ((r.left + r.right) / 2.0, r.bottom - up);
                let side = ICON * k;
                (D2D_RECT_F { left: cx - side / 2.0, top: b - side, right: cx + side / 2.0, bottom: b }, a.clamp(0.0, 1.0))
            };
            for (i, item) in self.items.iter().enumerate() {
                if !self.icons.contains_key(&item.exe) {
                    let px = (ICON * self.scale).round() as u32;
                    let bmp = if crate::explorer::is_windows_explorer(&item.exe) { files_icon(&dc, px, dpi) } else { icon_bitmap(&dc, &item.exe, px, dpi) };
                    self.icons.insert(item.exe.clone(), bmp);
                }
                if self.drag.is_some_and(|d| d.from == i) {
                    continue; // drawn under the pointer below
                }
                let x = ox + DOCK_PAD + ITEM_W * i as f32;
                if let Some(Some(b)) = self.icons.get(&item.exe) {
                    let (r, alpha) = moved(x, self.fx.get(&item.exe));
                    if let Err(e) = glow_and_reflection(&dc, b, r, oy + DOCK_DIP, alpha) {
                        log::warn!("dock: glow: {e}");
                    }
                    dc.DrawBitmap(b, Some(&r), alpha, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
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
            // separator, then the Launchpad tile: a pane of frosted glass with the grid (launchpad_icon)
            let sx = ox + DOCK_PAD + ITEM_W * self.items.len() as f32 + 6.0;
            white.SetOpacity(0.25);
            dc.FillRectangle(&D2D_RECT_F { left: sx, top: oy + 14.0, right: sx + 1.0, bottom: oy + 50.0 }, &white);
            let (tile, alpha) = moved(sx + 7.0, self.fx.get(TILE));
            if !self.icons.contains_key(TILE) {
                self.icons.insert(TILE.to_string(), launchpad_icon(&dc, (ICON * self.scale).round() as u32, dpi));
            }
            if let Some(Some(b)) = self.icons.get(TILE) {
                if let Err(e) = glow_and_reflection(&dc, b, tile, oy + DOCK_DIP, alpha) {
                    log::warn!("dock: glow: {e}");
                }
                dc.DrawBitmap(b, Some(&tile), alpha, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
            }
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
                            if crate::explorer::is_windows_explorer(&item.exe) {
                                crate::explorer::toggle(); // ours, not the Windows one
                            } else {
                                ShellExecuteW(None, w!("open"), &HSTRING::from(item.launch.as_str()), None, None, SW_SHOWNORMAL);
                            }
                            if let Some(f) = self.fx.get_mut(&item.exe) {
                                f.bounce = Some((Instant::now(), None));
                            }
                        }
                        Click::Minimize(i) => crate::genie::minimize(item.wins[i], self.icon_screen_rect(i), self.hwnd),
                        Click::Focus(i) => {
                            let h = item.wins[i];
                            if IsIconic(h).as_bool() {
                                crate::genie::restore(h, self.icon_screen_rect(i), self.hwnd);
                            } else {
                                let _ = SetForegroundWindow(h);
                            }
                        }
                    }
                }
            }
            Some(_) => launchpad::toggle(),
            None => {}
        }
        self.signature.clear(); // focus changed: redraw at next refresh
        self.animate();
    }

    /// Where icon `i` is on the screen (px), for a window flying to it or out of it.
    fn icon_screen_rect(&self, i: usize) -> (i32, i32, i32, i32) {
        let s = self.scale;
        let l = self.x + ((DOCK_PAD + ITEM_W * i as f32 + 7.0) * s).round() as i32;
        let t = self.shown_y() + ((HEAD + logic::dock_top()) * s).round() as i32;
        let side = (ICON * s).round() as i32;
        (l, t, l + side, t + side)
    }

    fn down(&mut self, x_px: i32, y_px: i32) {
        if y_px < self.head_px() {
            return; // the room above the glass is not the dock
        }
        crate::tip::hide();
        let n = self.items.len();
        let key = match logic::slot_at(x_px as f32 / self.scale, n) {
            Some(i) if i < n => self.items[i].exe.clone(),
            Some(_) => TILE.to_string(),
            None => String::new(),
        };
        if let Some(f) = self.fx.get_mut(&key) {
            f.press.to(1.0);
            self.animate();
        }
        if let Some(i) = logic::slot_at(x_px as f32 / self.scale, n).filter(|&i| i < n) {
            self.press = Some((i, x_px));
            unsafe {
                SetCapture(self.hwnd);
            }
        }
    }

    fn moved(&mut self, x_px: i32) {
        self.point(Some(x_px as f32 / self.scale));
        let Some((from, x0)) = self.press else { return };
        if self.drag.is_none() && ((x_px - x0).abs() as f32) < DRAG_DIP * self.scale {
            return;
        }
        previews::dismiss();
        let x = x_px as f32 / self.scale;
        self.drag = Some(Drag { from, to: logic::drop_slot(x, self.items.len()), x });
        self.draw_logged();
    }

    fn release_all(&mut self) {
        for f in self.fx.values_mut() {
            f.press.to(0.0);
        }
        self.animate();
    }

    fn up(&mut self, x_px: i32, y_px: i32) {
        unsafe {
            let _ = ReleaseCapture();
        }
        self.release_all();
        if y_px < self.head_px() && self.press.is_none() {
            return;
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
        let top = self.shown_y() + self.head_px();
        previews::show_for(&it.wins, &it.exe, (l, top, l + (ITEM_W * s) as i32, top + self.size.1 - self.head_px()), top, s, sticky);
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
        let over = on && self.shown && p.x >= self.x - pad && p.x <= self.x + self.size.0 + pad && p.y >= self.shown_y() + self.head_px() - pad;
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
        let inside = self.shown && !self.sliding() && p.x >= self.x && p.x < self.x + self.size.0 && p.y >= self.cur_y + self.head_px() && p.y < self.cur_y + self.size.1;
        // the icons settle when the pointer leaves (no WM_MOUSEMOVE tells that)
        if !inside && self.pointer.is_some() && self.drag.is_none() {
            self.point(None);
        }
        let slot = if inside && self.press.is_none() { logic::slot_at((p.x - self.x) as f32 / self.scale, self.items.len()) } else { None };
        if slot != self.rest.0 {
            self.rest = (slot, Instant::now());
            self.quiet = false;
        } else if let Some(i) = slot.filter(|&i| i < self.items.len() && !self.items[i].wins.is_empty())
            && !self.quiet
            && self.rest.1.elapsed().as_millis() >= REST_MS
        {
            crate::tip::hide();
            self.show_preview(i, false);
        }
    }

    fn slide(&mut self, show: bool) {
        self.shown = show;
        if !show {
            crate::tip::hide();
        }
        let to = if show { self.shown_y() } else { self.monitor.b };
        // up with a little give, down without (it would bounce out of sight anyway)
        (self.y.response, self.y.damping) = if show { anim::BOUNCY } else { (0.3, 1.0) };
        self.y.to(to as f32);
        if show {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            rf_glass::shown(self.hwnd.0 as isize);
        }
        self.animate();
    }

    fn sliding(&self) -> bool {
        self.y.pos != self.y.target
    }

    /// The pointer moved over the glass (DIP), or left it: the icons near it grow, the others settle.
    fn point(&mut self, x: Option<f32>) {
        self.pointer = x.filter(|_| self.drag.is_none());
        let n = self.items.len();
        for (i, key) in self.items.iter().map(|it| it.exe.as_str()).chain([TILE]).enumerate() {
            let centre = DOCK_PAD + ITEM_W * i as f32 + ITEM_W / 2.0 + if i == n { logic::SEP_W } else { 0.0 };
            let t = self.pointer.map_or(0.0, |x| anim::falloff((x - centre).abs() / ITEM_W));
            if let Some(f) = self.fx.get_mut(key) {
                f.lift.to(t);
            }
        }
        self.label();
        self.animate();
    }

    /// The name of the app under the pointer, over its icon (macOS); none while pressing, dragging or showing its windows.
    fn label(&mut self) {
        let n = self.items.len();
        let slot = self.pointer.filter(|_| self.press.is_none() && !previews::is_open()).and_then(|x| logic::slot_at(x, n));
        let Some(i) = slot else {
            crate::tip::hide();
            return;
        };
        let name = match self.items.get(i) {
            Some(it) => self.names.entry(it.exe.clone()).or_insert_with(|| crate::search::display_name(&it.exe)).clone(),
            None => "Launchpad".to_string(),
        };
        let s = self.scale;
        let centre = DOCK_PAD + ITEM_W * i as f32 + ITEM_W / 2.0 + if i == n { logic::SEP_W } else { 0.0 };
        let cx = self.x + (centre * s).round() as i32;
        let bottom = self.cur_y + self.head_px() - (6.0 * s).round() as i32;
        crate::tip::show(&name, cx, bottom, s);
    }

    /// Asks for display frames until everything is at rest.
    fn animate(&mut self) {
        self.clock.tick();
        anim::frames_on(self.hwnd);
    }

    /// One display frame: the slide, then the icons. Stops asking for frames when nothing moves.
    fn on_frame(&mut self) {
        let dt = self.clock.tick();
        let mut busy = false;
        if self.y.step(dt) || self.sliding() {
            busy = true;
        }
        let y = self.y.pos.round() as i32;
        if y != self.cur_y {
            self.cur_y = y;
            self.place();
        }
        if !self.sliding() && !self.shown && !busy {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        let mut redraw = false;
        for (exe, f) in self.fx.iter_mut() {
            let mut m = f.lift.step(dt) | f.press.step(dt) | f.appear.step(dt);
            if let Some((t0, end)) = f.bounce {
                let t = t0.elapsed().as_secs_f32();
                let started = self.items.iter().any(|it| &it.exe == exe && !it.wins.is_empty());
                match end {
                    Some(e) if t >= e => f.bounce = None,
                    None if started || t > anim::BOUNCE_MAX_S => f.bounce = Some((t0, Some(anim::bounce_end(t)))),
                    _ => {}
                }
                m = true;
            }
            redraw |= m;
        }
        if redraw {
            self.draw_logged();
        }
        if !busy && !redraw {
            anim::frames_off(self.hwnd);
        }
    }

    fn close(&self) {
        anim::frames_off(self.hwnd);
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
const ID_FILES: usize = 16;

/// Shows the menu at the pointer and runs the choice. Called with no borrow of `DOCKS` held: the menu loop pumps messages.
fn context_menu(hwnd: HWND, target: Target) {
    use crate::menu::{self, disabled, item, sep};
    unsafe {
        let mut items = Vec::new();
        match &target {
            Target::App { exe, launch, wins, from_taskbar, pinned } => {
                items.push(if *from_taskbar {
                    disabled(ID_PIN, "Fixado na barra do Windows", Some(Icon::Pin))
                } else if *pinned {
                    item(ID_PIN, "Desafixar do dock", Some(Icon::PinOff))
                } else {
                    item(ID_PIN, "Fixar no dock", Some(Icon::Pin))
                });
                let can_launch = std::path::Path::new(launch).exists() || std::path::Path::new(exe).exists();
                items.push(if can_launch { item(ID_NEW, "Nova janela", Some(Icon::AppWindow)) } else { disabled(ID_NEW, "Nova janela", Some(Icon::AppWindow)) });
                match wins.len() {
                    0 => {}
                    1 => items.extend([sep(), item(ID_CLOSE, "Fechar janela", Some(Icon::X))]),
                    _ => items.extend([sep(), item(ID_CLOSE, "Fechar todas as janelas", Some(Icon::X))]),
                }
            }
            Target::Empty => {
                items.extend([
                    item(ID_TASKMGR, "Gerenciador de Tarefas", Some(Icon::Activity)),
                    item(ID_SEARCH, "Pesquisar", Some(Icon::Search)),
                    item(ID_FILES, "Arquivos", Some(Icon::Folder)),
                    item(ID_LAUNCHPAD, "Launchpad", Some(Icon::LayoutGrid)),
                    sep(),
                    item(ID_WINSET, "Configurações do Windows", Some(Icon::Monitor)),
                    item(ID_OWN, "Configurações do DomGlass", Some(Icon::Settings)),
                    item(ID_QUIT, "Sair do DomGlass", Some(Icon::LogOut)),
                ]);
            }
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        MENU.store(true, Ordering::Relaxed);
        crate::tip::hide();
        let cmd = menu::pick((pt.x, pt.y - 6), menu::Corner::BottomLeft, items).unwrap_or(0);
        MENU.store(false, Ordering::Relaxed);
        let run = |file: &str| {
            ShellExecuteW(None, w!("open"), &HSTRING::from(file), None, None, SW_SHOWNORMAL);
        };
        match (cmd, target) {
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
            (ID_FILES, _) => crate::explorer::toggle(),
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

/// The Launchpad tile as an app icon: a pane of frosted glass (white veil brighter at the top, a rim that catches the light
/// above) with Lucide's layout-grid in a thin white line. No accent colour: it sits on the dock's glass like part of it. Drawn
/// once into a bitmap so it gets the same glow, reflection, lift and bounce as the app icons beside it.
fn launchpad_icon(dc: &ID2D1DeviceContext, px: u32, dpi: f32) -> Option<ID2D1Bitmap1> {
    use windows::Win32::Graphics::Direct2D::Common::D2D1_GRADIENT_STOP;
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_OPTIONS_TARGET, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, ID2D1Brush,
    };
    use windows::core::Interface;
    use windows_numerics::Vector2;
    let white = |a: f32| D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a };
    unsafe {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            ..Default::default()
        };
        let bmp = dc.CreateBitmap(D2D_SIZE_U { width: px, height: px }, None, 0, &props).ok()?;
        let old = dc.GetTarget().ok();
        dc.SetTarget(&bmp);
        dc.Clear(Some(&white(0.0)));
        let squircle = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: 0.5, top: 0.5, right: ICON - 0.5, bottom: ICON - 0.5 }, radiusX: 9.0, radiusY: 9.0 };
        // top to bottom, (position, alpha)
        let down = |stops: &[(f32, f32)]| -> Result<ID2D1Brush> {
            let stops: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|&(p, a)| D2D1_GRADIENT_STOP { position: p, color: white(a) }).collect();
            let coll = (**dc).CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            dc.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: 0.0 }, endPoint: Vector2 { X: 0.0, Y: ICON } },
                None,
                &coll,
            )?
            .cast()
        };
        let drawn = (|| -> Result<()> {
            // the veil: a sheen on the upper half, then an even frost
            dc.FillRoundedRectangle(&squircle, &down(&[(0.0, 0.30), (0.48, 0.14), (1.0, 0.09)])?);
            // the rim: bright where the light falls, almost gone at the bottom
            dc.DrawRoundedRectangle(&squircle, &down(&[(0.0, 0.62), (0.5, 0.22), (1.0, 0.12)])?, 1.0, None);
            let side = 20.0;
            let o = (ICON - side) / 2.0;
            let glyph = dc.CreateSolidColorBrush(&white(0.95), None)?;
            crate::lucide::draw(dc, Icon::LayoutGrid, D2D_RECT_F { left: o, top: o, right: o + side, bottom: o + side }, &glyph);
            Ok(())
        })();
        dc.SetTarget(old.as_ref());
        drawn.ok().map(|_| bmp)
    }
}


/// DomGlass's file manager in the dock, where the Windows Explorer's folder was: the same folder shape, in glass (a see-through
/// back with its tab, a frosted front, rims lit from above), cool white like the Launchpad's tile.
fn files_icon(dc: &ID2D1DeviceContext, px: u32, dpi: f32) -> Option<ID2D1Bitmap1> {
    use windows::Win32::Graphics::Direct2D::Common::D2D1_GRADIENT_STOP;
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_OPTIONS_TARGET, D2D1_COMBINE_MODE_UNION, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
        ID2D1Brush, ID2D1Geometry,
    };
    use windows::core::Interface;
    use windows_numerics::Vector2;
    let tint = |a: f32| D2D1_COLOR_F { r: 0.82, g: 0.91, b: 1.0, a };
    unsafe {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            ..Default::default()
        };
        let bmp = dc.CreateBitmap(D2D_SIZE_U { width: px, height: px }, None, 0, &props).ok()?;
        let old = dc.GetTarget().ok();
        dc.SetTarget(&bmp);
        dc.Clear(Some(&tint(0.0)));
        let k = ICON / 34.0; // drawn on a 34 DIP grid
        let rr = |l: f32, t: f32, r: f32, b: f32, rad: f32| D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: l * k, top: t * k, right: r * k, bottom: b * k },
            radiusX: rad * k,
            radiusY: rad * k,
        };
        // top to bottom over [t, b], (position, alpha)
        let down = |t: f32, b: f32, stops: &[(f32, f32)]| -> Result<ID2D1Brush> {
            let stops: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|&(p, a)| D2D1_GRADIENT_STOP { position: p, color: tint(a) }).collect();
            let coll = (**dc).CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            dc.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: t * k }, endPoint: Vector2 { X: 0.0, Y: b * k } },
                None,
                &coll,
            )?
            .cast()
        };
        let drawn = (|| -> Result<()> {
            let f = dc.GetFactory()?;
            // the back: body and tab as one shape, so the glass is not doubled where they meet
            let tab: ID2D1Geometry = f.CreateRoundedRectangleGeometry(&rr(2.5, 4.5, 15.0, 12.0, 2.5))?.cast()?;
            let body: ID2D1Geometry = f.CreateRoundedRectangleGeometry(&rr(2.5, 8.0, 31.5, 29.0, 3.5))?.cast()?;
            let back = f.CreatePathGeometry()?;
            let sink = back.Open()?;
            tab.CombineWithGeometry(&body, D2D1_COMBINE_MODE_UNION, None, 0.1, &sink)?;
            sink.Close()?;
            dc.FillGeometry(&back, &down(4.5, 29.0, &[(0.0, 0.30), (1.0, 0.12)])?, None);
            dc.DrawGeometry(&back, &down(4.5, 29.0, &[(0.0, 0.70), (1.0, 0.18)])?, 0.9 * k, None);
            // the front: frosted, a sheen on its upper half, the brightest rim
            let front = rr(2.5, 12.5, 31.5, 30.5, 3.5);
            dc.FillRoundedRectangle(&front, &down(12.5, 30.5, &[(0.0, 0.46), (0.45, 0.24), (1.0, 0.16)])?);
            dc.DrawRoundedRectangle(&front, &down(12.5, 30.5, &[(0.0, 0.95), (0.5, 0.35), (1.0, 0.2)])?, 1.0 * k, None);
            // the light on its top edge
            let line = dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.9 }, None)?;
            dc.DrawLine(Vector2 { X: 6.0 * k, Y: 13.6 * k }, Vector2 { X: 28.0 * k, Y: 13.6 * k }, &line, 0.8 * k, None);
            Ok(())
        })();
        dc.SetTarget(old.as_ref());
        drawn.map_err(|e| log::warn!("dock: files icon: {e}")).ok().map(|_| bmp)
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

fn hi(lp: LPARAM) -> i32 {
    ((lp.0 >> 16) & 0xFFFF) as i16 as i32
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == HOVER_TIMER => with_dock(hwnd, Dock::hover),
        anim::WM_FRAME => with_dock(hwnd, Dock::on_frame),
        GENIE_BACK => {
            let h = HWND(wp.0 as *mut _);
            if let Some(icon) = query(hwnd, |d| d.items.iter().position(|it| it.wins.contains(&h)).map(|i| d.icon_screen_rect(i))).flatten() {
                crate::genie::restore(h, icon, hwnd);
            }
        }
        WM_LBUTTONDOWN => with_dock(hwnd, |d| d.down(lo(lp), hi(lp))),
        WM_MOUSEMOVE => with_dock(hwnd, |d| d.moved(lo(lp))),
        WM_LBUTTONUP => with_dock(hwnd, |d| d.up(lo(lp), hi(lp))),
        WM_CAPTURECHANGED => with_dock(hwnd, |d| {
            d.release_all();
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
fn glow_and_reflection(dc: &ID2D1DeviceContext, icon: &ID2D1Bitmap1, r: D2D_RECT_F, bottom: f32, alpha: f32) -> Result<()> {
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
    // the icon may be drawn grown or shrunk (the dock's motion): the blurred copies follow
    let k = (r.right - r.left) / ICON;
    unsafe {
        // glow: wide blur, behind the icon
        let glow = blurred(9.0)?;
        dc.PushLayer(&layer(everywhere, 0.75 * alpha, None), None);
        dc.SetTransform(&Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: r.left, M32: r.top });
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
        let params = layer(below, alpha, Some(&fade.cast()?));
        dc.PushLayer(&params, None);
        let _ = std::mem::ManuallyDrop::into_inner(params.opacityBrush); // PushLayer holds its own reference: drop ours, or one brush leaks per frame
        let mirror = Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: -k, M31: r.left, M32: m + (r.bottom - r.top) };
        dc.SetTransform(&mirror);
        dc.DrawImage(&blurred(1.2)?, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
        dc.SetTransform(&Matrix3x2::identity());
        dc.PopLayer();
    }
    Ok(())
}
