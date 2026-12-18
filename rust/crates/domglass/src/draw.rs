//! Immediate-mode drawing and hit testing over a Direct2D device context, for the top's panels (control center, notifications,
//! tray flyout). Every frame the panel's content walks its layout, drawing and asking `hover`/`click` for each widget, so there is
//! no widget tree to keep in step with the state (C#: the WPF elements those panels were built from).
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_PROPERTIES1, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT, ID2D1DeviceContext, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows_numerics::Vector2;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;
use windows::core::Interface;
use windows::core::{Result, w};

use crate::lucide::{self, Icon};

/// A BGRA premultiplied picture.
#[derive(Clone, PartialEq)]
pub struct Img {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

/// A float rectangle in DIP.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct R {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl R {
    pub fn new(l: f32, t: f32, w: f32, h: f32) -> R {
        R { l, t, r: l + w, b: t + h }
    }
    pub fn w(&self) -> f32 {
        self.r - self.l
    }
    pub fn h(&self) -> f32 {
        self.b - self.t
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
    pub fn inset(&self, d: f32) -> R {
        R { l: self.l + d, t: self.t + d, r: self.r - d, b: self.b - d }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// How a piece of text looks (Segoe UI Variable Text), or, for `T::icon`, how a Lucide icon is drawn: its size, colour, opacity and alignment.
#[derive(Clone, Copy)]
pub struct T {
    pub size: f32,
    pub weight: i32,
    pub align: Align,
    pub alpha: f32,
    pub rgb: (f32, f32, f32),
    pub wrap: bool,
}

impl T {
    pub fn ui(size: f32) -> T {
        T { size, weight: 400, align: Align::Left, alpha: 1.0, rgb: (1.0, 1.0, 1.0), wrap: false }
    }
    pub fn icon(size: f32) -> T {
        T { align: Align::Center, ..T::ui(size) }
    }
    pub fn bold(self) -> T {
        T { weight: 600, ..self }
    }
    pub fn light(self) -> T {
        T { weight: 300, ..self }
    }
    pub fn left(self) -> T {
        T { align: Align::Left, ..self }
    }
    pub fn center(self) -> T {
        T { align: Align::Center, ..self }
    }
    pub fn right(self) -> T {
        T { align: Align::Right, ..self }
    }
    pub fn alpha(self, alpha: f32) -> T {
        T { alpha, ..self }
    }
    pub fn rgb(self, rgb: (f32, f32, f32)) -> T {
        T { rgb, ..self }
    }
    pub fn wrapped(self) -> T {
        T { wrap: true, ..self }
    }
}

/// The accent colour (C#: Settings.Accent default "#7C5CFF"); the settings port makes it configurable.
pub const ACCENT: (f32, f32, f32) = (0x7C as f32 / 255.0, 0x5C as f32 / 255.0, 1.0);

pub fn white(a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a }
}

fn rgba(rgb: (f32, f32, f32), a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: rgb.0, g: rgb.1, b: rgb.2, a }
}

/// DirectWrite text formats, built once per look.
pub struct Fonts {
    dw: IDWriteFactory,
    cache: RefCell<HashMap<(i32, i32, Align, bool), IDWriteTextFormat>>,
}

impl Fonts {
    pub fn new() -> Result<Fonts> {
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        Ok(Fonts { dw, cache: RefCell::new(HashMap::new()) })
    }

    pub fn get(&self, t: &T) -> Option<IDWriteTextFormat> {
        let key = (t.weight, (t.size * 10.0) as i32, t.align, t.wrap);
        if let Some(f) = self.cache.borrow().get(&key) {
            return Some(f.clone());
        }
        let f = self.make(t).ok()?;
        self.cache.borrow_mut().insert(key, f.clone());
        Some(f)
    }

    fn make(&self, t: &T) -> Result<IDWriteTextFormat> {
        unsafe {
            let f = self.dw.CreateTextFormat(w!("Segoe UI Variable Text"), None, DWRITE_FONT_WEIGHT(t.weight), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, t.size, w!("pt-BR"))?;
            let al: DWRITE_TEXT_ALIGNMENT = match t.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            };
            f.SetTextAlignment(al)?;
            f.SetParagraphAlignment(if t.wrap { DWRITE_PARAGRAPH_ALIGNMENT_NEAR } else { DWRITE_PARAGRAPH_ALIGNMENT_CENTER })?;
            f.SetWordWrapping(if t.wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP })?;
            let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
            let sign = self.dw.CreateEllipsisTrimmingSign(&f)?;
            f.SetTrimming(&trim, &sign)?;
            Ok(f)
        }
    }

    /// Width and height of `s` in DIP (wrapped at `max_w` when the style wraps).
    pub fn measure(&self, s: &str, t: &T, max_w: f32) -> (f32, f32) {
        let Some(f) = self.get(t) else { return (0.0, 0.0) };
        let u: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.dw.CreateTextLayout(&u, &f, max_w, 10_000.0) else { return (0.0, 0.0) };
            let mut m = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut m).is_err() {
                return (0.0, 0.0);
            }
            (m.widthIncludingTrailingWhitespace, m.height)
        }
    }
}

/// One frame of drawing. `ox`/`oy` is where the surface starts in the texture (BeginDraw's offset), in DIP.
/// Little transitions of an immediate-mode panel (hover plates fading, switch knobs sliding): one eased value per
/// widget, keyed by where the widget sits and a tag. A value first seen starts at its target, so a panel opens still.
#[derive(Default)]
pub struct Tweens {
    vals: std::collections::HashMap<(i32, i32, u8), f32>,
    /// Seconds since the last frame (the panel sets it).
    pub dt: f32,
    /// Some value has not reached its target yet: the panel asks for another frame.
    pub moving: bool,
}

impl Tweens {
    /// Moves the value of `key` toward `target` (an exponential ease, about 150 ms) and returns it.
    pub fn ease(&mut self, key: (f32, f32, u8), target: f32) -> f32 {
        let k = (key.0.round() as i32, key.1.round() as i32, key.2);
        let a = 1.0 - (-self.dt * 18.0).exp();
        let v = self.vals.entry(k).or_insert(target);
        *v += (target - *v) * a;
        if (target - *v).abs() < 0.004 {
            *v = target;
        } else {
            self.moving = true;
        }
        *v
    }
    pub fn clear(&mut self) {
        self.vals.clear();
        self.moving = false;
    }
}

pub struct Ui<'a> {
    pub dc: &'a ID2D1DeviceContext,
    pub fonts: &'a Fonts,
    brush: ID2D1SolidColorBrush,
    pub ox: f32,
    pub oy: f32,
    pub mouse: Option<(f32, f32)>,
    pub down: bool,
    /// Where the left button was pressed / released this frame.
    pub pressed: Option<(f32, f32)>,
    pub clicked: Option<(f32, f32)>,
    pub right_clicked: Option<(f32, f32)>,
    /// The panel window (an id for drop zones), its size in DIP, its top left on the screen in px, the scale, and the pointer on the screen in px.
    pub window: isize,
    pub size: (f32, f32),
    pub origin: (i32, i32),
    pub scale: f32,
    pub cursor: Option<(i32, i32)>,
    /// A widget asked the panel to hide (C#: Dismiss() after launching something).
    pub close: std::cell::Cell<bool>,
    /// Wheel notches this frame (positive = up).
    pub wheel: f32,
    /// The panel's transitions, lent for this frame.
    pub tw: std::cell::RefCell<Tweens>,
}

impl<'a> Ui<'a> {
    pub fn new(dc: &'a ID2D1DeviceContext, fonts: &'a Fonts, ox: f32, oy: f32) -> Result<Ui<'a>> {
        let brush = unsafe { dc.CreateSolidColorBrush(&white(1.0), None)? };
        Ok(Ui { dc, fonts, brush, ox, oy, mouse: None, down: false, pressed: None, clicked: None, right_clicked: None, window: 0, size: (0.0, 0.0), origin: (0, 0), scale: 1.0, cursor: None, close: std::cell::Cell::new(false), wheel: 0.0, tw: Default::default() })
    }

    fn rc(&self, r: R) -> D2D_RECT_F {
        D2D_RECT_F { left: self.ox + r.l, top: self.oy + r.t, right: self.ox + r.r, bottom: self.oy + r.b }
    }

    fn rr(&self, r: R, radius: f32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT { rect: self.rc(r), radiusX: radius, radiusY: radius }
    }

    /// A DIP rect of this surface as screen pixels (left, top, right, bottom).
    pub fn to_screen(&self, r: R) -> (i32, i32, i32, i32) {
        let p = |v: f32, o: i32| o + (v * self.scale).round() as i32;
        (p(r.l, self.origin.0), p(r.t, self.origin.1), p(r.r, self.origin.0), p(r.b, self.origin.1))
    }

    pub fn hover(&self, r: R) -> bool {
        self.mouse.is_some_and(|(x, y)| r.contains(x, y))
    }

    /// An eased 0..1 for the widget at `r` (see `Tweens`); `tag` tells apart two transitions of one widget.
    pub fn ease(&self, r: R, tag: u8, target: f32) -> f32 {
        self.tw.borrow_mut().ease((r.l, r.t, tag), target)
    }

    /// A hover plate that fades in and out: `alpha` of white at full hover. Returns whether the pointer is over `r`.
    pub fn hover_plate(&self, r: R, radius: f32, alpha: f32) -> bool {
        let h = self.hover(r);
        let k = self.ease(r, 0, if h { 1.0 } else { 0.0 });
        if k > 0.0 {
            self.fill(r, radius, white(alpha * k));
        }
        h
    }

    /// The button was released over `r` this frame.
    pub fn click(&self, r: R) -> bool {
        self.clicked.is_some_and(|(x, y)| r.contains(x, y))
    }

    pub fn clear(&self) {
        unsafe { self.dc.Clear(Some(&rgba((0.0, 0.0, 0.0), 0.0))) }
    }

    pub fn fill(&self, r: R, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            if radius > 0.0 {
                self.dc.FillRoundedRectangle(&self.rr(r, radius), &self.brush);
            } else {
                self.dc.FillRectangle(&self.rc(r), &self.brush);
            }
        }
    }

    pub fn stroke(&self, r: R, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.dc.DrawRoundedRectangle(&self.rr(r, radius), &self.brush, 1.0, None);
        }
    }

    pub fn dot(&self, cx: f32, cy: f32, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            let e = D2D1_ELLIPSE { point: Vector2 { X: self.ox + cx, Y: self.oy + cy }, radiusX: radius, radiusY: radius };
            self.dc.FillEllipse(&e, &self.brush);
        }
    }

    /// Rounded rect filled with a white gradient of alpha `from` to `to` along (x0,y0)-(x1,y1), as fractions of the rect.
    pub fn gradient(&self, r: R, radius: f32, from: f32, to: f32, line: ((f32, f32), (f32, f32)), stroke: bool) {
        unsafe {
            let stops = [D2D1_GRADIENT_STOP { position: 0.0, color: white(from) }, D2D1_GRADIENT_STOP { position: 1.0, color: white(to) }];
            let Ok(rt) = self.dc.cast::<ID2D1RenderTarget>() else { return };
            let Ok(coll) = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) else { return };
            let p = |f: (f32, f32)| Vector2 { X: self.ox + r.l + f.0 * r.w(), Y: self.oy + r.t + f.1 * r.h() };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: p(line.0), endPoint: p(line.1) };
            let Ok(b) = self.dc.CreateLinearGradientBrush(&props, None, &coll) else { return };
            if stroke {
                self.dc.DrawRoundedRectangle(&self.rr(r, radius), &b, 1.0, None);
            } else {
                self.dc.FillRoundedRectangle(&self.rr(r, radius), &b);
            }
        }
    }

    /// The glass surface on top of rf-glass's blur: a faint frost, a soft light on the upper half and a bright rim
    /// (C#: ShellWindow.Surface: Frost 0x12 to 0x03, Highlight 0x10 to 0 over the upper half, Rim 0x70 to 0x0A).
    pub fn surface(&self, r: R, radius: f32) {
        self.gradient(r, radius, 0x12 as f32 / 255.0, 0x03 as f32 / 255.0, ((0.0, 0.0), (1.0, 1.0)), false);
        let top = R { b: r.t + r.h() * 0.5, ..r.inset(1.0) };
        self.gradient(top, radius - 1.0, 0x10 as f32 / 255.0, 0.0, ((0.0, 0.0), (0.0, 1.0)), false);
        self.gradient(r.inset(0.5), radius - 0.5, 0x70 as f32 / 255.0, 0x0A as f32 / 255.0, ((0.0, 0.0), (1.0, 1.0)), true);
    }

    pub fn text(&self, s: &str, r: R, t: T) {
        let Some(f) = self.fonts.get(&t) else { return };
        let u: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&rgba(t.rgb, t.alpha));
            let rect = self.rc(r);
            if t.wrap {
                self.dc.PushAxisAlignedClip(&rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }
            self.dc.DrawText(&u, &f, &rect, &self.brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            if t.wrap {
                self.dc.PopAxisAlignedClip();
            }
        }
    }

    pub fn clip(&self, r: R) {
        unsafe { self.dc.PushAxisAlignedClip(&self.rc(r), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) }
    }

    pub fn unclip(&self) {
        unsafe { self.dc.PopAxisAlignedClip() }
    }

    /// Draws a BGRA premultiplied picture scaled into `r` (app logos, tray icons).
    pub fn bitmap(&self, r: R, img: &Img) {
        self.bitmap_alpha(r, img, 1.0);
    }

    pub fn bitmap_alpha(&self, r: R, img: &Img, opacity: f32) {
        if img.px.len() < (img.w * img.h * 4) as usize || img.w == 0 || img.h == 0 {
            return;
        }
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let Ok(bmp) = self.dc.CreateBitmap(D2D_SIZE_U { width: img.w, height: img.h }, Some(img.px.as_ptr() as *const _), img.w * 4, &props) else { return };
            self.dc.DrawBitmap(&bmp, Some(&self.rc(r)), opacity, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
        }
    }

    pub fn line(&self, r: R, alpha: f32) {
        self.fill(R { b: r.t + 1.0, ..r }, 0.0, white(alpha));
    }

    /// A Lucide icon of `t.size` DIP in `r`, placed by `t.align` and centered vertically, in `t.rgb` at `t.alpha`.
    pub fn icon(&self, icon: Icon, r: R, t: T) {
        let x = match t.align {
            Align::Left => r.l,
            Align::Center => r.l + (r.w() - t.size) / 2.0,
            Align::Right => r.r - t.size,
        };
        let sq = D2D_RECT_F { left: self.ox + x, top: self.oy + r.t + (r.h() - t.size) / 2.0, right: self.ox + x + t.size, bottom: self.oy + r.t + (r.h() + t.size) / 2.0 };
        unsafe {
            self.brush.SetColor(&rgba(t.rgb, t.alpha));
            lucide::draw(&self.dc, icon, sq, &self.brush);
        }
    }

    /// A flat icon button (C#: the "Glass" button style): an icon, a light plate under the pointer. True when clicked.
    pub fn glyph_button(&self, r: R, icon: Icon, size: f32, tint: Option<(f32, f32, f32)>) -> bool {
        self.hover_plate(r, 10.0, 0x24 as f32 / 255.0);
        self.icon(icon, r, T::icon(size).rgb(tint.unwrap_or((1.0, 1.0, 1.0))));
        self.click(r)
    }

    /// iOS-style switch, 38x20: pill track, knob, accent when on.
    pub fn switch(&self, r: R, on: bool, enabled: bool) -> bool {
        let a = if enabled { 1.0 } else { 0.4 };
        let k = self.ease(r, 1, if on { 1.0 } else { 0.0 }); // the knob slides, the track crossfades
        self.fill(r, r.h() / 2.0, white(0x38 as f32 / 255.0 * a * (1.0 - k)));
        if k > 0.0 {
            self.fill(r, r.h() / 2.0, rgba(ACCENT, a * k));
        }
        let kx = r.l + 2.0 + (r.w() - 4.0 - 16.0) * k;
        self.dot(kx + 8.0, r.t + r.h() / 2.0, 8.0, white(a));
        enabled && self.click(r)
    }

    /// Segmented level meter (26 thin ticks), `value` 0..1.
    pub fn meter(&self, r: R, value: f64) {
        let lit = (value * METER_TICKS as f64).round() as usize;
        let step = r.w() / METER_TICKS as f32;
        for i in 0..METER_TICKS {
            let x = r.l + step * i as f32 + (step - 3.0) / 2.0;
            let bar = R::new(x, r.t + (r.h() - 18.0) / 2.0, 3.0, 18.0);
            self.fill(bar, 1.5, white(if i < lit { 0.95 } else { 0.22 }));
        }
    }
}

pub const METER_TICKS: usize = 26;

/// The meter's value for a pointer at `x` over a meter spanning `l..r` (C#: Meter.Pick).
pub fn meter_pick(x: f32, l: f32, r: f32) -> f64 {
    (((x - l) / (r - l).max(1.0)) as f64).clamp(0.0, 1.0)
}

/// How many of the 6 dots of a Stat light up (C#: Stat.Set: ceil(fraction * 6)).
pub fn dots_lit(fraction: f64) -> usize {
    (fraction.clamp(0.0, 1.0) * 6.0).ceil() as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tweens_start_still_then_ease_and_settle() {
        let mut t = Tweens { dt: 1.0 / 60.0, ..Default::default() };
        assert_eq!(t.ease((10.0, 20.0, 0), 1.0), 1.0); // first sight: already there
        assert!(!t.moving);
        let mut v = t.ease((10.0, 20.0, 0), 0.0);
        assert!(v > 0.0 && v < 1.0 && t.moving);
        let mut frames = 1;
        while v > 0.0 {
            let prev = v;
            t.moving = false;
            v = t.ease((10.0, 20.0, 0), 0.0);
            assert!(v < prev && v >= 0.0, "monotonic, no overshoot");
            frames += 1;
            assert!(frames < 60, "settles within a second");
        }
        assert!(!t.moving && frames > 5, "but not instantly: {frames} frames");
        assert_eq!(t.ease((10.0, 20.0, 1), 1.0), 1.0, "another tag is another value");
    }

    #[test]
    fn meter_pick_clamps_to_the_ends() {
        assert_eq!(meter_pick(-5.0, 10.0, 110.0), 0.0);
        assert_eq!(meter_pick(60.0, 10.0, 110.0), 0.5);
        assert_eq!(meter_pick(500.0, 10.0, 110.0), 1.0);
    }

    #[test]
    fn dots_round_up() {
        assert_eq!(dots_lit(0.0), 0);
        assert_eq!(dots_lit(0.01), 1);
        assert_eq!(dots_lit(0.5), 3);
        assert_eq!(dots_lit(1.7), 6);
    }

    #[test]
    fn rect_contains_is_half_open() {
        let r = R::new(0.0, 0.0, 10.0, 10.0);
        assert!(r.contains(0.0, 0.0));
        assert!(!r.contains(10.0, 5.0));
    }
}
