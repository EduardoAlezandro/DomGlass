//! What the panels share (search, Launchpad, settings, thumbnails): a glass popup window with Direct2D drawing on a DirectComposition
//! surface (the `bar::Gfx` of the bar), text, a text box, the clipboard and a few small pure helpers. No framework: the panels draw
//! themselves and decide what a click means from their own layout.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_NONE, D2D1_LAYER_PARAMETERS1, ID2D1Layer, D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_LIGHT,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

use crate::bar::Gfx;
use crate::lucide::{self, Icon};

// ------------------------------------------------------------------ geometry and colour

/// A rectangle in DIP: x, y, width, height.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct R {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl R {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> R {
        R { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
    pub fn inset(&self, d: f32) -> R {
        R::new(self.x + d, self.y + d, (self.w - 2.0 * d).max(0.0), (self.h - 2.0 * d).max(0.0))
    }
    pub fn offset(&self, dx: f32, dy: f32) -> R {
        R::new(self.x + dx, self.y + dy, self.w, self.h)
    }
}

/// 0xAARRGGBB.
pub type Argb = u32;

pub fn color(c: Argb) -> D2D1_COLOR_F {
    D2D1_COLOR_F { a: (c >> 24) as f32 / 255.0, r: ((c >> 16) & 0xFF) as f32 / 255.0, g: ((c >> 8) & 0xFF) as f32 / 255.0, b: (c & 0xFF) as f32 / 255.0 }
}

/// White at an opacity (0..=255), the glass's usual ink.
pub const fn white(alpha: u32) -> Argb {
    (alpha << 24) | 0x00FF_FFFF
}

// ------------------------------------------------------------------ text formats

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Weight {
    Light,
    Normal,
    Semi,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A text style: size in DIP, weight, alignment; `wrap` = wraps instead of trimming with an ellipsis;
/// `top` = starts at the top of its box instead of the middle.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Style {
    pub size10: u32,
    pub weight: Weight,
    pub align: Align,
    pub wrap: bool,
    pub top: bool,
}

impl Style {
    pub const fn new(size: f32, weight: Weight, align: Align) -> Style {
        Style { size10: (size * 10.0) as u32, weight, align, wrap: false, top: false }
    }
    /// The size and alignment of a Lucide icon (`Canvas::icon`).
    pub const fn icons(size: f32, align: Align) -> Style {
        Style { size10: (size * 10.0) as u32, weight: Weight::Normal, align, wrap: false, top: false }
    }
    pub const fn wrapped(mut self) -> Style {
        self.wrap = true;
        self.top = true;
        self
    }
}

struct Fonts {
    dw: IDWriteFactory,
    cache: HashMap<Style, IDWriteTextFormat>,
}

thread_local! {
    static FONTS: RefCell<Option<Fonts>> = const { RefCell::new(None) };
}

fn with_fonts<T>(f: impl FnOnce(&mut Fonts) -> Option<T>) -> Option<T> {
    FONTS.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok() }.map(|dw| Fonts { dw, cache: HashMap::new() });
        }
        slot.as_mut().and_then(f)
    })
}

pub fn format(s: Style) -> Option<IDWriteTextFormat> {
    with_fonts(|f| {
        if let Some(t) = f.cache.get(&s) {
            return Some(t.clone());
        }
        let weight: DWRITE_FONT_WEIGHT = match s.weight {
            Weight::Light => DWRITE_FONT_WEIGHT_LIGHT,
            Weight::Normal => DWRITE_FONT_WEIGHT_NORMAL,
            Weight::Semi => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        };
        unsafe {
            let t = f.dw.CreateTextFormat(w!("Segoe UI Variable Text"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, s.size10 as f32 / 10.0, w!("pt-BR")).ok()?;
            let _ = t.SetTextAlignment(match s.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = t.SetParagraphAlignment(if s.top { DWRITE_PARAGRAPH_ALIGNMENT_NEAR } else { DWRITE_PARAGRAPH_ALIGNMENT_CENTER });
            let _ = t.SetWordWrapping(if s.wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
            if !s.wrap {
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                if let Ok(sign) = f.dw.CreateEllipsisTrimmingSign(&t) {
                    let _ = t.SetTrimming(&trim, &sign);
                }
            }
            f.cache.insert(s, t.clone());
            Some(t)
        }
    })
}

/// The width of `s` in DIP in this style (for the caret and for right-aligned pieces).
pub fn text_width(s: &str, style: Style) -> f32 {
    let Some(fmt) = format(Style { wrap: false, ..style }) else { return 0.0 };
    with_fonts(|f| unsafe {
        let u: Vec<u16> = s.encode_utf16().collect();
        let layout = f.dw.CreateTextLayout(&u, &fmt, 10_000.0, 200.0).ok()?;
        let mut m = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut m).ok()?;
        Some(m.widthIncludingTrailingWhitespace)
    })
    .unwrap_or(0.0)
}

// ------------------------------------------------------------------ canvas

/// Drawing in DIP on one frame. `ox`/`oy` is where the surface's update rectangle starts (BeginDraw's offset), already in DIP.
pub struct Canvas {
    pub dc: ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    ox: f32,
    oy: f32,
}

impl Canvas {
    fn rect(&self, r: R) -> D2D_RECT_F {
        D2D_RECT_F { left: self.ox + r.x, top: self.oy + r.y, right: self.ox + r.right(), bottom: self.oy + r.bottom() }
    }
    fn ink(&self, c: Argb) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&color(c)) };
        &self.brush
    }
    pub fn fill(&self, r: R, c: Argb) {
        unsafe { self.dc.FillRectangle(&self.rect(r), self.ink(c)) }
    }
    pub fn round(&self, r: R, radius: f32, c: Argb) {
        let rr = D2D1_ROUNDED_RECT { rect: self.rect(r), radiusX: radius, radiusY: radius };
        unsafe { self.dc.FillRoundedRectangle(&rr, self.ink(c)) }
    }
    pub fn outline(&self, r: R, radius: f32, c: Argb, width: f32) {
        let rr = D2D1_ROUNDED_RECT { rect: self.rect(r.inset(width / 2.0)), radiusX: radius, radiusY: radius };
        unsafe { self.dc.DrawRoundedRectangle(&rr, self.ink(c), width, None) }
    }
    pub fn text(&self, s: &str, style: Style, r: R, c: Argb) {
        let Some(fmt) = format(style) else { return };
        let u: Vec<u16> = s.encode_utf16().collect();
        unsafe { self.dc.DrawText(&u, &fmt, &self.rect(r), self.ink(c), D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL) }
    }
    /// A Lucide icon of the style's size in `r`, placed by the style's alignment and centered vertically.
    pub fn icon(&self, icon: Icon, style: Style, r: R, c: Argb) {
        let size = style.size10 as f32 / 10.0;
        let x = match style.align {
            Align::Left => r.x,
            Align::Center => r.x + (r.w - size) / 2.0,
            Align::Right => r.right() - size,
        };
        let sq = self.rect(R::new(x, r.y + (r.h - size) / 2.0, size, size));
        lucide::draw(&self.dc, icon, sq, self.ink(c));
    }
    pub fn bitmap(&self, b: &ID2D1Bitmap1, r: R, opacity: f32) {
        unsafe { self.dc.DrawBitmap(b, Some(&self.rect(r)), opacity, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None) }
    }
    /// Everything drawn until `unclip` stays inside `r`.
    pub fn clip(&self, r: R) {
        unsafe { self.dc.PushAxisAlignedClip(&self.rect(r), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) }
    }
    pub fn unclip(&self) {
        unsafe { self.dc.PopAxisAlignedClip() }
    }
    /// Like `clip`, but the top `top` DIP and bottom `bottom` DIP fade to nothing (scrolling content dissolving at the
    /// view's edges; pass 0 for an edge with nothing beyond it). Pairs with `unfade`; returns false (nothing pushed, plain
    /// clip used) if the gradient could not be made.
    pub fn fade_clip(&self, r: R, top: f32, bottom: f32) -> bool {
        use windows::Win32::Graphics::Direct2D::Common::D2D1_GRADIENT_STOP;
        use windows::Win32::Graphics::Direct2D::*;
        use windows_numerics::{Matrix3x2, Vector2};
        let b = self.rect(r);
        let (t, u) = fade_stops(r.h, top, bottom);
        let stop = |position: f32, a: f32| D2D1_GRADIENT_STOP { position, color: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a } };
        let stops = [stop(0.0, if t > 0.0 { 0.0 } else { 1.0 }), stop(t, 1.0), stop(u, 1.0), stop(1.0, if u < 1.0 { 0.0 } else { 1.0 })];
        let brush = unsafe {
            (*self.dc).CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).and_then(|coll| {
                self.dc.CreateLinearGradientBrush(
                    &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: 0.0, Y: b.top }, endPoint: Vector2 { X: 0.0, Y: b.bottom } },
                    None,
                    &coll,
                )
            })
        };
        let Ok(brush) = brush else {
            self.clip(r);
            return false;
        };
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: b,
            geometricMask: std::mem::ManuallyDrop::new(None),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: 1.0,
            opacityBrush: std::mem::ManuallyDrop::new(windows::core::Interface::cast(&brush).ok()),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe { self.dc.PushLayer(&params, None) };
        let _ = std::mem::ManuallyDrop::into_inner(params.opacityBrush); // PushLayer took its own reference
        true
    }
    /// Ends a `fade_clip` (pass what it returned).
    pub fn unfade_clip(&self, layered: bool) {
        if layered {
            unsafe { self.dc.PopLayer() }
        } else {
            self.unclip();
        }
    }
    /// Everything drawn until `unfade` is composed at `opacity` (a fade of a whole group).
    pub fn fade(&self, opacity: f32) {
        let p = D2D1_LAYER_PARAMETERS1 { contentBounds: D2D_RECT_F { left: -1e6, top: -1e6, right: 1e6, bottom: 1e6 }, maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, maskTransform: Default::default(), opacity, ..Default::default() };
        unsafe { self.dc.PushLayer(&p, None::<&ID2D1Layer>) }
    }
    pub fn unfade(&self) {
        unsafe { self.dc.PopLayer() }
    }
    /// Everything drawn until `unscale` is scaled by `k` around (cx, cy) (DIP).
    pub fn scale(&self, cx: f32, cy: f32, k: f32) {
        let (x, y) = (self.ox + cx, self.oy + cy);
        let m = windows_numerics::Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x * (1.0 - k), M32: y * (1.0 - k) };
        unsafe { self.dc.SetTransform(&m) }
    }
    pub fn unscale(&self) {
        unsafe { self.dc.SetTransform(&windows_numerics::Matrix3x2::identity()) }
    }
}

/// Where a view of height `h` stops fading in and starts fading out, as gradient positions (0..1), for fade edges of
/// `top` and `bottom` DIP; the edges never cross the middle.
pub fn fade_stops(h: f32, top: f32, bottom: f32) -> (f32, f32) {
    let h = h.max(1.0);
    ((top.max(0.0) / h).min(0.5), 1.0 - (bottom.max(0.0) / h).min(0.5))
}

/// An icon as a Direct2D bitmap of this window's device, made from the shared pixel cache and kept in `cache`.
pub fn icon_bitmap<'a>(dc: &ID2D1DeviceContext, cache: &'a mut HashMap<(String, u32), Option<ID2D1Bitmap1>>, name: &str, px: u32) -> Option<&'a ID2D1Bitmap1> {
    let key = (name.to_lowercase(), px);
    if !cache.contains_key(&key) {
        let bmp = crate::icons::load(name, px).and_then(|p| px_bitmap(dc, &p));
        cache.insert(key.clone(), bmp);
    }
    cache.get(&key).and_then(|b| b.as_ref())
}

/// Premultiplied BGRA pixels as a Direct2D bitmap of this device.
pub fn px_bitmap(dc: &ID2D1DeviceContext, p: &crate::icons::Px) -> Option<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        ..Default::default()
    };
    unsafe { dc.CreateBitmap(D2D_SIZE_U { width: p.w, height: p.h }, Some(p.bgra.as_ptr() as *const _), p.w * 4, &props).ok() }
}

// ------------------------------------------------------------------ window

/// A window with a glass surface: its physical size, its monitor's scale, and the DirectComposition content.
pub struct Win {
    pub hwnd: HWND,
    pub gfx: Gfx,
    /// The monitor's scale (1.0 = 96 dpi).
    pub scale: f32,
    pub px: (i32, i32),
}

impl Win {
    pub fn new(hwnd: HWND, scale: f32) -> Result<Win> {
        let gfx = Gfx::new(hwnd)?;
        Ok(Win { hwnd, gfx, scale, px: (0, 0) })
    }

    /// Redraws the whole surface. `zoom` scales the content only (the search's Ctrl+wheel); `f` gets the canvas and the size in DIP.
    pub fn draw(&mut self, zoom: f32, f: impl FnOnce(&Canvas, f32, f32)) -> Result<()> {
        let (w, h) = self.px;
        if w <= 0 || h <= 0 {
            return Ok(());
        }
        let s = self.scale * zoom;
        let g = &mut self.gfx;
        unsafe {
            if g.surface.is_none() {
                let surface = g.dcomp.CreateSurface(w as u32, h as u32, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
                g.visual.SetContent(&surface)?;
                g.surface = Some(surface);
            }
            let Some(surface) = g.surface.clone() else { return Ok(()) };
            let mut off = Default::default();
            let dc: ID2D1DeviceContext = match surface.BeginDraw(None, &mut off) {
                Ok(dc) => dc,
                Err(e) => {
                    g.surface = None;
                    return Err(e);
                }
            };
            dc.SetDpi(96.0 * s, 96.0 * s);
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let brush = dc.CreateSolidColorBrush(&color(0xFFFF_FFFF), None)?;
            let canvas = Canvas { dc, brush, ox: off.x as f32 / s, oy: off.y as f32 / s };
            f(&canvas, w as f32 / s, h as f32 / s);
            surface.EndDraw()?;
            g.dcomp.Commit()?;
        }
        Ok(())
    }

    /// The surface is for another size: the next draw makes a new one.
    pub fn resized(&mut self, w: i32, h: i32) {
        if (w, h) != self.px {
            self.px = (w, h);
            self.gfx.surface = None;
        }
    }
}

// ------------------------------------------------------------------ panels

/// A panel handles the messages of its window (the shared window procedure finds it by handle).
pub trait Panel {
    /// `None` = not handled, the default procedure runs.
    fn msg(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT>;
}

type PanelRef = Rc<RefCell<dyn Panel>>;

thread_local! {
    static PANELS: RefCell<Vec<(isize, PanelRef)>> = const { RefCell::new(Vec::new()) };
}

pub fn register_panel(hwnd: HWND, p: PanelRef) {
    PANELS.with_borrow_mut(|v| v.push((hwnd.0 as isize, p)));
}

pub fn unregister_panel(hwnd: HWND) {
    PANELS.with_borrow_mut(|v| v.retain(|p| p.0 != hwnd.0 as isize));
}

pub const POPUP_CLASS: PCWSTR = w!("DomGlass.Popup");

/// Posted to a panel to run what [`defer`] queued.
pub const WM_DEFER: u32 = WM_APP + 0x2FB;

thread_local! {
    /// Posted messages that found their panel busy: (hwnd, msg, wparam, lparam), posted again when it is free.
    static BUSY: RefCell<Vec<(isize, u32, usize, isize)>> = const { RefCell::new(Vec::new()) };
    static DEFERRED: RefCell<Vec<Box<dyn FnOnce()>>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` soon, from the message loop, with no panel borrowed: for what must not hold the panel while it waits (a drag and
/// drop's modal loop, in which the panel still has to paint and answer the drop target).
pub fn defer(hwnd: HWND, f: impl FnOnce() + 'static) {
    DEFERRED.with_borrow_mut(|d| d.push(Box::new(f)));
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_DEFER, WPARAM(0), LPARAM(0));
    }
}

/// Like [`defer`], for code that found a panel busy: it waits, without a message of its own, until some panel is free again.
pub fn later(f: impl FnOnce() + 'static) {
    DEFERRED.with_borrow_mut(|d| d.push(Box::new(f)));
}

unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_DEFER {
        for f in DEFERRED.with_borrow_mut(std::mem::take) {
            f();
        }
        return LRESULT(0);
    }
    if msg == crate::anim::WM_FRAME {
        crate::pop::frame(hwnd); // and the panel's own animations below
    }
    // the Windows context menu's submenus (Send to, Open with) draw through these while its modal loop holds the explorer
    if let Some(r) = crate::explorer::menu_msg(msg, wp, lp) {
        return r;
    }
    let panel = PANELS.with_borrow(|v| v.iter().find(|p| p.0 == hwnd.0 as isize).map(|p| p.1.clone()));
    let Some(p) = panel else { return unsafe { DefWindowProcW(hwnd, msg, wp, lp) } };
    // A message sent while the panel handles another one (ShowWindow, a modal menu) finds it busy and gets the default: never a
    // second borrow, since the release build aborts on a panic. Our own posted notices (a job ended, a thumbnail is ready) are
    // kept instead and posted again once the panel is free, or they would be lost for good.
    let r = match p.try_borrow_mut() {
        Ok(mut b) => b.msg(hwnd, msg, wp, lp),
        Err(_) => {
            if (WM_APP..0xC000).contains(&msg) {
                BUSY.with_borrow_mut(|q| {
                    if !q.contains(&(hwnd.0 as isize, msg, wp.0, lp.0)) {
                        q.push((hwnd.0 as isize, msg, wp.0, lp.0));
                    }
                });
                return LRESULT(0);
            }
            None
        }
    };
    if p.try_borrow().is_ok() {
        for (h, m, w, l) in BUSY.with_borrow_mut(std::mem::take) {
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), m, WPARAM(w), LPARAM(l));
            }
        }
        if DEFERRED.with_borrow(|d| !d.is_empty()) {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_DEFER, WPARAM(0), LPARAM(0));
            }
        }
    }
    r.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
}

pub fn register_popup_class() -> Result<()> {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(panel_proc),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: POPUP_CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
    }
    Ok(())
}

/// A hidden popup: topmost tool window, no redirection bitmap (the glass and the content are DirectComposition). `activate` = it
/// takes the keyboard (search, settings); thumbnails must not.
pub fn create_popup(at: (i32, i32, i32, i32), activate: bool) -> Result<HWND> {
    let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP | if activate { WINDOW_EX_STYLE(0) } else { WS_EX_NOACTIVATE };
    unsafe { CreateWindowExW(ex, POPUP_CLASS, w!("DomGlass"), WS_POPUP, at.0, at.1, at.2, at.3, None, None, Some(GetModuleHandleW(None)?.into()), None) }
}

/// Brings a window to the front and gives it the keyboard even when we were not the foreground app (the Windows key, a command
/// line `--open`): attaches our input queue to the foreground thread's for the call. No key or mouse input is made.
pub fn force_foreground(hwnd: HWND) {
    unsafe {
        let fg = GetForegroundWindow();
        let (me, other) = (GetCurrentThreadId(), if fg.is_invalid() { 0 } else { GetWindowThreadProcessId(fg, None) });
        let attach = other != 0 && other != me && AttachThreadInput(me, other, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        let _ = BringWindowToTop(hwnd);
        let _ = SetFocus(Some(hwnd));
        if attach {
            let _ = AttachThreadInput(me, other, false);
        }
    }
}

// ------------------------------------------------------------------ monitors

pub struct MonitorInfo {
    /// The whole monitor and its work area (without the taskbar and the bar), physical px.
    pub full: RECT,
    pub work: RECT,
    pub scale: f32,
    /// Settings key of the monitor (`WxH@X,Y`).
    pub key: String,
}

fn info_of(h: HMONITOR) -> Option<MonitorInfo> {
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        if !GetMonitorInfoW(h, &mut mi).as_bool() {
            return None;
        }
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let f = mi.rcMonitor;
        Some(MonitorInfo { full: f, work: mi.rcWork, scale: dx as f32 / 96.0, key: crate::settings::key(f.left, f.top, f.right, f.bottom) })
    }
}

pub fn monitor_at(x: i32, y: i32) -> Option<MonitorInfo> {
    info_of(unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) })
}

pub fn monitor_of(hwnd: HWND) -> Option<MonitorInfo> {
    info_of(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })
}

pub fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

/// The monitor under the mouse (C#: GlassPopup.UnderMouse).
/// A test run (`--monitor x,y`) keeps every panel on its monitor, whatever the pointer does.
pub fn under_mouse() -> Option<MonitorInfo> {
    let p = crate::app::only_monitor().map_or_else(|| cursor(), |(x, y)| POINT { x, y });
    monitor_at(p.x, p.y)
}

// ------------------------------------------------------------------ keys

pub fn key_down(vk: u16) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
    unsafe { GetKeyState(vk as i32) < 0 }
}

pub const VK_CONTROL: u16 = 0x11;
pub const VK_SHIFT: u16 = 0x10;

// ------------------------------------------------------------------ text box

/// One line of editable text: insert, delete, caret moves, select all. The caret is a character index.
#[derive(Default, Debug)]
pub struct TextBox {
    pub text: String,
    pub caret: usize,
    pub all: bool,
}

impl TextBox {
    fn chars(&self) -> usize {
        self.text.chars().count()
    }
    fn byte_at(&self, ci: usize) -> usize {
        self.text.char_indices().nth(ci).map_or(self.text.len(), |p| p.0)
    }
    fn drop_selection(&mut self) {
        if self.all {
            self.text.clear();
            self.caret = 0;
            self.all = false;
        }
    }
    /// A typed character; control characters are not text. True when the text changed.
    pub fn insert(&mut self, s: &str) -> bool {
        let clean: String = s.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return false;
        }
        self.drop_selection();
        let at = self.byte_at(self.caret);
        self.text.insert_str(at, &clean);
        self.caret += clean.chars().count();
        true
    }
    pub fn backspace(&mut self) -> bool {
        if self.all {
            self.drop_selection();
            return true;
        }
        if self.caret == 0 {
            return false;
        }
        let (a, b) = (self.byte_at(self.caret - 1), self.byte_at(self.caret));
        self.text.replace_range(a..b, "");
        self.caret -= 1;
        true
    }
    pub fn delete(&mut self) -> bool {
        if self.all {
            self.drop_selection();
            return true;
        }
        if self.caret >= self.chars() {
            return false;
        }
        let (a, b) = (self.byte_at(self.caret), self.byte_at(self.caret + 1));
        self.text.replace_range(a..b, "");
        true
    }
    pub fn left(&mut self) {
        self.all = false;
        self.caret = self.caret.saturating_sub(1);
    }
    pub fn right(&mut self) {
        self.all = false;
        self.caret = (self.caret + 1).min(self.chars());
    }
    pub fn home(&mut self) {
        self.all = false;
        self.caret = 0;
    }
    pub fn end(&mut self) {
        self.all = false;
        self.caret = self.chars();
    }
    pub fn select_all(&mut self) {
        self.all = !self.text.is_empty();
        self.caret = self.chars();
    }
    pub fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
        self.all = false;
    }
    /// The text before the caret, to measure where the caret is drawn.
    pub fn before_caret(&self) -> &str {
        &self.text[..self.byte_at(self.caret)]
    }
}

// ------------------------------------------------------------------ clipboard

pub fn set_clipboard(hwnd: HWND, text: &str) {
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        let u: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        if let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, u.len() * 2) {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(u.as_ptr(), p, u.len());
                let _ = GlobalUnlock(h);
                let _ = SetClipboardData(13, Some(windows::Win32::Foundation::HANDLE(h.0))); // CF_UNICODETEXT
            }
        }
        let _ = CloseClipboard();
    }
}

pub fn get_clipboard(hwnd: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let text = GetClipboardData(13).ok().and_then(|h| {
            let g = windows::Win32::Foundation::HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(g);
            Some(s)
        });
        let _ = CloseClipboard();
        text
    }
}

// ------------------------------------------------------------------ pure helpers

/// One frame of the smooth scroll (C#: SmoothScroll): the wheel sets the target, every frame eases toward it with a speed cap.
pub fn glide(cur: f32, target: f32, dt: f32) -> f32 {
    let step = ((target - cur) * (1.0 - (-dt * 24.0).exp())).clamp(-9000.0 * dt, 9000.0 * dt);
    let next = cur + step;
    if (target - next).abs() < 0.4 { target } else { next }
}

/// The scroll offset that keeps a row (top, height) inside a view of `view` DIP.
pub fn keep_visible(scroll: f32, view: f32, top: f32, h: f32) -> f32 {
    if top < scroll {
        top
    } else if top + h > scroll + view {
        top + h - view
    } else {
        scroll
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_moves_the_caret_and_edits_in_place() {
        let mut t = TextBox::default();
        assert!(t.insert("ação"));
        assert_eq!((t.text.as_str(), t.caret), ("ação", 4));
        t.left();
        t.left();
        assert!(t.insert("X"));
        assert_eq!(t.text, "açXão");
        assert!(t.backspace());
        assert_eq!(t.text, "ação");
        assert!(t.delete());
        assert_eq!(t.text, "aço");
        t.home();
        assert!(!t.backspace());
        t.end();
        assert_eq!(t.before_caret(), "aço");
    }

    #[test]
    fn control_characters_are_not_text() {
        let mut t = TextBox::default();
        assert!(!t.insert("\u{8}\r\u{1B}"));
        assert!(t.insert("a\tb"));
        assert_eq!(t.text, "ab");
    }

    #[test]
    fn select_all_is_replaced_by_the_next_key() {
        let mut t = TextBox::default();
        t.insert("abc");
        t.select_all();
        assert!(t.all);
        t.insert("z");
        assert_eq!((t.text.as_str(), t.all), ("z", false));
        t.select_all();
        assert!(t.backspace());
        assert_eq!(t.text, "");
        let mut e = TextBox::default();
        e.select_all();
        assert!(!e.all, "nothing to select");
    }

    #[test]
    fn fade_edges_are_proportional_and_never_cross() {
        assert_eq!(fade_stops(400.0, 0.0, 0.0), (0.0, 1.0)); // nothing beyond either edge: no fade
        assert_eq!(fade_stops(400.0, 40.0, 20.0), (0.1, 0.95));
        assert_eq!(fade_stops(40.0, 100.0, 100.0), (0.5, 0.5)); // a tiny view caps at the middle
        assert_eq!(fade_stops(0.0, -5.0, 0.0), (0.0, 1.0));
    }

    #[test]
    fn glide_reaches_its_target_and_never_overshoots() {
        let (mut cur, target) = (0.0f32, 1000.0f32);
        for _ in 0..600 {
            let next = glide(cur, target, 1.0 / 120.0);
            assert!(next >= cur && next <= target);
            cur = next;
            if cur == target {
                break;
            }
        }
        assert_eq!(cur, target);
        assert_eq!(glide(5.0, 5.2, 0.016), 5.2, "close enough snaps");
        assert!(glide(0.0, 1_000_000.0, 0.01) <= 90.0, "speed is capped");
        // a wheel notch (144 DIP) is 90% there within 100 ms at 120 Hz (the old rate, 9/s, took 31 frames: felt laggy)
        let (mut cur, mut frames) = (0.0, 0);
        while cur < 0.9 * 144.0 {
            cur = glide(cur, 144.0, 1.0 / 120.0);
            frames += 1;
        }
        assert!(frames <= 12, "90% after {frames} frames");
    }

    #[test]
    fn rows_scroll_into_view() {
        assert_eq!(keep_visible(100.0, 200.0, 50.0, 40.0), 50.0);
        assert_eq!(keep_visible(0.0, 200.0, 190.0, 40.0), 30.0);
        assert_eq!(keep_visible(10.0, 200.0, 50.0, 40.0), 10.0);
    }

    #[test]
    fn colours_split_into_channels() {
        let c = color(0x8C1E1810);
        assert!((c.a - 140.0 / 255.0).abs() < 1e-6 && (c.r - 30.0 / 255.0).abs() < 1e-6 && (c.b - 16.0 / 255.0).abs() < 1e-6);
        assert_eq!(white(0x40), 0x40FF_FFFF);
    }

    #[test]
    fn rects_hit_test_and_inset() {
        let r = R::new(10.0, 10.0, 20.0, 20.0);
        assert!(r.contains(10.0, 10.0) && !r.contains(30.0, 15.0));
        assert_eq!(r.inset(5.0), R::new(15.0, 15.0, 10.0, 10.0));
        assert_eq!(r.inset(50.0).w, 0.0);
    }
}
