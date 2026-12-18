//! The preview column at the right of the file manager (the Windows Explorer's preview pane, the Finder's preview column): the
//! selected item big (the shell's own thumbnail, so pictures, videos, PDFs and Office files all show), the first lines of a text
//! file, and its details (kind, size, dates, plus what the shell knows: dimensions, duration, artist, pages).

use std::path::Path;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_BESTEFFORT, IPropertyStore, PDFF_DEFAULT, PSFormatForDisplayAlloc, PSGetPropertyKeyFromName};
use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};
use windows::core::HSTRING;

use super::{Entry, fmt_date, fmt_size, kind_label, now_ticks, to_local, TICKS_PER_DAY};

/// Pixels asked for the preview's picture.
pub const PICTURE_PX: u32 = 768;
/// Bytes read for a text preview, and lines kept.
const TEXT_BYTES: usize = 16 * 1024;
const TEXT_LINES: usize = 80;
/// A folder's items are counted up to this many (a huge folder must not stall the window).
const COUNT_CAP: usize = 10_000;

/// What the preview shows for one path, built once when the selection lands on it.
#[derive(Default)]
pub struct Cache {
    pub path: String,
    /// the picture, once the thumbnail worker has it (bitmap, width, height in px)
    pub img: Option<(ID2D1Bitmap1, f32, f32)>,
    pub text: Option<Vec<String>>,
    pub info: Vec<(String, String)>,
}

impl Cache {
    /// Rebuilds the text and the details for `e` (the picture comes later, from the worker).
    pub fn load(&mut self, e: &Entry) {
        *self = Cache { path: e.path.clone(), ..Default::default() };
        // ponytail: this runs on the window's thread; a cloud placeholder (reading downloads it) or a network path (a slow share,
        // other people's property handlers) gets only what the listing already knows. Move it to the worker if local disks stall.
        let far = is_far(&e.path);
        self.text = if e.dir || far { None } else { text_of(&e.path) };
        self.info = details(e, far);
    }
}

/// Extensions read as text even when the shell has no thumbnail for them.
const TEXTS: [&str; 34] = [
    "txt", "md", "log", "csv", "json", "jsonc", "xml", "yml", "yaml", "toml", "ini", "cfg", "conf", "rs", "cs", "py", "js", "ts",
    "tsx", "jsx", "html", "htm", "css", "scss", "c", "h", "cpp", "hpp", "java", "kt", "go", "sh", "ps1", "bat",
];

pub fn is_text(path: &str) -> bool {
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    TEXTS.contains(&ext.as_str()) || matches!(ext.as_str(), "sql" | "lua" | "dart" | "gitignore" | "env" | "editorconfig" | "lock")
}

/// A network path, or a file that is only a placeholder of a cloud one (OneDrive and the like: opening it downloads it).
fn is_far(path: &str) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_OFFLINE, _RECALL_ON_OPEN, _RECALL_ON_DATA_ACCESS
    const CLOUD: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
    path.starts_with("\\\\") || std::fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & CLOUD != 0)
}

fn text_of(path: &str) -> Option<Vec<String>> {
    if !is_text(path) {
        return None;
    }
    use std::io::Read;
    let mut buf = vec![0u8; TEXT_BYTES];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut buf)).ok()?;
    Some(text_lines(&buf[..n]))
}

/// The first lines of `bytes` as text: UTF-8 (a BOM skipped) or UTF-16 LE with its BOM; tabs as four spaces; a cut character at
/// the end of the read is dropped, not shown as garbage.
pub fn text_lines(bytes: &[u8]) -> Vec<String> {
    let s = if bytes.starts_with(&[0xFF, 0xFE]) {
        let u: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    } else {
        let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        match std::str::from_utf8(b) {
            Ok(s) => s.to_string(),
            Err(e) if e.error_len().is_none() => String::from_utf8_lossy(&b[..e.valid_up_to()]).into_owned(),
            Err(_) => String::from_utf8_lossy(b).into_owned(),
        }
    };
    s.lines().take(TEXT_LINES).map(|l| l.replace('\t', "    ").trim_end().to_string()).collect()
}

fn details(e: &Entry, far: bool) -> Vec<(String, String)> {
    let today = to_local(now_ticks()) / TICKS_PER_DAY;
    let mut v = vec![("Tipo".to_string(), kind_label(e))];
    if e.dir && !far {
        let n = std::fs::read_dir(&e.path).map(|d| d.take(COUNT_CAP).count()).unwrap_or(0);
        v.push(("Itens".into(), if n >= COUNT_CAP { format!("mais de {COUNT_CAP}") } else { n.to_string() }));
    } else if !e.dir {
        v.push(("Tamanho".into(), fmt_size(e.size)));
    }
    v.push(("Modificado".into(), fmt_date(to_local(e.modified), today)));
    if let Ok(m) = std::fs::metadata(&e.path) {
        use std::os::windows::fs::MetadataExt;
        let c = m.creation_time();
        if c != 0 {
            v.push(("Criado".into(), fmt_date(to_local(c), today)));
        }
    }
    if !e.dir && !far {
        v.extend(shell_props(&e.path));
    }
    v
}

/// What the shell knows about a file, for the kinds that have it (empty values are left out).
const PROPS: [(&str, &str); 8] = [
    ("Dimensões", "System.Image.Dimensions"),
    ("Duração", "System.Media.Duration"),
    ("Artista", "System.Music.Artist"),
    ("Álbum", "System.Music.AlbumTitle"),
    ("Páginas", "System.Document.PageCount"),
    ("Autor", "System.Author"),
    ("Câmera", "System.Photo.CameraModel"),
    ("Versão", "System.FileVersion"),
];

fn shell_props(path: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem2>(&HSTRING::from(path), None) else { return out };
        let Ok(store) = item.GetPropertyStore::<IPropertyStore>(GPS_BESTEFFORT) else { return out };
        for (label, name) in PROPS {
            let mut key = PROPERTYKEY::default();
            if PSGetPropertyKeyFromName(&HSTRING::from(name), &mut key).is_err() {
                continue;
            }
            let Ok(val) = store.GetValue(&key) else { continue };
            let Ok(s) = PSFormatForDisplayAlloc(&key, &val, PDFF_DEFAULT) else { continue };
            let text = s.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(s.0 as *const _));
            let text = text.trim().trim_matches('\u{200e}').trim_matches('\u{200f}').to_string();
            if !text.is_empty() {
                out.push((label.to_string(), text));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_paths_are_not_read_on_the_window_thread() {
        assert!(is_far(r"\\servidor\pasta\a.txt"));
        assert!(!is_far(env!("CARGO_MANIFEST_DIR")), "a local folder is read");
    }

    #[test]
    fn text_reads_utf8_utf16_and_a_cut_tail() {
        assert_eq!(text_lines(b"a\r\nb\tc\n"), ["a", "b    c"]);
        assert_eq!(text_lines(&[0xEF, 0xBB, 0xBF, b'o', b'i']), ["oi"], "the BOM is not text");
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("olá".encode_utf16().flat_map(|c| c.to_le_bytes())).collect();
        assert_eq!(text_lines(&utf16), ["olá"]);
        let mut cut = "maçã".as_bytes().to_vec();
        cut.pop(); // the read stopped inside the last character
        assert_eq!(text_lines(&cut), ["maç"]);
        let many = "x\n".repeat(500);
        assert_eq!(text_lines(many.as_bytes()).len(), TEXT_LINES);
    }

    #[test]
    fn text_kinds() {
        assert!(is_text(r"C:\a\main.RS"));
        assert!(is_text("notas.md"));
        assert!(!is_text("foto.jpg"));
        assert!(!is_text("sem-extensao"));
    }
}
