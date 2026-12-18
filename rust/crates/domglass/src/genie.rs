//! A window going into its dock icon when the dock minimises it, and coming back out of it when the dock restores it (the macOS
//! "genie"). The window is captured (`PrintWindow`, the full DirectComposition content) and minimised at once with the system's own
//! animation turned off; a transparent overlay just under the dock then draws the picture in thin horizontal slices whose
//! rows nearest the dock travel first and whose width narrows to the icon's, a funnel into the icon. Restoring runs it backwards
//! from the picture kept at minimise time, then restores the window under it.
//!
//! A window minimised some other way (its title bar, Win+D) has no picture kept: it restores the plain way.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_LINEAR, ID2D1Bitmap1, ID2D1DeviceContext,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED, DwmGetWindowAttribute, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HGDIOBJ, ReleaseDC,
    SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

use crate::anim;
use crate::bar::Gfx;

/// Seconds the window takes to go in, and to come out.
const IN_S: f32 = 0.5;
const OUT_S: f32 = 0.44;
/// Slices of the picture: one per few px of the window's height, so the funnel's sides look curved, not stepped.
pub fn slices(h_px: f32) -> usize {
    ((h_px / 4.0) as usize).clamp(48, 240)
}
/// Pictures kept for windows the dock minimised (the newest ones), and their largest width.
const KEEP: usize = 6;
const MAX_W: u32 = 1280;
const CLASS: PCWSTR = w!("DomGlass.Genie");

/// A rectangle in screen px, as floats.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rf {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Rf {
    fn of(r: (i32, i32, i32, i32)) -> Rf {
        Rf { l: r.0 as f32, t: r.1 as f32, r: r.2 as f32, b: r.3 as f32 }
    }
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Where row `v` (0 = the window's top, 1 = its bottom) of the picture is at progress `u` (0 = the window, 1 = the icon):
/// (y, left, right). The bottom rows start at once, the top ones a little later, and the width narrows sooner than the rows
/// travel: the funnel.
pub fn row(win: Rf, icon: Rf, u: f32, v: f32) -> (f32, f32, f32) {
    const LAG: f32 = 0.5;
    let pv = smooth(u * (1.0 + LAG) - LAG * (1.0 - v));
    let pw = smooth(pv * 1.7);
    let y = anim::lerp(win.t + v * (win.b - win.t), icon.t + v * (icon.b - icon.t), pv);
    (y, anim::lerp(win.l, icon.l, pw), anim::lerp(win.r, icon.r, pw))
}

/// The picture fades out as it reaches the icon.
pub fn alpha(u: f32) -> f32 {
    1.0 - smooth((u - 0.78) / 0.22)
}

struct Shot {
    hwnd: isize,
    /// the window's visible rectangle when it was taken (screen px)
    rect: (i32, i32, i32, i32),
    w: u32,
    h: u32,
    bgra: Vec<u8>,
}

struct Run {
    shot: Shot,
    icon: Rf,
    start: Instant,
    /// going in (minimise) or coming out (restore)
    going_in: bool,
    /// frames since the window was restored under the picture; the overlay goes once it is on screen
    landed: Option<u32>,
}

struct Overlay {
    hwnd: HWND,
    gfx: Gfx,
    origin: (i32, i32),
    size: (i32, i32),
    run: Option<Run>,
    bitmap: Option<ID2D1Bitmap1>,
}

thread_local! {
    static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
    static SHOTS: RefCell<VecDeque<Shot>> = const { RefCell::new(VecDeque::new()) };
}

fn frame_bounds(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32) }.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// The window's visible part as BGRA (opaque), at most MAX_W wide (halved until it fits).
fn capture(hwnd: HWND) -> Option<Shot> {
    let mut wr = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut wr) }.ok()?;
    let vis = frame_bounds(hwnd).unwrap_or(wr);
    let (ww, wh) = (wr.right - wr.left, wr.bottom - wr.top);
    if ww <= 0 || wh <= 0 || ww > 16384 || wh > 16384 {
        return None;
    }
    let mut full = vec![0u8; (ww * wh * 4) as usize];
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: ww,
                biHeight: -wh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let ok = match CreateDIBSection(Some(mem), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(dib) if !bits.is_null() => {
                let old = SelectObject(mem, HGDIOBJ(dib.0));
                let ok = PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(2)).as_bool(); // PW_RENDERFULLCONTENT
                if ok {
                    std::ptr::copy_nonoverlapping(bits as *const u8, full.as_mut_ptr(), full.len());
                }
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(dib.0));
                ok
            }
            _ => false,
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ok {
            return None;
        }
    }
    // crop the invisible resize borders, make it opaque, halve until it is small enough
    let (cx, cy) = ((vis.left - wr.left).clamp(0, ww - 1), (vis.top - wr.top).clamp(0, wh - 1));
    let (mut w, mut h) = ((vis.right - vis.left).min(ww - cx).max(1) as u32, (vis.bottom - vis.top).min(wh - cy).max(1) as u32);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let s = (((cy as u32 + y) * ww as u32 + cx as u32) * 4) as usize;
        px.extend_from_slice(&full[s..s + (w * 4) as usize]);
    }
    for p in px.chunks_exact_mut(4) {
        p[3] = 255;
    }
    while w > MAX_W {
        (px, w, h) = halve(&px, w, h);
    }
    Some(Shot { hwnd: hwnd.0 as isize, rect: (vis.left, vis.top, vis.right, vis.bottom), w, h, bgra: px })
}

/// Box filter to half size.
pub fn halve(px: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    let at = |xx: u32, yy: u32, c: u32| px[((yy.min(h - 1) * w + xx.min(w - 1)) * 4 + c) as usize] as u32;
    for y in 0..nh {
        for x in 0..nw {
            for c in 0..4 {
                let (x2, y2) = (x * 2, y * 2);
                let sum = at(x2, y2, c) + at(x2 + 1, y2, c) + at(x2, y2 + 1, c) + at(x2 + 1, y2 + 1, c);
                out[((y * nw + x) * 4 + c) as usize] = ((sum + 2) / 4) as u8;
            }
        }
    }
    (out, nw, nh)
}

fn no_system_animation(hwnd: HWND, off: bool) {
    let v = BOOL::from(off);
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &v as *const _ as *const _, size_of::<BOOL>() as u32);
    }
}

/// Minimises `hwnd` into the icon at `icon` (screen px). Falls back to a plain minimise when the window cannot be captured.
pub fn minimize(hwnd: HWND, icon: (i32, i32, i32, i32), dock: HWND) {
    let shot = capture(hwnd);
    no_system_animation(hwnd, shot.is_some());
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    no_system_animation(hwnd, false);
    let Some(shot) = shot else { return };
    let keep = Shot { bgra: shot.bgra.clone(), ..shot };
    SHOTS.with_borrow_mut(|s| {
        s.retain(|x| x.hwnd != keep.hwnd);
        s.push_back(keep);
        while s.len() > KEEP {
            s.pop_front();
        }
    });
    start(Run { shot, icon: Rf::of(icon), start: Instant::now(), going_in: true, landed: None }, dock);
}

/// Restores `hwnd` out of the icon at `icon`, then brings it to the front. A window the dock did not minimise restores plainly.
pub fn restore(hwnd: HWND, icon: (i32, i32, i32, i32), dock: HWND) {
    let shot = SHOTS.with_borrow_mut(|s| s.iter().position(|x| x.hwnd == hwnd.0 as isize).and_then(|i| s.remove(i)));
    match shot {
        Some(shot) => start(Run { shot, icon: Rf::of(icon), start: Instant::now(), going_in: false, landed: None }, dock),
        None => unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        },
    }
}

fn start(run: Run, dock: HWND) {
    // a run still under way ends now (its window is restored if it was coming out)
    finish_now();
    let r = run.shot.rect;
    let i = run.icon;
    let (l, t) = (r.0.min(i.l as i32), r.1.min(i.t as i32));
    let (rr, b) = (r.2.max(i.r as i32), r.3.max(i.b as i32));
    let restore_now = OVERLAY.with_borrow_mut(|o| {
        if o.is_none() {
            match create() {
                Ok(ov) => *o = Some(ov),
                Err(e) => {
                    log::warn!("genie: no overlay: {e}");
                    return Some(run);
                }
            }
        }
        let Some(ov) = o.as_mut() else { return Some(run) };
        ov.origin = (l, t);
        if ov.size != (rr - l, b - t) {
            ov.size = (rr - l, b - t);
            ov.gfx.surface = None;
        }
        ov.bitmap = None;
        // just under the dock, so the picture goes into the icon rather than over it
        unsafe {
            let _ = SetWindowPos(ov.hwnd, Some(dock), l, t, rr - l, b - t, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        ov.run = Some(run);
        if let Err(e) = ov.draw() {
            log::warn!("genie: draw: {e}");
        }
        anim::frames_on(ov.hwnd);
        None
    });
    if let Some(run) = restore_now.filter(|r| !r.going_in) {
        land(HWND(run.shot.hwnd as *mut _));
    }
}

/// Ends the run under way at once.
fn finish_now() {
    let run = OVERLAY.with_borrow_mut(|o| {
        let ov = o.as_mut()?;
        anim::frames_off(ov.hwnd);
        unsafe {
            let _ = ShowWindow(ov.hwnd, SW_HIDE);
        }
        ov.bitmap = None;
        ov.run.take()
    });
    if let Some(run) = run.filter(|r| !r.going_in && r.landed.is_none()) {
        land(HWND(run.shot.hwnd as *mut _));
    }
}

/// The window comes back for real, with no animation of its own. Called with no borrow held: it sends messages.
fn land(h: HWND) {
    no_system_animation(h, true);
    unsafe {
        let _ = ShowWindow(h, SW_RESTORE);
        let _ = SetForegroundWindow(h);
    }
    no_system_animation(h, false);
}

fn create() -> windows::core::Result<Overlay> {
    unsafe {
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: GetModuleHandleW(None)?.into(), lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&wc); // 0 when already registered: fine
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT,
            CLASS,
            w!("DomGlass genie"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?;
        Ok(Overlay { hwnd, gfx: Gfx::new(hwnd)?, origin: (0, 0), size: (0, 0), run: None, bitmap: None })
    }
}

impl Overlay {
    /// Progress 0 (the window) to 1 (the icon) now, and whether the run is over.
    fn progress(run: &Run) -> (f32, bool) {
        let secs = run.start.elapsed().as_secs_f32();
        let d = if run.going_in { IN_S } else { OUT_S };
        let t = (secs / d).min(1.0);
        // ease in and out, the window gathering speed into the icon / slowing into place
        let e = smooth(t);
        (if run.going_in { e } else { 1.0 - e }, t >= 1.0)
    }

    fn draw(&mut self) -> windows::core::Result<()> {
        let Some(run) = self.run.as_ref() else { return Ok(()) };
        let (w, h) = self.size;
        if w <= 0 || h <= 0 {
            return Ok(());
        }
        let (u, _) = Self::progress(run);
        unsafe {
            if self.gfx.surface.is_none() {
                let s = self.gfx.dcomp.CreateSurface(w as u32, h as u32, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ALPHA_MODE_PREMULTIPLIED)?;
                self.gfx.visual.SetContent(&s)?;
                self.gfx.surface = Some(s);
            }
            let Some(surface) = self.gfx.surface.clone() else { return Ok(()) };
            let mut off = Default::default();
            let dc: ID2D1DeviceContext = surface.BeginDraw(None, &mut off)?;
            dc.SetDpi(96.0, 96.0);
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            if self.bitmap.is_none() {
                let s = &run.shot;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    ..Default::default()
                };
                self.bitmap = dc.CreateBitmap(D2D_SIZE_U { width: s.w, height: s.h }, Some(s.bgra.as_ptr() as *const _), s.w * 4, &props).ok();
            }
            if let Some(bmp) = self.bitmap.as_ref() {
                let (ox, oy) = (off.x as f32 - self.origin.0 as f32, off.y as f32 - self.origin.1 as f32);
                let win = Rf::of(run.shot.rect);
                let a = alpha(u);
                let n = slices(win.b - win.t);
                for i in 0..n {
                    let (v0, v1) = (i as f32 / n as f32, (i + 1) as f32 / n as f32);
                    let (_, l, rr) = row(win, run.icon, u, (v0 + v1) / 2.0);
                    let (top, _, _) = row(win, run.icon, u, v0);
                    let (bot, _, _) = row(win, run.icon, u, v1);
                    if bot - top < 0.05 {
                        continue;
                    }
                    let dst = D2D_RECT_F { left: ox + l, top: oy + top, right: ox + rr, bottom: oy + bot + 0.6 }; // +0.6: no seams
                    let src = D2D_RECT_F { left: 0.0, top: v0 * run.shot.h as f32, right: run.shot.w as f32, bottom: v1 * run.shot.h as f32 };
                    dc.DrawBitmap(bmp, Some(&dst), a, D2D1_INTERPOLATION_MODE_LINEAR, Some(&src), None);
                }
            }
            surface.EndDraw()?;
            self.gfx.dcomp.Commit()?;
        }
        Ok(())
    }

    fn put_away(&mut self) {
        self.run = None;
        self.bitmap = None;
        anim::frames_off(self.hwnd);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

fn on_frame() {
    let land_now = OVERLAY.with_borrow_mut(|o| {
        let ov = o.as_mut()?;
        let run = ov.run.as_mut()?;
        if let Some(n) = run.landed.as_mut() {
            // the restored window is on screen (two frames later): the picture over it goes
            *n += 1;
            if *n >= 2 {
                ov.put_away();
            }
            return None;
        }
        let (_, done) = Overlay::progress(run);
        if let Err(e) = ov.draw() {
            log::warn!("genie: draw: {e}");
        }
        if !done {
            return None;
        }
        let run = ov.run.as_mut()?;
        if run.going_in {
            ov.put_away();
            return None;
        }
        run.landed = Some(0);
        Some(HWND(run.shot.hwnd as *mut _))
    });
    if let Some(h) = land_now {
        land(h);
    }
}

pub fn close_all() {
    OVERLAY.with_borrow_mut(|o| {
        if let Some(ov) = o.take() {
            anim::frames_off(ov.hwnd);
            unsafe {
                let _ = DestroyWindow(ov.hwnd);
            }
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        anim::WM_FRAME => {
            on_frame();
            LRESULT(0)
        }
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: Rf = Rf { l: 100.0, t: 100.0, r: 900.0, b: 700.0 };
    const ICON: Rf = Rf { l: 480.0, t: 1000.0, r: 514.0, b: 1034.0 };

    #[test]
    fn starts_as_the_window_and_ends_as_the_icon() {
        for v in [0.0, 0.3, 1.0] {
            let (y, l, r) = row(WIN, ICON, 0.0, v);
            assert_eq!((l, r), (WIN.l, WIN.r));
            assert!((y - (WIN.t + v * 600.0)).abs() < 1e-3);
            let (y, l, r) = row(WIN, ICON, 1.0, v);
            assert_eq!((l, r), (ICON.l, ICON.r));
            assert!((y - (ICON.t + v * 34.0)).abs() < 1e-3);
        }
    }

    #[test]
    fn the_bottom_leads_and_the_sides_narrow_into_a_funnel() {
        let u = 0.4;
        let (_, lt, rt) = row(WIN, ICON, u, 0.0);
        let (_, lb, rb) = row(WIN, ICON, u, 1.0);
        // the bottom is narrower (further along) than the top
        assert!(rb - lb < rt - lt);
        // and rows stay in order at every moment: the picture never folds over itself
        for k in 0..=20 {
            let u = k as f32 / 20.0;
            let mut last = f32::MIN;
            for i in 0..=40 {
                let (y, _, _) = row(WIN, ICON, u, i as f32 / 40.0);
                assert!(y >= last - 1e-3, "fold at u={u} v={}", i as f32 / 40.0);
                last = y;
            }
        }
    }

    #[test]
    fn fades_only_at_the_end() {
        assert_eq!(alpha(0.0), 1.0);
        assert_eq!(alpha(0.7), 1.0);
        assert_eq!(alpha(1.0), 0.0);
    }

    #[test]
    fn halve_averages() {
        let px = vec![
            0, 0, 0, 255, 4, 4, 4, 255, //
            8, 8, 8, 255, 12, 12, 12, 255,
        ];
        let (out, w, h) = halve(&px, 2, 2);
        assert_eq!((w, h), (1, 1));
        assert_eq!(out, vec![6, 6, 6, 255]);
    }
}
