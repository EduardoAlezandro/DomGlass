//! The top bar of one monitor (C#: ShellWindow + TopBar). A topmost tool window with no redirection bitmap, registered as an AppBar
//! so maximised windows stop under it. rf-glass draws the glass behind it; Direct2D draws the content into a DirectComposition
//! surface on top.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Device,
    ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_POSCHANGED, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, Result, w};

use crate::logic::{Rect, clock_text, top_strip};

const CLASS: PCWSTR = w!("DomGlass.Bar");
const APPBAR_MSG: u32 = WM_APP + 1;

pub struct Bar {
    pub hwnd: HWND,
    monitor: Rect,
    hmon: HMONITOR,
    scale: f32,
    size: (u32, u32),
    gfx: Gfx,
    /// What is on screen now: redraw only when it changes.
    shown: (String, String),
}

pub(crate) struct Gfx {
    pub(crate) dcomp: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    pub(crate) visual: IDCompositionVisual2,
    pub(crate) surface: Option<IDCompositionSurface>,
    pub(crate) text: IDWriteTextFormat,
    title: IDWriteTextFormat,
    pub(crate) icon: IDWriteTextFormat,
    pub(crate) icon_big: IDWriteTextFormat,
}

thread_local! {
    pub static BARS: RefCell<Vec<Bar>> = const { RefCell::new(Vec::new()) };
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
        let mut bar = Bar { hwnd, monitor, hmon, scale, size: (0, 0), gfx, shown: (String::new(), String::new()) };
        bar.reserve();
        // the glass goes behind our DirectComposition content (its own target, topmost = false)
        if !rf_glass::attach(hwnd.0 as isize, true) {
            log::warn!("bar: rf-glass did not attach, the bar has no glass");
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        rf_glass::shown(hwnd.0 as isize);
        bar.tick();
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
                self.shown = (String::new(), String::new());
            }
        }
    }

    fn close(&self) {
        let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        rf_glass::detach(self.hwnd.0 as isize);
    }

    /// Every 500 ms (C#: TopBar.Tick): the clock and the active window's title.
    pub fn tick(&mut self) {
        let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let clock = clock_text(now.wDayOfWeek, now.wDay, now.wMonth, now.wHour, now.wMinute);
        let title = active_title(self.hmon);
        if (title.as_str(), clock.as_str()) != (self.shown.0.as_str(), self.shown.1.as_str()) {
            if let Err(e) = self.draw(&title, &clock) {
                log::warn!("bar: draw failed: {e}");
                self.gfx.surface = None;
            }
            self.shown = (title, clock);
        }
    }

    fn draw(&mut self, title: &str, clock: &str) -> Result<()> {
        let (w, h) = self.size;
        let g = &mut self.gfx;
        unsafe {
            if g.surface.is_none() {
                let s = g.dcomp.CreateSurface(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
                g.visual.SetContent(&s)?;
                g.surface = Some(s);
            }
            let surface = g.surface.as_ref().unwrap();
            let mut off = Default::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut off)?;
            // draw in DIP: the monitor's scale is the context's DPI
            let dpi = 96.0 * self.scale;
            dc.SetDpi(dpi, dpi);
            let ox = off.x as f32 / self.scale;
            let oy = off.y as f32 / self.scale;
            let (wd, hd) = (w as f32 / self.scale, h as f32 / self.scale);
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let white = dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
            let text = |s: &str, fmt: &IDWriteTextFormat, l: f32, r: f32| {
                let u: Vec<u16> = s.encode_utf16().collect();
                dc.DrawText(&u, fmt, &D2D_RECT_F { left: ox + l, top: oy, right: ox + r, bottom: oy + hd }, &white, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            };
            // left: ≡ menu (Segoe Fluent Icons GlobalNavButton) + the active window's title (C#: MaxWidth 520)
            text("\u{E700}", &g.icon, 14.0, 40.0);
            text(title, &g.title, 42.0, (42.0 + 520.0f32).min(wd / 2.0));
            // right: the clock
            text(clock, &g.text, wd / 2.0, wd - 14.0);
            surface.EndDraw()?;
            g.dcomp.Commit()?;
        }
        Ok(())
    }
}

impl Gfx {
    pub(crate) fn new(hwnd: HWND) -> Result<Gfx> {
        unsafe {
            let mut d3d: Option<ID3D11Device> = None;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
            let dxgi: IDXGIDevice = d3d.unwrap().cast()?;
            let d2f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d: ID2D1Device = d2f.CreateDevice(&dxgi)?;
            let _ = d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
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
            let ui = w!("Segoe UI Variable Text");
            Ok(Gfx {
                text: fmt(ui, DWRITE_FONT_WEIGHT_NORMAL, 13.0, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                title: fmt(ui, DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.0, DWRITE_TEXT_ALIGNMENT_LEADING)?,
                icon: fmt(w!("Segoe Fluent Icons"), DWRITE_FONT_WEIGHT_NORMAL, 14.0, DWRITE_TEXT_ALIGNMENT_LEADING)?,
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
            BARS.with_borrow_mut(|bars| bars.iter_mut().filter(|b| b.hwnd == hwnd).for_each(Bar::reserve));
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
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
