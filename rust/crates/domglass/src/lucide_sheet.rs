//! `domglass --render-icons <file.png> [scale]`: draws every Lucide icon the shell uses, at the sizes it uses them, into a PNG, offscreen
//! (a WIC bitmap behind a Direct2D render target). It touches no window and needs no running instance, so the icons can be checked by eye
//! without closing the user's DomGlass.
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES, D2D1CreateFactory, ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICImagingFactory, WICBitmapCacheOnLoad,
    WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{PCWSTR, Result};

use crate::draw::{Fonts, T};
use crate::lucide::{self, STROKE};
use crate::lucide_icons::{ALL, LUCIDE_VERSION};

/// The sizes the shell draws its icons at (DIP), plus a large one to judge the shapes.
const SIZES: [f32; 5] = [11.0, 14.0, 18.0, 24.0, 40.0];
const COLS: usize = 6;
const CELL_W: f32 = 168.0;
const CELL_H: f32 = 78.0;
const TOP: f32 = 34.0;

fn rect(l: f32, t: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: l + w, bottom: t + h }
}

/// Renders the sheet at `scale` (2.0 = a 200% screen) and saves it as PNG. False, with the reason on stderr, when something fails.
pub fn render(path: &str, scale: f32) -> bool {
    match try_render(path, scale.clamp(1.0, 8.0)) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("render-icons: {e}");
            false
        }
    }
}

fn try_render(path: &str, scale: f32) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let rows = ALL.len().div_ceil(COLS);
        let (wd, hd) = (CELL_W * COLS as f32, TOP + CELL_H * rows as f32);
        let (w, h) = ((wd * scale).ceil() as u32, (hd * scale).ceil() as u32);
        let bitmap: IWICBitmap = wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;

        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let rt = factory.CreateWicBitmapRenderTarget(&bitmap, &D2D1_RENDER_TARGET_PROPERTIES::default())?;
        rt.SetDpi(96.0 * scale, 96.0 * scale);
        let fonts = Fonts::new()?;
        let ink = |a: f32| D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a };
        let brush = rt.CreateSolidColorBrush(&ink(1.0), None)?;
        let text = |s: &str, r: D2D_RECT_F, t: T, a: f32| {
            if let Some(f) = fonts.get(&t) {
                brush.SetColor(&ink(a));
                let u: Vec<u16> = s.encode_utf16().collect();
                rt.DrawText(&u, &f, &r, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            }
        };

        rt.BeginDraw();
        rt.Clear(Some(&D2D1_COLOR_F { r: 0.13, g: 0.13, b: 0.16, a: 1.0 }));
        text(
            &format!("Lucide {LUCIDE_VERSION}, stroke {STROKE} in 24x24, drawn at {} DIP, scale {scale}", SIZES.map(|s| s.to_string()).join(" / ")),
            rect(10.0, 0.0, wd - 20.0, TOP),
            T::ui(11.0),
            0.7,
        );
        for (i, &icon) in ALL.iter().enumerate() {
            let (cx, cy) = (CELL_W * (i % COLS) as f32, TOP + CELL_H * (i / COLS) as f32);
            let mut x = cx + 10.0;
            for s in SIZES {
                brush.SetColor(&ink(1.0));
                lucide::draw(&rt, icon, rect(x, cy + 8.0 + (40.0 - s) / 2.0, s, s), &brush);
                x += s + 7.0;
            }
            text(&format!("{icon:?}  ({})", icon.name()), rect(cx + 10.0, cy + 52.0, CELL_W - 12.0, 16.0), T::ui(9.5), 0.6);
        }
        rt.EndDraw(None, None)?;
        save_png(&wic, &bitmap, path, w, h)
    }
}

unsafe fn save_png(wic: &IWICImagingFactory, bitmap: &IWICBitmap, path: &str, w: u32, h: u32) -> Result<()> {
    unsafe {
        let enc = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        let stream = wic.CreateStream()?;
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let Some(frame) = frame else { return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)) };
        frame.Initialize(None)?;
        frame.SetSize(w, h)?;
        let mut format = GUID_WICPixelFormat32bppPBGRA;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(bitmap, std::ptr::null())?;
        frame.Commit()?;
        enc.Commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole offscreen path (WIC bitmap, Direct2D target, every icon, PNG encoder) produces a real PNG.
    #[test]
    fn the_sheet_renders_to_a_png() {
        let path = std::env::temp_dir().join("domglass-icons-test.png");
        let _ = std::fs::remove_file(&path);
        assert!(render(&path.to_string_lossy(), 2.0));
        let bytes = std::fs::read(&path).unwrap_or_default();
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']), "not a PNG");
        assert!(bytes.len() > 4000, "the sheet is blank ({} bytes)", bytes.len());
        let _ = std::fs::remove_file(&path);
    }
}
