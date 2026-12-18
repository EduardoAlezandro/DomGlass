//! Shell icons as premultiplied BGRA pixels (C#: ShellIcons), cached by name and size. The pixels are plain bytes, so any thread
//! can warm them and every window makes its own Direct2D bitmap from them (a bitmap belongs to one device). The name is anything the
//! shell parses: a path, an exe, a `shell:AppsFolder\id`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HGDIOBJ, ReleaseDC};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY};
use windows::core::{HSTRING, PCWSTR};

/// The size the lists draw at (34 DIP at most, 48 px is exact at 150 %) and the size of the big icons (Launchpad, details).
pub const SMALL: u32 = 48;
pub const LARGE: u32 = 96;

pub struct Px {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
}

static CACHE: Mutex<Option<HashMap<(String, u32), Option<Arc<Px>>>>> = Mutex::new(None);

/// The icon at `px`, from the cache or from the shell (the calling thread needs COM). None when the shell has none.
pub fn load(name: &str, px: u32) -> Option<Arc<Px>> {
    let key = (name.to_lowercase(), px);
    if let Some(hit) = CACHE.lock().unwrap_or_else(|p| p.into_inner()).as_ref().and_then(|m| m.get(&key)) {
        return hit.clone();
    }
    let got = shell_icon(name, px).map(Arc::new);
    CACHE.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).insert(key, got.clone());
    got
}

fn shell_icon(name: &str, px: u32) -> Option<Px> {
    // the exact size, no SIIGBF_BIGGERSIZEOK: that flag hands back 256 px bitmaps, ~7x the memory for every preloaded app
    shell_image(name, px, SIIGBF_ICONONLY)
}

/// A picture's thumbnail fitted in `px` x `px` (the search's preview), not cached: it is big and seen once. None for anything that
/// has no thumbnail of its own (the shell would give its icon).
pub fn thumbnail(path: &str, px: u32) -> Option<Px> {
    shell_image(path, px, SIIGBF_THUMBNAILONLY)
}

fn shell_image(name: &str, px: u32, flags: SIIGBF) -> Option<Px> {
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(name), None).ok()?;
        let hbmp = factory.GetImage(SIZE { cx: px as i32, cy: px as i32 }, flags).ok()?;
        let mut bm = BITMAP::default();
        let got = GetObjectW(HGDIOBJ(hbmp.0), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        let (w, h) = (bm.bmWidth.max(0) as u32, bm.bmHeight.unsigned_abs());
        if got == 0 || w == 0 || h == 0 {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            return None;
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let screen = GetDC(None);
        let lines = GetDIBits(screen, hbmp, 0, h, Some(bgra.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, screen);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        if lines == 0 {
            return None;
        }
        // a bitmap with no alpha at all (most photo thumbnails, old icons) is opaque, not invisible
        if bgra.chunks_exact(4).all(|c| c[3] == 0) {
            bgra.chunks_exact_mut(4).for_each(|c| c[3] = 255);
        }
        crate::dock::premultiply_if_straight(&mut bgra);
        Some(Px { w, h, bgra })
    }
}

/// The exe's FileDescription ("Brave Browser" for brave.exe), the name the shell shows (C#: FileVersionInfo.FileDescription).
pub fn file_description(exe: &str) -> Option<String> {
    unsafe {
        let path = HSTRING::from(exe);
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, buf.as_mut_ptr() as *mut _).ok()?;
        let query = |sub: &str| -> Option<(*mut std::ffi::c_void, u32)> {
            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
            let ok = VerQueryValueW(buf.as_ptr() as *const _, &HSTRING::from(sub), &mut p, &mut len).as_bool();
            (ok && !p.is_null() && len > 0).then_some((p, len))
        };
        let mut langs = vec!["040904B0".to_string()];
        if let Some((p, len)) = query(r"\VarFileInfo\Translation")
            && len >= 4
        {
            let w = std::slice::from_raw_parts(p as *const u16, 2);
            langs.insert(0, format!("{:04X}{:04X}", w[0], w[1]));
        }
        langs.iter().find_map(|l| {
            let (p, _) = query(&format!(r"\StringFileInfo\{l}\FileDescription"))?;
            PCWSTR(p as *const u16).to_string().ok()
        })
    }
}
