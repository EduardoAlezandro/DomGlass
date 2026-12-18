//! The file manager ("Arquivos"): one glass window in the style of the search, with the places on the left (favourites, drives,
//! recent items), back/forward, a clickable path, a filter for the folder and the folder itself as a list (name, date, size,
//! type; sorted by the header) or as a grid of big icons with real thumbnails. Space opens Quick Look; F2 renames in place;
//! Delete sends to the Recycle Bin; Ctrl+C/X/V copy, cut and paste files through the clipboard like the Windows Explorer does.
//! A normal window (Alt+Tab, not topmost), created once and only hidden and shown.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rf_glass::GlassOptions;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetDoubleClickTime, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, w};

use crate::anim::{self, Clock, Spring};
use crate::icons::Px;
use crate::lucide::Icon;
use crate::search::{self, Kind};
use crate::ui::{self, Align, Argb, Canvas, Panel, R, Style, TextBox, Weight, Win, white};

const RADIUS: f32 = 26.0;
/// The same smoky glass as the search.
const SMOKE: Argb = 0x8C1E_1818;
const SIDE_W: f32 = 212.0;
const TOP_H: f32 = 62.0;
const HEAD_H: f32 = 30.0;
const FOOT_H: f32 = 32.0;
const ROW: f32 = 32.0;
const SIDE_ROW: f32 = 30.0;
const DRIVE_ROW: f32 = 42.0;
const SIDE_HEAD: f32 = 28.0;
const CELL_W: f32 = 118.0;
const CELL_H: f32 = 124.0;
const THUMB: f32 = 80.0;
const MIN_W: f32 = 640.0;
const MIN_H: f32 = 400.0;
const DEFAULT_W: f64 = 980.0;
const DEFAULT_H: f64 = 620.0;
/// The window's size is kept per monitor with the search's, under this prefix.
const LAYOUT_KEY: &str = "explorer@";

const T_CARET: usize = 1;
const T_STATUS: usize = 2;
/// Frame clock id of the content animations (pill, folder slide, hover, Quick Look, scroll); the pop transition is id 1.
const ANIM: u8 = 2;
/// Posted by the thumbnail worker when a thumbnail is ready.
const WM_THUMB: u32 = WM_APP + 0x2F8;
const WM_MOUSELEAVE: u32 = 0x02A3;
const THUMB_PX: u32 = 256;

const TITLE: Style = Style::new(13.5, Weight::Normal, Align::Left);
const SMALL: Style = Style::new(12.5, Weight::Normal, Align::Left);
const LABEL: Style = Style::new(12.0, Weight::Semi, Align::Left);
const FIELD: Style = Style::new(13.5, Weight::Normal, Align::Left);
const CRUMB: Style = Style::new(14.0, Weight::Semi, Align::Left);

// ------------------------------------------------------------------ pure: entries, sorting, filter

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    /// What is shown (a shortcut's name without `.lnk`).
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub size: u64,
    /// Last write, FILETIME ticks (UTC).
    pub modified: u64,
}

impl Entry {
    fn ext(&self) -> String {
        if self.dir {
            return String::new();
        }
        Path::new(&self.path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Date,
    Size,
    Kind,
}

/// Names the way the Windows Explorer orders them: case and accents do not count, digit runs compare as numbers ("2" < "10").
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (a, b) = (fold(a), fold(b));
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(&c) = it.peek().filter(|c| c.is_ascii_digit()) {
                        s.push(c);
                        it.next();
                    }
                    s
                };
                let (m, n) = (take(&mut x), take(&mut y));
                let (mt, nt) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
                let o = mt.len().cmp(&nt.len()).then_with(|| mt.cmp(nt)).then_with(|| m.len().cmp(&n.len()));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(&d);
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Lower case without the accents of Portuguese (and the other Latin ones), for comparing and filtering.
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

/// What the "Tipo" column says.
pub fn kind_label(e: &Entry) -> String {
    if e.dir {
        return "Pasta".into();
    }
    let ext = e.ext();
    match (ext.as_str(), search::kind_of(&e.path, false)) {
        ("", _) => "Arquivo".into(),
        ("lnk", _) => "Atalho".into(),
        ("exe", _) => "Aplicativo".into(),
        (x, Kind::Image) => format!("Imagem {}", x.to_uppercase()),
        (x, Kind::Document) => format!("Documento {}", x.to_uppercase()),
        (x, _) => format!("Arquivo {}", x.to_uppercase()),
    }
}

/// Folders first, then by `key` (ties by name), `asc` or not; folders keep the same order rule among themselves.
pub fn sort_entries(v: &mut [Entry], key: SortKey, asc: bool) {
    v.sort_by(|a, b| {
        let o = match key {
            SortKey::Name => Ordering::Equal,
            SortKey::Date => a.modified.cmp(&b.modified),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Kind => kind_label(a).cmp(&kind_label(b)),
        }
        .then_with(|| natural_cmp(&a.name, &b.name));
        b.dir.cmp(&a.dir).then(if asc { o } else { o.reverse() })
    });
}

/// The entries the folder's filter keeps (positions in `v`): every word of `q` is somewhere in the name.
pub fn filter_view(v: &[Entry], q: &str) -> Vec<usize> {
    let words: Vec<String> = fold(q).split_whitespace().map(str::to_string).collect();
    (0..v.len()).filter(|&i| {
        let n = fold(&v[i].name);
        words.iter().all(|w| n.contains(w.as_str()))
    })
    .collect()
}

// ------------------------------------------------------------------ pure: paths

/// The path cut into its clickable pieces: (label, full path), the root first. `C:\Users\x` = `C:`, `Users`, `x`; a UNC path's
/// root is `\\server\share`.
pub fn crumbs(path: &str) -> Vec<(String, String)> {
    let p = path.replace('/', "\\");
    let mut out = Vec::new();
    let (mut full, rest): (String, &str) = if let Some(unc) = p.strip_prefix("\\\\") {
        let mut it = unc.splitn(3, '\\');
        let (server, share, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
        let root = if share.is_empty() { format!("\\\\{server}") } else { format!("\\\\{server}\\{share}") };
        out.push((root.clone(), format!("{root}\\")));
        (root, rest)
    } else if p.len() >= 2 && p.as_bytes()[1] == b':' {
        let d = p[..2].to_uppercase();
        out.push((d.clone(), format!("{d}\\")));
        (d, &p[2..])
    } else {
        (String::new(), p.as_str())
    };
    for seg in rest.split('\\').filter(|s| !s.is_empty()) {
        full = if full.is_empty() { seg.to_string() } else { format!("{full}\\{seg}") };
        out.push((seg.to_string(), full.clone()));
    }
    out
}

/// The folder above, None at a root.
pub fn parent_of(path: &str) -> Option<String> {
    let c = crumbs(path);
    (c.len() >= 2).then(|| c[c.len() - 2].1.clone())
}

/// `c:/a/b\` = `C:\a\b`; a root keeps its backslash.
pub fn normalize(path: &str) -> String {
    crumbs(path).last().map(|c| c.1.clone()).unwrap_or_else(|| path.to_string())
}

/// A name that is not taken: `base`, then `base (2)`, `base (3)`...
pub fn unique_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|n| format!("{base} ({n})")).find(|n| !taken(n)).unwrap_or_default()
}

/// Why a new name cannot be used (None = fine).
pub fn bad_name(name: &str) -> Option<&'static str> {
    let t = name.trim();
    if t.is_empty() {
        Some("O nome não pode ficar vazio")
    } else if t.chars().any(|c| "\\/:*?\"<>|".contains(c) || c.is_control()) {
        Some("Um nome não pode ter \\ / : * ? \" < > |")
    } else if t == "." || t == ".." || t.ends_with('.') {
        Some("O nome não pode terminar com ponto")
    } else {
        None
    }
}

// ------------------------------------------------------------------ pure: formatting

/// Sizes the pt-BR way: "512 bytes", "1,5 KB", "12,3 MB", "150 GB".
pub fn fmt_size(n: u64) -> String {
    if n < 1024 {
        return if n == 1 { "1 byte".into() } else { format!("{n} bytes") };
    }
    let units = ["KB", "MB", "GB", "TB", "PB"];
    let mut v = n as f64 / 1024.0;
    let mut u = 0;
    // 1023,9 KB shows as 1 MB, never as "1024 KB"
    while v.round() >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let s = if v >= 100.0 { format!("{}", v.round() as u64) } else { format!("{:.1}", (v * 10.0).round() / 10.0) };
    format!("{} {}", s.trim_end_matches(".0").replace('.', ","), units[u])
}

const TICKS_PER_DAY: u64 = 864_000_000_000;

/// (year, month, day, hour, minute) of FILETIME ticks.
fn civil(ticks: u64) -> (i64, u32, u32, u32, u32) {
    let secs = ticks / 10_000_000;
    let (days, rem) = ((secs / 86_400) as i64 - 134_774, secs % 86_400); // days since 1970-01-01
    // Howard Hinnant's civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32)
}

/// A local time (FILETIME ticks) the pt-BR way, "Hoje, 14:05", "Ontem, 09:30" or "04/03/2025 08:07"; `today` is the local day
/// number (ticks / one day).
pub fn fmt_date(local: u64, today: u64) -> String {
    if local == 0 {
        return String::new();
    }
    let (y, m, d, h, mi) = civil(local);
    match today.checked_sub(local / TICKS_PER_DAY) {
        Some(0) => format!("Hoje, {h:02}:{mi:02}"),
        Some(1) => format!("Ontem, {h:02}:{mi:02}"),
        _ => format!("{d:02}/{m:02}/{y} {h:02}:{mi:02}"),
    }
}

fn to_local(utc: u64) -> u64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    let ft = FILETIME { dwLowDateTime: utc as u32, dwHighDateTime: (utc >> 32) as u32 };
    let mut l = FILETIME::default();
    if unsafe { FileTimeToLocalFileTime(&ft, &mut l) }.is_err() {
        return utc;
    }
    ((l.dwHighDateTime as u64) << 32) | l.dwLowDateTime as u64
}

fn now_ticks() -> u64 {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    (unix + 11_644_473_600) * 10_000_000
}

// ------------------------------------------------------------------ pure: selection and history

/// The selected rows (positions in the shown list), the anchor of Shift and the row the keyboard is on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sel {
    pub set: BTreeSet<usize>,
    pub anchor: Option<usize>,
    pub cur: Option<usize>,
}

impl Sel {
    fn range(&mut self, to: usize) {
        let a = self.anchor.unwrap_or(to);
        self.set = (a.min(to)..=a.max(to)).collect();
        self.anchor = Some(a);
        self.cur = Some(to);
    }
    /// A click: alone selects one, Ctrl toggles one, Shift selects from the anchor.
    pub fn click(&mut self, i: usize, ctrl: bool, shift: bool) {
        if shift {
            self.range(i);
        } else if ctrl {
            if !self.set.remove(&i) {
                self.set.insert(i);
            }
            self.anchor = Some(i);
            self.cur = Some(i);
        } else {
            self.only(i);
        }
    }
    /// The keyboard moved to `i`: alone it selects only that one, with Shift it extends from the anchor.
    pub fn move_to(&mut self, i: usize, shift: bool) {
        if shift { self.range(i) } else { self.only(i) }
    }
    pub fn only(&mut self, i: usize) {
        self.set = BTreeSet::from([i]);
        self.anchor = Some(i);
        self.cur = Some(i);
    }
    pub fn all(&mut self, n: usize) {
        self.set = (0..n).collect();
        self.anchor = (n > 0).then_some(0);
        self.cur = n.checked_sub(1);
    }
    pub fn clear(&mut self) {
        *self = Sel::default();
    }
}

/// Where the keyboard goes from `cur` in a list of `n` (a grid of `cols` columns): Up/Down are one row, Left/Right one item.
pub fn key_target(cur: Option<usize>, n: usize, delta: i32) -> Option<usize> {
    if n == 0 {
        return None;
    }
    let Some(c) = cur else { return Some(if delta < 0 { n - 1 } else { 0 }) };
    Some((c as i64 + delta as i64).clamp(0, n as i64 - 1) as usize)
}

/// Back and forward (Alt+Left / Alt+Right).
#[derive(Clone, Debug, Default)]
pub struct Nav {
    pub back: Vec<String>,
    pub fwd: Vec<String>,
}

impl Nav {
    /// Went from `from` to somewhere new: back returns to it, forward is gone.
    pub fn went(&mut self, from: &str) {
        if !from.is_empty() && self.back.last().is_none_or(|b| b != from) {
            self.back.push(from.to_string());
        }
        self.fwd.clear();
    }
    /// Went back from `cur` (the caller already showed `back.last()`).
    pub fn went_back(&mut self, cur: &str) {
        if self.back.pop().is_some() {
            self.fwd.push(cur.to_string());
        }
    }
    pub fn went_forward(&mut self, cur: &str) {
        if self.fwd.pop().is_some() {
            self.back.push(cur.to_string());
        }
    }
}

// ------------------------------------------------------------------ pure: layout

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    List,
    Grid,
}

#[derive(Clone, Copy, Debug)]
pub struct Geo {
    pub side: R,
    pub back: R,
    pub fwd: R,
    pub path: R,
    pub field: R,
    pub list_btn: R,
    pub grid_btn: R,
    pub close: R,
    /// the column titles (list mode)
    pub head: R,
    pub body: R,
    pub foot_line: f32,
}

pub fn geo(w: f32, h: f32, mode: Mode) -> Geo {
    let x0 = SIDE_W;
    let close = R::new(w - 16.0 - 30.0, 16.0, 30.0, 30.0);
    let grid_btn = R::new(close.x - 14.0 - 30.0, 16.0, 30.0, 30.0);
    let list_btn = R::new(grid_btn.x - 32.0, 16.0, 30.0, 30.0);
    let fw = ((w - x0) * 0.3).clamp(140.0, 240.0);
    let field = R::new(list_btn.x - 12.0 - fw, 15.0, fw, 32.0);
    let back = R::new(x0 + 14.0, 16.0, 30.0, 30.0);
    let fwd = R::new(back.right() + 2.0, 16.0, 30.0, 30.0);
    let path = R::new(fwd.right() + 10.0, 15.0, (field.x - 12.0 - fwd.right() - 10.0).max(0.0), 32.0);
    let foot_line = h - FOOT_H;
    let head = R::new(x0 + 8.0, TOP_H, (w - x0 - 16.0).max(0.0), if mode == Mode::List { HEAD_H } else { 0.0 });
    let top = head.bottom() + if mode == Mode::List { 0.0 } else { 6.0 };
    Geo { side: R::new(0.0, 0.0, x0, h), back, fwd, path, field, list_btn, grid_btn, close, head, body: R::new(x0 + 8.0, top, (w - x0 - 16.0).max(0.0), (foot_line - top - 4.0).max(0.0)), foot_line }
}

/// The list's columns in a body `w` wide: (key, x from the body's left, width). Narrow windows drop the type, then the date.
pub fn columns(w: f32) -> Vec<(SortKey, f32, f32)> {
    let (date, size, kind) = (150.0, 92.0, 140.0);
    let mut extra: Vec<(SortKey, f32)> = vec![(SortKey::Date, date), (SortKey::Size, size), (SortKey::Kind, kind)];
    while !extra.is_empty() && w - extra.iter().map(|e| e.1).sum::<f32>() < 220.0 {
        let drop = if extra.iter().any(|e| e.0 == SortKey::Kind) { SortKey::Kind } else { SortKey::Date };
        extra.retain(|e| e.0 != drop);
        if drop == SortKey::Date && extra.iter().all(|e| e.0 != SortKey::Kind) && w - extra.iter().map(|e| e.1).sum::<f32>() < 220.0 {
            extra.clear();
        }
    }
    let name_w = w - extra.iter().map(|e| e.1).sum::<f32>();
    let mut out = vec![(SortKey::Name, 0.0, name_w)];
    let mut x = name_w;
    for (k, cw) in extra {
        out.push((k, x, cw));
        x += cw;
    }
    out
}

pub fn grid_cols(w: f32) -> usize {
    ((w / CELL_W) as usize).max(1)
}

/// Top-left of item `i` in the content (DIP, before scrolling).
pub fn item_pos(mode: Mode, i: usize, body_w: f32) -> (f32, f32) {
    match mode {
        Mode::List => (0.0, i as f32 * ROW),
        Mode::Grid => {
            let cols = grid_cols(body_w);
            let gap = (body_w - cols as f32 * CELL_W) / 2.0;
            (gap + (i % cols) as f32 * CELL_W, (i / cols) as f32 * CELL_H)
        }
    }
}

pub fn item_size(mode: Mode, body_w: f32) -> (f32, f32) {
    match mode {
        Mode::List => (body_w, ROW),
        Mode::Grid => (CELL_W, CELL_H),
    }
}

pub fn content_h(mode: Mode, n: usize, body_w: f32) -> f32 {
    match mode {
        Mode::List => n as f32 * ROW,
        Mode::Grid => n.div_ceil(grid_cols(body_w)) as f32 * CELL_H,
    }
}

/// The item under content point (x, y), if any.
pub fn item_at(mode: Mode, n: usize, body_w: f32, x: f32, y: f32) -> Option<usize> {
    if y < 0.0 || x < 0.0 {
        return None;
    }
    let i = match mode {
        Mode::List => (y / ROW) as usize,
        Mode::Grid => {
            let cols = grid_cols(body_w);
            let gap = (body_w - cols as f32 * CELL_W) / 2.0;
            let col = ((x - gap) / CELL_W).floor();
            if col < 0.0 || col as usize >= cols {
                return None;
            }
            (y / CELL_H) as usize * cols + col as usize
        }
    };
    (i < n).then_some(i)
}

// ------------------------------------------------------------------ places

#[derive(Clone, Debug)]
enum Side {
    Head(&'static str),
    Place { label: String, path: String, icon: Icon, sub: Option<String> },
}

fn side_h(s: &Side) -> f32 {
    match s {
        Side::Head(_) => SIDE_HEAD,
        Side::Place { sub: Some(_), .. } => DRIVE_ROW,
        Side::Place { .. } => SIDE_ROW,
    }
}

fn known(id: &windows::core::GUID) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::SHGetKnownFolderPath;
    unsafe {
        let p = SHGetKnownFolderPath(id, Default::default(), None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| Path::new(s).is_dir())
    }
}

fn recent_dir() -> Option<String> {
    known(&windows::Win32::UI::Shell::FOLDERID_Recent)
}

fn places() -> Vec<Side> {
    use windows::Win32::UI::Shell::*;
    let mut v = vec![Side::Head("Favoritos")];
    let favs: [(&windows::core::GUID, &str, Icon); 8] = [
        (&FOLDERID_Recent, "Recentes", Icon::Clock),
        (&FOLDERID_Profile, "", Icon::House),
        (&FOLDERID_Desktop, "Área de Trabalho", Icon::Monitor),
        (&FOLDERID_Downloads, "Downloads", Icon::Download),
        (&FOLDERID_Documents, "Documentos", Icon::FileText),
        (&FOLDERID_Pictures, "Imagens", Icon::Image),
        (&FOLDERID_Music, "Músicas", Icon::Music),
        (&FOLDERID_Videos, "Vídeos", Icon::Video),
    ];
    for (id, label, icon) in favs {
        if let Some(path) = known(id) {
            let label = if label.is_empty() { Path::new(&path).file_name().map_or("Pasta pessoal".into(), |n| n.to_string_lossy().into_owned()) } else { label.into() };
            v.push(Side::Place { label, path, icon, sub: None });
        }
    }
    v.push(Side::Head("Discos"));
    v.extend(drives());
    v
}

/// The drive letters with their names and free space (C#: none; the Finder's "Locations").
fn drives() -> Vec<Side> {
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    let mask = unsafe { GetLogicalDrives() };
    let mut v = Vec::new();
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i) as char);
        let h = HSTRING::from(root.as_str());
        let kind = unsafe { GetDriveTypeW(&h) };
        let letter = &root[..2];
        // 2 removable, 3 fixed, 4 network, 5 CD/DVD, 6 RAM disk
        let fallback = match kind {
            2 => "Unidade removível",
            3 | 6 => "Disco Local",
            4 => "Unidade de rede",
            5 => "Unidade de DVD",
            _ => continue,
        };
        let mut name = [0u16; 261];
        // a network drive may hang while it reconnects: no questions to it
        let mounted = kind == 4 || unsafe { GetVolumeInformationW(&h, Some(&mut name), None, None, None, None) }.is_ok();
        if !mounted {
            continue; // an empty card reader or DVD drive
        }
        let label = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(0)]);
        let label = format!("{} ({letter})", if label.trim().is_empty() { fallback } else { label.trim() });
        let (mut free, mut total) = (0u64, 0u64);
        let sub = (kind != 4 && unsafe { GetDiskFreeSpaceExW(&h, Some(&mut free), Some(&mut total), None) }.is_ok()).then(|| format!("{} livres de {}", fmt_size(free), fmt_size(total)));
        v.push(Side::Place { label, path: root, icon: Icon::HardDrive, sub: Some(sub.unwrap_or_default()) });
    }
    v
}

// ------------------------------------------------------------------ the file system

const OWN_ICON: [&str; 8] = ["exe", "lnk", "ico", "url", "msc", "cpl", "appref-ms", "scr"];

fn list_dir(dir: &str) -> std::io::Result<Vec<Entry>> {
    use std::os::windows::fs::MetadataExt;
    let mut v = Vec::new();
    for d in std::fs::read_dir(dir)? {
        let Ok(d) = d else { continue };
        let Ok(m) = d.metadata() else { continue };
        if m.file_attributes() & 0x6 != 0 {
            continue; // hidden or system, as the Explorer shows by default
        }
        let path = d.path().to_string_lossy().into_owned();
        let mut name = d.file_name().to_string_lossy().into_owned();
        let dir = m.is_dir();
        if !dir && name.to_lowercase().ends_with(".lnk") {
            name.truncate(name.len() - 4);
        }
        v.push(Entry { name, path, dir, size: if dir { 0 } else { m.len() }, modified: m.last_write_time() });
    }
    Ok(v)
}

/// Where a shortcut points (IShellLink), for a shortcut to a folder to open here.
fn lnk_target(path: &str) -> Option<String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(path), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let s = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]);
        (!s.is_empty()).then_some(s)
    }
}

/// SHFileOperation, the shell's own copy/move/delete with its progress, conflict and confirmation dialogs. Ok(true) = done,
/// Ok(false) = the user cancelled, Err = the shell's error code.
fn shell_op(hwnd: HWND, func: u32, from: &[String], to: Option<&str>, flags: u16) -> Result<bool, i32> {
    use windows::Win32::UI::Shell::{SHFILEOPSTRUCTW, SHFileOperationW};
    // double-null-terminated lists
    let from_w: Vec<u16> = from.iter().flat_map(|p| p.encode_utf16().chain(std::iter::once(0))).chain(std::iter::once(0)).collect();
    let to_w: Option<Vec<u16>> = to.map(|t| t.encode_utf16().chain([0, 0]).collect());
    let mut op = SHFILEOPSTRUCTW {
        hwnd,
        wFunc: func,
        pFrom: PCWSTR(from_w.as_ptr()),
        pTo: to_w.as_ref().map_or(PCWSTR::null(), |t| PCWSTR(t.as_ptr())),
        fFlags: flags,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 {
        return Err(r);
    }
    Ok(!op.fAnyOperationsAborted.as_bool())
}

const FO_MOVE: u32 = 1;
const FO_COPY: u32 = 2;
const FO_DELETE: u32 = 3;
const FOF_RENAMEONCOLLISION: u16 = 0x8;
const FOF_ALLOWUNDO: u16 = 0x40;
const FOF_WANTNUKEWARNING: u16 = 0x4000;

const CF_HDROP: u32 = 15;
const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;

fn drop_effect_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

/// Files on the clipboard the way the Explorer puts them (CF_HDROP + "Preferred DropEffect": copy or move).
fn set_clipboard_files(hwnd: HWND, paths: &[String], cut: bool) -> bool {
    // DROPFILES: pFiles = 20 (the list follows the header), pt, fNC, fWide = 1; then the double-null-terminated list
    let list: Vec<u16> = paths.iter().flat_map(|p| p.encode_utf16().chain(std::iter::once(0))).chain(std::iter::once(0)).collect();
    let mut bytes: Vec<u8> = Vec::with_capacity(20 + list.len() * 2);
    for v in [20u32, 0, 0, 0, 1] {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes.extend(list.iter().flat_map(|c| c.to_le_bytes()));
    let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = put(CF_HDROP, &bytes) && put(drop_effect_format(), &effect.to_le_bytes());
        let _ = CloseClipboard();
        ok
    }
}

/// One clipboard format from `data` (the clipboard is open).
unsafe fn put(format: u32, data: &[u8]) -> bool {
    unsafe {
        let Ok(h) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, data.len()) else { return false };
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(h);
        SetClipboardData(format, Some(HANDLE(h.0))).is_ok()
    }
}

/// The files on the clipboard and whether they were cut.
fn clipboard_files(hwnd: HWND) -> Option<(Vec<String>, bool)> {
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let files: Vec<String> = GetClipboardData(CF_HDROP)
            .ok()
            .map(|h| {
                let d = HDROP(h.0);
                (0..DragQueryFileW(d, u32::MAX, None))
                    .map(|i| {
                        let n = DragQueryFileW(d, i, None) as usize;
                        let mut b = vec![0u16; n + 1];
                        DragQueryFileW(d, i, Some(&mut b));
                        String::from_utf16_lossy(&b[..n])
                    })
                    .collect()
            })
            .unwrap_or_default();
        let cut = GetClipboardData(drop_effect_format()).ok().is_some_and(|h| {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u32;
            let v = if p.is_null() { 0 } else { p.read_unaligned() };
            let _ = GlobalUnlock(g);
            v & DROPEFFECT_MOVE != 0
        });
        let _ = CloseClipboard();
        (!files.is_empty()).then_some((files, cut))
    }
}

// ------------------------------------------------------------------ thumbnails (a worker thread)

/// Bumped on every folder change: the worker skips what was asked for an older folder.
static GEN: AtomicU64 = AtomicU64::new(0);
static READY: Mutex<Option<HashMap<String, Option<Arc<Px>>>>> = Mutex::new(None);
static WORKER: OnceLock<Mutex<Sender<(String, u64, isize)>>> = OnceLock::new();

fn ready() -> std::sync::MutexGuard<'static, Option<HashMap<String, Option<Arc<Px>>>>> {
    READY.lock().unwrap_or_else(|p| p.into_inner())
}

fn ask_thumb(path: &str, hwnd: HWND) {
    let tx = WORKER.get_or_init(|| {
        let (tx, rx) = channel::<(String, u64, isize)>();
        let _ = std::thread::Builder::new().name("DomGlass.Thumbs".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            }
            while let Ok((path, generation, hwnd)) = rx.recv() {
                if generation != GEN.load(AtomicOrdering::Relaxed) {
                    continue;
                }
                let px = crate::icons::thumbnail(&path, THUMB_PX).map(Arc::new);
                ready().get_or_insert_with(HashMap::new).insert(path, px);
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_THUMB, WPARAM(0), LPARAM(0));
                }
            }
        });
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap_or_else(|p| p.into_inner()).send((path.to_string(), GEN.load(AtomicOrdering::Relaxed), hwnd.0 as isize));
}

fn new_folder_generation() {
    GEN.fetch_add(1, AtomicOrdering::Relaxed);
    *ready() = None;
}

// ------------------------------------------------------------------ the window

#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    Go,
    Back,
    Forward,
    Up,
    Reload,
}

/// Everything but the window, so the drawing (a closure on the window) can borrow it whole.
struct View {
    hwnd: HWND,
    cur: String,
    all: Vec<Entry>,
    /// positions in `all` of what the filter shows, in order
    view: Vec<usize>,
    sel: Sel,
    nav: Nav,
    mode: Mode,
    sort: (SortKey, bool),
    tb: TextBox,
    typing: bool,
    /// F2: the entry (position in `all`) and its new name
    rename: Option<(usize, TextBox)>,
    caret_on: bool,
    high: Option<u16>,
    status: Option<String>,
    free: String,
    places: Vec<Side>,
    place_rects: Vec<(R, String)>,
    crumb_rects: Vec<(R, String)>,
    col_rects: Vec<(R, SortKey)>,
    geo: Geo,
    icons: HashMap<(String, u32), Option<ID2D1Bitmap1>>,
    thumbs: HashMap<String, Option<ID2D1Bitmap1>>,
    asked: std::collections::HashSet<String>,
    /// representative file per extension for the type icons (one shell icon per type, not per file)
    reps: HashMap<String, String>,
    scroll: f32,
    target: f32,
    hover: Option<usize>,
    hover_a: Spring,
    fading: Option<usize>,
    fade_a: Spring,
    pill_y: Spring,
    pill_h: Spring,
    pill_a: Spring,
    /// -1..1: the folder's content slides in from that side while it fades in
    slide: Spring,
    ql: Spring,
    ql_on: bool,
    ql_img: Option<(String, Option<(ID2D1Bitmap1, f32, f32)>)>,
    clock: Clock,
    last_click: (Instant, Option<usize>),
    visible: bool,
}

pub struct Explorer {
    win: Win,
    v: View,
}

thread_local! {
    static INSTANCE: RefCell<Option<Rc<RefCell<Explorer>>>> = const { RefCell::new(None) };
}

fn instance() -> Option<Rc<RefCell<Explorer>>> {
    INSTANCE.with_borrow_mut(|i| {
        if i.is_none() {
            match Explorer::create() {
                Ok(e) => *i = Some(e),
                Err(e) => log::error!("explorer: {e}"),
            }
        }
        i.clone()
    })
}

/// `--open explorer` and the dock's menu: shows the window (in the user's folder the first time), or hides it when it is in front.
pub fn toggle() {
    if let Some(rc) = instance()
        && let Ok(mut e) = rc.try_borrow_mut()
    {
        #[cfg(debug_assertions)]
        if demo(&mut e) {
            return;
        }
        if e.v.visible && unsafe { GetForegroundWindow() } == e.v.hwnd {
            e.hide();
        } else {
            let start = if e.v.cur.is_empty() { known(&windows::Win32::UI::Shell::FOLDERID_Profile).unwrap_or_else(|| "C:\\".into()) } else { e.v.cur.clone() };
            e.show_at(&start, None);
        }
    }
}

/// Screenshots without touching the mouse or the keyboard (debug builds only): the test instance is started with
/// `DOMGLASS_EXPLORER_DEMO=<folder>|<step>` and `--open explorer` shows that state. Steps: `grid`, `ql` (Quick Look on the first
/// picture), `slide` (the transition into the first subfolder, held at its middle), `menu` (the context menu of the first item).
#[cfg(debug_assertions)]
fn demo(e: &mut Explorer) -> bool {
    let Ok(d) = std::env::var("DOMGLASS_EXPLORER_DEMO") else { return false };
    let (dir, step) = d.split_once('|').unwrap_or((d.as_str(), ""));
    e.show_at(dir, None);
    match step {
        "grid" => e.set_mode(Mode::Grid),
        "ql" => {
            let v = &mut e.v;
            if let Some(p) = v.view.iter().position(|&i| search::kind_of(&v.all[i].path, v.all[i].dir) == Kind::Image) {
                v.sel.only(p);
                e.toggle_ql();
            }
        }
        "slide" => {
            if let Some(d) = e.v.all.iter().find(|x| x.dir).map(|x| x.path.clone()) {
                e.go(&d, How::Go);
                e.v.slide.snap(0.45);
                e.v.slide.to(0.45);
            }
        }
        "menu" => {
            e.v.sel.only(0);
            e.paint();
            // inside the window, never where the pointer is (another monitor, maybe)
            let mut r = windows::Win32::Foundation::RECT::default();
            unsafe {
                let _ = GetWindowRect(e.v.hwnd, &mut r);
            }
            e.context_menu(true, (r.left + (r.right - r.left) / 2, r.top + (r.bottom - r.top) / 3));
        }
        _ => {}
    }
    e.paint();
    true
}

/// Opens the window in `path` with `select` (a name in it) selected; the search's "Abrir local".
pub fn open_at(path: &str, select: Option<&str>) {
    if let Some(rc) = instance()
        && let Ok(mut e) = rc.try_borrow_mut()
    {
        e.show_at(path, select);
    }
}

pub fn close_all() {
    INSTANCE.with_borrow_mut(|i| {
        if let Some(rc) = i.take()
            && let Ok(e) = rc.try_borrow()
        {
            crate::pop::cut(e.v.hwnd);
            rf_glass::detach(e.v.hwnd.0 as isize);
            ui::unregister_panel(e.v.hwnd);
            unsafe {
                let _ = DestroyWindow(e.v.hwnd);
            }
        }
    });
}

fn glass(scale: f32) -> GlassOptions {
    GlassOptions { radius_px: Some(RADIUS * scale), cut_corners: true, ..GlassOptions::window(true) }
}

impl Explorer {
    fn create() -> windows::core::Result<Rc<RefCell<Explorer>>> {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                ui::POPUP_CLASS,
                w!("Arquivos"),
                WS_POPUP | WS_MINIMIZEBOX,
                0,
                0,
                980,
                620,
                None,
                None,
                Some(windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        let win = Win::new(hwnd, 1.0)?;
        let v = View {
            hwnd,
            cur: String::new(),
            all: Vec::new(),
            view: Vec::new(),
            sel: Sel::default(),
            nav: Nav::default(),
            mode: Mode::List,
            sort: (SortKey::Name, true),
            tb: TextBox::default(),
            typing: false,
            rename: None,
            caret_on: true,
            high: None,
            status: None,
            free: String::new(),
            places: Vec::new(),
            place_rects: Vec::new(),
            crumb_rects: Vec::new(),
            col_rects: Vec::new(),
            geo: geo(980.0, 620.0, Mode::List),
            icons: HashMap::new(),
            thumbs: HashMap::new(),
            asked: Default::default(),
            reps: HashMap::new(),
            scroll: 0.0,
            target: 0.0,
            hover: None,
            hover_a: Spring::new(0.0, anim::SNAPPY),
            fading: None,
            fade_a: Spring::new(0.0, anim::SNAPPY),
            pill_y: Spring::new(0.0, anim::SNAPPY),
            pill_h: Spring::new(SIDE_ROW, anim::SNAPPY),
            pill_a: Spring::new(0.0, anim::SNAPPY),
            slide: Spring::new(0.0, anim::SNAPPY),
            ql: Spring::new(0.0, anim::SNAPPY),
            ql_on: false,
            ql_img: None,
            clock: Clock::new(),
            last_click: (Instant::now(), None),
            visible: false,
        };
        let rc = Rc::new(RefCell::new(Explorer { win, v }));
        ui::register_panel(hwnd, rc.clone());
        if !rf_glass::attach_with(hwnd.0 as isize, glass(1.0)) {
            log::warn!("explorer: rf-glass did not attach, the window has no glass");
        }
        Ok(rc)
    }

    /// Shows the window on the monitor under the mouse (a test run: its monitor) and goes to `path`.
    fn show_at(&mut self, path: &str, select: Option<&str>) {
        let first = !self.v.visible;
        if first {
            let Some(mon) = ui::under_mouse() else { return };
            let key = format!("{LAYOUT_KEY}{}", mon.key);
            let (lw, lh) = crate::settings::with(|s| s.search_layouts.get(&key).map(|l| (l.width, l.height))).unwrap_or((DEFAULT_W, DEFAULT_H));
            self.win.scale = mon.scale;
            let (ww, wh) = (mon.work.right - mon.work.left, mon.work.bottom - mon.work.top);
            let w = ((lw as f32 * mon.scale) as i32).min(ww - 40);
            let h = ((lh as f32 * mon.scale) as i32).min(wh - 40);
            rf_glass::set_options(self.v.hwnd.0 as isize, glass(mon.scale));
            unsafe {
                let _ = SetWindowPos(self.v.hwnd, Some(HWND_TOP), mon.work.left + (ww - w) / 2, mon.work.top + (wh - h) / 2, w, h, SWP_NOACTIVATE);
            }
            self.win.resized(w, h);
            self.v.places = places();
        }
        let target = normalize(path);
        if first {
            self.v.cur.clear(); // a fresh start: no "back" into the folder of the last time
            self.v.nav = Nav::default();
        }
        if (target != self.v.cur || first) && !self.go(&target, How::Go) && self.v.cur.is_empty() {
            let home = known(&windows::Win32::UI::Shell::FOLDERID_Profile).unwrap_or_else(|| "C:\\".into());
            self.go(&home, How::Go);
        }
        if let Some(name) = select {
            self.select_name(name);
        }
        if first {
            self.v.visible = true;
            self.v.caret_on = true;
            unsafe {
                let _ = ShowWindow(self.v.hwnd, SW_SHOW);
                SetTimer(Some(self.v.hwnd), T_CARET, 530, None);
            }
            crate::pop::show(self.v.hwnd, &self.win.gfx.visual, &self.win.gfx.dcomp, glass(self.win.scale), crate::pop::DIALOG);
            rf_glass::shown(self.v.hwnd.0 as isize);
        }
        ui::force_foreground(self.v.hwnd);
        self.paint();
    }

    fn hide(&mut self) {
        if !self.v.visible {
            return;
        }
        self.v.visible = false;
        self.v.ql_on = false;
        self.v.ql.snap(0.0);
        self.v.rename = None;
        unsafe {
            let _ = KillTimer(Some(self.v.hwnd), T_CARET);
        }
        anim::frames_off_for(self.v.hwnd, ANIM);
        crate::pop::hide(self.v.hwnd);
        self.save_layout();
        self.v.icons.clear();
        self.v.thumbs.clear();
        self.v.asked.clear();
    }

    fn save_layout(&self) {
        let Some(mon) = ui::monitor_of(self.v.hwnd) else { return };
        let (w, h) = ((self.win.px.0 as f32 / self.win.scale) as f64, (self.win.px.1 as f32 / self.win.scale) as f64);
        if w < MIN_W as f64 {
            return;
        }
        let key = format!("{LAYOUT_KEY}{}", mon.key);
        let same = crate::settings::with(|s| s.search_layouts.get(&key).is_some_and(|l| (l.width - w).abs() < 1.0 && (l.height - h).abs() < 1.0));
        if !same {
            crate::settings::update(|s| {
                let l = s.layout(&key);
                (l.width, l.height) = (w, h);
            });
        }
    }

    // -------------------------------------------------------------- navigation

    /// Shows folder `path`. False (and a message) when it cannot be read; nothing changes then.
    fn go(&mut self, path: &str, how: How) -> bool {
        let path = normalize(path);
        let mut all = match list_dir(&path) {
            Ok(a) => a,
            Err(e) => {
                self.say(&format!("Não foi possível abrir {}: {}", crumbs(&path).last().map_or(path.as_str(), |c| c.0.as_str()), plain_error(&e)));
                return false;
            }
        };
        let v = &mut self.v;
        let came_from = v.cur.clone();
        match how {
            How::Go | How::Up => v.nav.went(&came_from),
            How::Back => v.nav.went_back(&came_from),
            How::Forward => v.nav.went_forward(&came_from),
            How::Reload => {}
        }
        let keep: Vec<String> = if how == How::Reload { v.sel.set.iter().filter_map(|&i| v.view.get(i)).map(|&i| v.all[i].path.clone()).collect() } else { Vec::new() };
        // the recent items read best newest first
        let recent = recent_dir().is_some_and(|r| r.eq_ignore_ascii_case(&path));
        if how != How::Reload {
            if recent {
                v.sort = (SortKey::Date, false);
            } else if v.sort == (SortKey::Date, false) && recent_dir().is_some_and(|r| r.eq_ignore_ascii_case(&came_from)) {
                v.sort = (SortKey::Name, true);
            }
        }
        sort_entries(&mut all, v.sort.0, v.sort.1);
        v.reps.clear();
        for e in &all {
            let ext = e.ext();
            if !e.dir && !OWN_ICON.contains(&ext.as_str()) {
                v.reps.entry(ext).or_insert_with(|| e.path.clone());
            }
        }
        v.all = all;
        v.cur = path.clone();
        v.rename = None;
        if how != How::Reload {
            v.tb.clear();
            v.typing = false;
            v.scroll = 0.0;
            v.target = 0.0;
            v.hover = None;
            v.fading = None;
            new_folder_generation();
            v.thumbs.clear();
            v.asked.clear();
            // forward slides in from the right, back from the left
            let from = if matches!(how, How::Back | How::Up) { -1.0 } else { 1.0 };
            if v.visible {
                v.slide.snap(from);
                v.slide.to(0.0);
                self.animate();
            }
        }
        let v = &mut self.v;
        v.view = filter_view(&v.all, &v.tb.text);
        v.sel.clear();
        if how == How::Reload {
            for (pos, &i) in v.view.iter().enumerate() {
                if keep.iter().any(|k| k == &v.all[i].path) {
                    v.sel.set.insert(pos);
                    v.sel.cur = Some(pos);
                    v.sel.anchor.get_or_insert(pos);
                }
            }
        } else if how == How::Up && let Some(pos) = v.view.iter().position(|&i| v.all[i].path.eq_ignore_ascii_case(&came_from)) {
            v.sel.only(pos); // back up: the folder we came out of is selected
            self.scroll_to_sel();
        }
        let v = &mut self.v;
        v.free = free_space(&path);
        let title = crumbs(&path).last().map_or("Arquivos".to_string(), |c| c.0.clone());
        unsafe {
            let _ = SetWindowTextW(v.hwnd, &HSTRING::from(title));
        }
        self.aim_pill();
        true
    }

    fn up(&mut self) {
        if let Some(p) = parent_of(&self.v.cur) {
            self.go(&p, How::Up);
        }
    }

    fn back(&mut self) {
        if let Some(p) = self.v.nav.back.last().cloned() {
            self.go(&p, How::Back);
        }
    }

    fn forward(&mut self) {
        if let Some(p) = self.v.nav.fwd.last().cloned() {
            self.go(&p, How::Forward);
        }
    }

    fn reload(&mut self) {
        let cur = self.v.cur.clone();
        if !cur.is_empty() {
            self.go(&cur, How::Reload);
        }
    }

    fn select_name(&mut self, name: &str) {
        let v = &mut self.v;
        if let Some(pos) = v.view.iter().position(|&i| Path::new(&v.all[i].path).file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))) {
            v.sel.only(pos);
            self.scroll_to_sel();
        }
    }

    /// Opens the entry: a folder (or a shortcut to one) here, anything else with its app.
    fn open_entry(&mut self, i: usize) {
        let Some(e) = self.v.all.get(i).cloned() else { return };
        if e.dir {
            self.go(&e.path, How::Go);
        } else if e.ext() == "lnk" && let Some(t) = lnk_target(&e.path).filter(|t| Path::new(t).is_dir()) {
            self.go(&t, How::Go);
        } else {
            search::open(&e.path);
        }
    }

    /// Enter / double click: the folder under the keyboard opens here; selected files open each with its app.
    fn open_selected(&mut self) {
        let v = &self.v;
        let picked: Vec<usize> = v.sel.set.iter().filter_map(|&p| v.view.get(p).copied()).collect();
        let Some(&first) = v.sel.cur.and_then(|c| v.view.get(c)).or(picked.first()) else { return };
        if v.all[first].dir || picked.len() == 1 {
            self.open_entry(first);
            return;
        }
        for i in picked {
            if !self.v.all[i].dir {
                self.open_entry(i);
            }
        }
    }

    // -------------------------------------------------------------- selection and scrolling

    fn selected_paths(&self) -> Vec<String> {
        self.v.sel.set.iter().filter_map(|&p| self.v.view.get(p)).map(|&i| self.v.all[i].path.clone()).collect()
    }

    fn scroll_to_sel(&mut self) {
        let v = &mut self.v;
        let Some(c) = v.sel.cur else { return };
        let bw = v.geo.body.w;
        let (_, y) = item_pos(v.mode, c, bw);
        let (_, h) = item_size(v.mode, bw);
        let t = ui::keep_visible(v.target, v.geo.body.h, y, h).clamp(0.0, max_scroll(v));
        v.target = t;
        self.animate();
    }

    fn move_by(&mut self, delta: i32) {
        let v = &mut self.v;
        let step = if v.mode == Mode::Grid && delta.abs() == 1000 { grid_cols(v.geo.body.w) as i32 * delta.signum() } else { delta };
        if let Some(t) = key_target(v.sel.cur, v.view.len(), step) {
            v.sel.move_to(t, ui::key_down(ui::VK_SHIFT));
            self.scroll_to_sel();
            self.ql_follow();
        }
    }

    fn set_filter_text(&mut self) {
        let v = &mut self.v;
        v.view = filter_view(&v.all, &v.tb.text);
        v.sel.clear();
        if !v.view.is_empty() && !v.tb.text.trim().is_empty() {
            v.sel.only(0);
        }
        v.scroll = 0.0;
        v.target = 0.0;
        v.caret_on = true;
    }

    fn set_sort(&mut self, key: SortKey) {
        let v = &mut self.v;
        v.sort = if v.sort.0 == key { (key, !v.sort.1) } else { (key, key == SortKey::Name || key == SortKey::Kind) };
        let keep: Vec<String> = self.selected_paths();
        let v = &mut self.v;
        sort_entries(&mut v.all, v.sort.0, v.sort.1);
        v.view = filter_view(&v.all, &v.tb.text);
        v.sel.clear();
        for (pos, &i) in v.view.iter().enumerate() {
            if keep.contains(&v.all[i].path) {
                v.sel.set.insert(pos);
                v.sel.cur = Some(pos);
                v.sel.anchor.get_or_insert(pos);
            }
        }
    }

    fn set_mode(&mut self, m: Mode) {
        if self.v.mode != m {
            self.v.mode = m;
            self.v.slide.snap(0.35);
            self.v.slide.to(0.0);
            self.v.scroll = 0.0;
            self.v.target = 0.0;
            self.v.geo = geo(self.v.geo.side.right() + self.v.geo.body.w + 16.0, self.v.geo.foot_line + FOOT_H, m);
            self.scroll_to_sel();
            self.animate();
        }
    }

    // -------------------------------------------------------------- operations

    fn say(&mut self, s: &str) {
        log::info!("explorer: {s}");
        self.v.status = Some(s.to_string());
        unsafe {
            SetTimer(Some(self.v.hwnd), T_STATUS, 5000, None);
        }
    }

    fn start_rename(&mut self) {
        let v = &mut self.v;
        let Some(i) = v.sel.cur.and_then(|c| v.view.get(c).copied()) else { return };
        v.sel.only(v.sel.cur.unwrap_or(0));
        let e = &v.all[i];
        let mut tb = TextBox::default();
        // the whole name, the extension kept out of the way like the Explorer: the caret before it
        let file = Path::new(&e.path).file_name().map_or(e.name.clone(), |n| n.to_string_lossy().into_owned());
        tb.insert(&file);
        if let Some(dot) = file.rfind('.').filter(|&d| d > 0 && !e.dir) {
            tb.caret = file[..dot].chars().count();
        }
        v.rename = Some((i, tb));
        v.caret_on = true;
        self.scroll_to_sel();
    }

    fn commit_rename(&mut self) {
        let Some((i, tb)) = self.v.rename.take() else { return };
        let Some(e) = self.v.all.get(i).cloned() else { return };
        let new = tb.text.trim().to_string();
        let old = Path::new(&e.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if new == old {
            return;
        }
        if let Some(why) = bad_name(&new) {
            self.say(why);
            return;
        }
        let to = Path::new(&e.path).with_file_name(&new);
        // only a change of case may land on the same name
        if to.exists() && !new.eq_ignore_ascii_case(&old) {
            self.say(&format!("Já existe um item chamado \"{new}\" aqui"));
            return;
        }
        match std::fs::rename(&e.path, &to) {
            Ok(()) => {
                self.reload();
                self.select_name(&new);
            }
            Err(err) => self.say(&format!("Não foi possível renomear: {}", plain_error(&err))),
        }
    }

    fn trash(&mut self) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        // to the Recycle Bin only: FOF_WANTNUKEWARNING asks first when the bin cannot take it (it would be gone for good)
        match shell_op(self.v.hwnd, FO_DELETE, &paths, None, FOF_ALLOWUNDO | FOF_WANTNUKEWARNING) {
            Ok(true) => {
                let next = self.v.sel.set.iter().next().copied();
                self.reload();
                let n = self.v.view.len();
                self.v.sel.clear();
                if let Some(p) = next.filter(|_| n > 0) {
                    self.v.sel.only(p.min(n - 1));
                }
                self.say(&if paths.len() == 1 { "Movido para a Lixeira".to_string() } else { format!("{} itens movidos para a Lixeira", paths.len()) });
            }
            Ok(false) => self.reload(),
            Err(code) => {
                self.reload();
                self.say(&format!("Não foi possível mover para a Lixeira (erro {code:#x})"));
            }
        }
    }

    fn copy(&mut self, cut: bool) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        if set_clipboard_files(self.v.hwnd, &paths, cut) {
            let what = if paths.len() == 1 { "1 item".to_string() } else { format!("{} itens", paths.len()) };
            self.say(&format!("{what} {}", if cut { "recortado(s): Ctrl+V move para a pasta aberta" } else { "copiado(s)" }));
        } else {
            self.say("Não foi possível usar a área de transferência");
        }
    }

    fn paste(&mut self) {
        let Some((files, cut)) = clipboard_files(self.v.hwnd) else {
            self.say("Nada para colar");
            return;
        };
        let dest = self.v.cur.clone();
        // moving into the folder the files are already in is nothing to do
        if cut && files.iter().all(|f| parent_of(f).is_some_and(|p| p.eq_ignore_ascii_case(&dest))) {
            return;
        }
        let (func, flags) = if cut { (FO_MOVE, FOF_ALLOWUNDO) } else { (FO_COPY, FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION) };
        let r = shell_op(self.v.hwnd, func, &files, Some(&dest), flags);
        self.reload();
        match r {
            Ok(true) => {
                if cut {
                    unsafe {
                        if OpenClipboard(Some(self.v.hwnd)).is_ok() {
                            let _ = EmptyClipboard(); // moved: the files are not where the clipboard says any more
                            let _ = CloseClipboard();
                        }
                    }
                }
                if let Some(n) = files.first().and_then(|f| Path::new(f).file_name()) {
                    self.select_name(&n.to_string_lossy());
                }
            }
            Ok(false) => {}
            Err(code) => self.say(&format!("Não foi possível colar (erro {code:#x})")),
        }
    }

    fn new_folder(&mut self) {
        let dir = self.v.cur.clone();
        let name = unique_name("Nova pasta", |n| Path::new(&dir).join(n).exists());
        match std::fs::create_dir(Path::new(&dir).join(&name)) {
            Ok(()) => {
                self.v.tb.clear();
                self.reload();
                self.select_name(&name);
                self.start_rename();
            }
            Err(e) => self.say(&format!("Não foi possível criar a pasta: {}", plain_error(&e))),
        }
    }

    fn copy_path(&mut self) {
        let paths = self.selected_paths();
        let text = if paths.is_empty() { self.v.cur.clone() } else { paths.join("\r\n") };
        ui::set_clipboard(self.v.hwnd, &text);
        self.say("Caminho copiado");
    }

    fn windows_explorer(&self) {
        let paths = self.selected_paths();
        match paths.first() {
            Some(p) => search::show_location(p),
            None => search::open(&self.v.cur),
        }
    }

    /// The right-click menu at `at` (screen px).
    fn context_menu(&mut self, on_item: bool, at: (i32, i32)) {
        const OPEN: usize = 1;
        const LOOK: usize = 2;
        const RENAME: usize = 3;
        const COPY: usize = 4;
        const CUT: usize = 5;
        const PASTE: usize = 6;
        const NEW: usize = 7;
        const TRASH: usize = 8;
        const PATH: usize = 9;
        const WINDOWS: usize = 10;
        let can_paste = unsafe { windows::Win32::System::DataExchange::IsClipboardFormatAvailable(CF_HDROP) }.is_ok();
        use crate::menu::{disabled, item, sep};
        let on = |id: usize, text: &str, icon: Icon, ok: bool| if ok { item(id, text, Some(icon)) } else { disabled(id, text, Some(icon)) };
        let one = self.v.sel.set.len() == 1;
        let mut items = Vec::new();
        if on_item {
            items.extend([
                item(OPEN, "Abrir\tEnter", Some(Icon::FolderOpen)),
                on(LOOK, "Visualização rápida\tEspaço", Icon::Eye, one),
                sep(),
                on(RENAME, "Renomear\tF2", Icon::Pencil, one),
                item(COPY, "Copiar\tCtrl+C", Some(Icon::Copy)),
                item(CUT, "Recortar\tCtrl+X", Some(Icon::Scissors)),
                on(PASTE, "Colar\tCtrl+V", Icon::ClipboardPaste, can_paste),
                item(TRASH, "Mover para a Lixeira\tDelete", Some(Icon::Trash2)),
                sep(),
            ]);
        } else {
            items.extend([on(PASTE, "Colar\tCtrl+V", Icon::ClipboardPaste, can_paste), item(NEW, "Nova pasta\tCtrl+Shift+N", Some(Icon::FolderPlus)), sep()]);
        }
        items.extend([item(PATH, "Copiar caminho", Some(Icon::Link)), item(WINDOWS, "Abrir no Explorer do Windows", Some(Icon::ExternalLink))]);
        let cmd = crate::menu::pick(at, crate::menu::Corner::TopLeft, items).unwrap_or(0);
        match cmd {
            OPEN => self.open_selected(),
            LOOK => self.toggle_ql(),
            RENAME => self.start_rename(),
            COPY => self.copy(false),
            CUT => self.copy(true),
            PASTE => self.paste(),
            NEW => self.new_folder(),
            TRASH => self.trash(),
            PATH => self.copy_path(),
            WINDOWS => self.windows_explorer(),
            _ => {}
        }
    }

    // -------------------------------------------------------------- Quick Look

    fn toggle_ql(&mut self) {
        if self.v.ql_on {
            self.v.ql_on = false;
            self.v.ql.to(0.0);
        } else {
            if self.v.sel.cur.is_none() {
                return;
            }
            self.v.ql_on = true;
            self.v.ql.to(1.0);
            self.v.ql_img = None;
        }
        self.animate();
    }

    /// The preview follows the keyboard while it is open.
    fn ql_follow(&mut self) {
        if self.v.ql_on {
            self.v.ql_img = None;
        }
    }

    // -------------------------------------------------------------- animation

    fn aim_pill(&mut self) {
        let v = &mut self.v;
        let mut y = 20.0;
        let mut hit = None;
        for s in &v.places {
            let h = side_h(s);
            if let Side::Place { path, .. } = s
                && path.eq_ignore_ascii_case(&v.cur)
                && hit.is_none()
            {
                hit = Some((y, h));
            }
            y += h;
        }
        match hit {
            Some((y, h)) => {
                if v.pill_a.pos < 0.05 {
                    v.pill_y.snap(y);
                    v.pill_h.snap(h);
                }
                v.pill_y.to(y);
                v.pill_h.to(h);
                v.pill_a.to(1.0);
            }
            None => v.pill_a.to(0.0),
        }
        self.animate();
    }

    fn animate(&mut self) {
        if self.v.visible {
            self.v.clock.tick();
            anim::frames_on_for(self.v.hwnd, ANIM);
        }
    }

    /// One display frame: every spring and the scroll's glide; the frames stop when all of them rest.
    fn frame(&mut self) {
        let v = &mut self.v;
        let dt = v.clock.tick().min(0.05);
        let mut moving = false;
        for s in [&mut v.pill_y, &mut v.pill_h, &mut v.pill_a, &mut v.slide, &mut v.hover_a, &mut v.fade_a, &mut v.ql] {
            moving |= s.step(dt);
        }
        if v.scroll != v.target {
            v.scroll = ui::glide(v.scroll, v.target, dt);
            moving = true;
        }
        if v.fade_a.pos <= 0.01 {
            v.fading = None;
        }
        if !moving {
            anim::frames_off_for(v.hwnd, ANIM);
            if !v.ql_on {
                v.ql_img = None;
            }
        }
        self.paint();
    }

    fn set_hover(&mut self, h: Option<usize>) {
        let v = &mut self.v;
        if h == v.hover {
            return;
        }
        if v.hover.is_some() {
            v.fading = v.hover;
            v.fade_a.snap(v.hover_a.pos);
            v.fade_a.to(0.0);
        }
        v.hover = h;
        v.hover_a.snap(0.0);
        v.hover_a.to(1.0);
        self.animate();
    }

    // -------------------------------------------------------------- drawing

    fn paint(&mut self) {
        if !self.v.visible {
            return;
        }
        let v = &mut self.v;
        if let Err(e) = self.win.draw(1.0, |c, w, h| v.draw(c, w, h)) {
            log::warn!("explorer: draw failed: {e}");
        }
    }

    fn to_dip(&self, lp: LPARAM) -> (f32, f32) {
        let s = self.win.scale;
        (((lp.0 & 0xFFFF) as i16) as f32 / s, (((lp.0 >> 16) & 0xFFFF) as i16) as f32 / s)
    }

    /// The item (position in the shown list) under a window point.
    fn item_under(&self, x: f32, y: f32) -> Option<usize> {
        let b = self.v.geo.body;
        if !b.contains(x, y) {
            return None;
        }
        item_at(self.v.mode, self.v.view.len(), b.w, x - b.x, y - b.y + self.v.scroll)
    }

    fn hit_nc(&self, hwnd: HWND, lp: LPARAM) -> LRESULT {
        let mut p = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut p);
        }
        let (w, h) = self.win.px;
        let edge = (8.0 * self.win.scale) as i32;
        let (l, r, t, b) = (p.x < edge, p.x >= w - edge, p.y < edge, p.y >= h - edge);
        let code = match (l, r, t, b) {
            (true, _, true, _) => HTTOPLEFT,
            (_, true, true, _) => HTTOPRIGHT,
            (true, _, _, true) => HTBOTTOMLEFT,
            (_, true, _, true) => HTBOTTOMRIGHT,
            (true, ..) => HTLEFT,
            (_, true, ..) => HTRIGHT,
            (_, _, true, _) => HTTOP,
            (_, _, _, true) => HTBOTTOM,
            _ => {
                let s = self.win.scale;
                let (x, y) = (p.x as f32 / s, p.y as f32 / s);
                let g = &self.v.geo;
                let v = &self.v;
                let busy = v.ql_on
                    || [g.back, g.fwd, g.field, g.list_btn, g.grid_btn, g.close, g.head, g.body].iter().any(|r| r.contains(x, y))
                    || v.place_rects.iter().any(|r| r.0.contains(x, y))
                    || v.crumb_rects.iter().any(|r| r.0.contains(x, y));
                if busy { HTCLIENT } else { HTCAPTION }
            }
        };
        LRESULT(code as isize)
    }

    // -------------------------------------------------------------- input

    fn click(&mut self, x: f32, y: f32) {
        let (ctrl, shift) = (ui::key_down(ui::VK_CONTROL), ui::key_down(ui::VK_SHIFT));
        if self.v.ql_on {
            self.toggle_ql();
            return;
        }
        let g = self.v.geo;
        if self.v.rename.is_some() {
            self.commit_rename();
        }
        if let Some(p) = self.v.place_rects.iter().find(|r| r.0.contains(x, y)).map(|r| r.1.clone()) {
            self.go(&p, How::Go);
        } else if let Some(p) = self.v.crumb_rects.iter().find(|r| r.0.contains(x, y)).map(|r| r.1.clone()) {
            if !p.eq_ignore_ascii_case(&self.v.cur) {
                let up = self.v.cur.to_lowercase().starts_with(&p.to_lowercase());
                self.go(&p, if up { How::Up } else { How::Go });
            }
        } else if g.back.contains(x, y) {
            self.back();
        } else if g.fwd.contains(x, y) {
            self.forward();
        } else if g.field.contains(x, y) {
            self.v.typing = true;
            self.v.caret_on = true;
        } else if g.list_btn.contains(x, y) {
            self.set_mode(Mode::List);
        } else if g.grid_btn.contains(x, y) {
            self.set_mode(Mode::Grid);
        } else if g.close.contains(x, y) {
            self.hide();
            return;
        } else if let Some(k) = self.v.col_rects.iter().find(|r| r.0.contains(x, y)).map(|r| r.1) {
            self.set_sort(k);
        } else if g.body.contains(x, y) {
            self.v.typing = false;
            match self.item_under(x, y) {
                Some(i) => {
                    let now = Instant::now();
                    let double = self.v.last_click.1 == Some(i) && now.duration_since(self.v.last_click.0) < Duration::from_millis(unsafe { GetDoubleClickTime() } as u64) && !ctrl && !shift;
                    self.v.last_click = (now, Some(i));
                    if double {
                        self.v.last_click.1 = None;
                        self.v.sel.only(i);
                        self.open_selected();
                    } else {
                        self.v.sel.click(i, ctrl, shift);
                        self.ql_follow();
                    }
                }
                None => {
                    if !ctrl && !shift {
                        self.v.sel.clear();
                    }
                }
            }
        }
        self.paint();
    }

    fn right_click(&mut self, x: f32, y: f32) {
        if self.v.ql_on || !self.v.geo.body.contains(x, y) {
            return;
        }
        self.commit_rename();
        let on = self.item_under(x, y);
        if let Some(i) = on
            && !self.v.sel.set.contains(&i)
        {
            self.v.sel.only(i);
        }
        if on.is_none() {
            self.v.sel.clear();
        }
        self.paint();
        let p = ui::cursor();
        self.context_menu(on.is_some(), (p.x, p.y));
        self.paint();
    }

    fn on_char(&mut self, ch: &str) {
        // Ctrl+letter is a shortcut; Ctrl+Alt is AltGr, which types (@ on the ABNT2 keyboard)
        if ui::key_down(ui::VK_CONTROL) && !ui::key_down(0x12) {
            return;
        }
        if let Some((_, tb)) = self.v.rename.as_mut() {
            tb.insert(ch);
            self.v.caret_on = true;
        } else if ch == " " && !self.v.typing {
            self.toggle_ql();
        } else if self.v.typing || ch.chars().all(|c| !c.is_control()) {
            if self.v.tb.insert(ch) {
                self.v.typing = true;
                if self.v.ql_on {
                    self.toggle_ql();
                }
                self.set_filter_text();
            }
        }
        self.paint();
    }

    fn key(&mut self, vk: u16) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let (ctrl, shift, alt) = (ui::key_down(ui::VK_CONTROL), ui::key_down(ui::VK_SHIFT), ui::key_down(VK_MENU.0));
        let k = VIRTUAL_KEY(vk);
        // renaming: the keys edit the name
        if let Some((_, tb)) = self.v.rename.as_mut() {
            match k {
                VK_RETURN => self.commit_rename(),
                VK_ESCAPE => self.v.rename = None,
                VK_BACK => {
                    tb.backspace();
                }
                VK_DELETE => {
                    tb.delete();
                }
                VK_LEFT => tb.left(),
                VK_RIGHT => tb.right(),
                VK_HOME => tb.home(),
                VK_END => tb.end(),
                VK_A if ctrl => tb.select_all(),
                VK_V if ctrl => {
                    if let Some(t) = ui::get_clipboard(self.v.hwnd) {
                        tb.insert(t.lines().next().unwrap_or(""));
                    }
                }
                _ => return false,
            }
            self.v.caret_on = true;
            self.paint();
            return true;
        }
        let typing = self.v.typing;
        match k {
            VK_LEFT if alt => self.back(),
            VK_RIGHT if alt => self.forward(),
            VK_UP if alt => self.up(),
            VK_ESCAPE => {
                if self.v.ql_on {
                    self.toggle_ql();
                } else if !self.v.tb.text.is_empty() || typing {
                    self.v.tb.clear();
                    self.v.typing = false;
                    self.set_filter_text();
                } else {
                    self.v.sel.clear();
                }
            }
            VK_BACK if typing && !self.v.tb.text.is_empty() => {
                if self.v.tb.backspace() {
                    self.set_filter_text();
                }
            }
            VK_BACK => self.up(),
            VK_DELETE if typing => {
                if self.v.tb.delete() {
                    self.set_filter_text();
                }
            }
            VK_LEFT if typing => self.v.tb.left(),
            VK_RIGHT if typing => self.v.tb.right(),
            VK_HOME if typing => self.v.tb.home(),
            VK_END if typing => self.v.tb.end(),
            VK_UP => self.move_by(if self.v.mode == Mode::Grid { -1000 } else { -1 }),
            VK_DOWN => self.move_by(if self.v.mode == Mode::Grid { 1000 } else { 1 }),
            VK_LEFT if self.v.mode == Mode::Grid => self.move_by(-1),
            VK_RIGHT if self.v.mode == Mode::Grid => self.move_by(1),
            VK_PRIOR => self.move_by(-((self.v.geo.body.h / item_size(self.v.mode, self.v.geo.body.w).1) as i32).max(1) * if self.v.mode == Mode::Grid { grid_cols(self.v.geo.body.w) as i32 } else { 1 }),
            VK_NEXT => self.move_by(((self.v.geo.body.h / item_size(self.v.mode, self.v.geo.body.w).1) as i32).max(1) * if self.v.mode == Mode::Grid { grid_cols(self.v.geo.body.w) as i32 } else { 1 }),
            VK_HOME => self.move_by(-1_000_000),
            VK_END => self.move_by(1_000_000),
            VK_RETURN => {
                if self.v.ql_on {
                    self.toggle_ql();
                }
                self.open_selected();
            }
            VK_F2 => self.start_rename(),
            VK_F5 => self.reload(),
            VK_DELETE => self.trash(),
            VK_F if ctrl => {
                self.v.typing = true;
                self.v.caret_on = true;
            }
            VK_A if ctrl && typing => self.v.tb.select_all(),
            VK_A if ctrl => {
                let n = self.v.view.len();
                self.v.sel.all(n);
            }
            VK_C if ctrl && shift => self.copy_path(),
            VK_C if ctrl => self.copy(false),
            VK_X if ctrl => self.copy(true),
            VK_V if ctrl && typing => {
                if let Some(t) = ui::get_clipboard(self.v.hwnd)
                    && self.v.tb.insert(t.lines().next().unwrap_or(""))
                {
                    self.set_filter_text();
                }
            }
            VK_V if ctrl => self.paste(),
            VK_N if ctrl && shift => self.new_folder(),
            VK_1 if ctrl => self.set_mode(Mode::List),
            VK_2 if ctrl => self.set_mode(Mode::Grid),
            VK_W if ctrl => {
                self.hide();
                return true;
            }
            _ => return false,
        }
        self.paint();
        true
    }
}

fn max_scroll(v: &View) -> f32 {
    (content_h(v.mode, v.view.len(), v.geo.body.w) + 8.0 - v.geo.body.h).max(0.0)
}

fn free_space(path: &str) -> String {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    if path.starts_with("\\\\") {
        return String::new();
    }
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(&HSTRING::from(path), Some(&mut free), None, None) }.is_ok();
    if ok { format!("{} disponíveis", fmt_size(free)) } else { String::new() }
}

/// An io error in words, without the "(os error 5)".
fn plain_error(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => "acesso negado".into(),
        std::io::ErrorKind::NotFound => "não encontrado".into(),
        _ => {
            let s = e.to_string();
            s.split(" (os error").next().unwrap_or(&s).trim().to_string()
        }
    }
}

// ------------------------------------------------------------------ painting

impl View {
    /// The shell icon for an entry: a type's icon is asked once per type (any file of it), apps and shortcuts have their own.
    fn icon_name(&self, e: &Entry) -> String {
        if e.dir {
            let special = self.places.iter().any(|s| matches!(s, Side::Place { path, .. } if path.eq_ignore_ascii_case(&e.path)));
            return if special { e.path.clone() } else { std::env::temp_dir().to_string_lossy().into_owned() };
        }
        let ext = e.ext();
        if OWN_ICON.contains(&ext.as_str()) {
            return e.path.clone();
        }
        self.reps.get(&ext).cloned().unwrap_or_else(|| e.path.clone())
    }

    fn thumb(&mut self, dc: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext, path: &str) -> Option<ID2D1Bitmap1> {
        if let Some(b) = self.thumbs.get(path) {
            return b.clone();
        }
        let got = ready().as_ref().and_then(|m| m.get(path).cloned());
        match got {
            Some(px) => {
                let b = px.and_then(|p| ui::px_bitmap(dc, &p));
                self.thumbs.insert(path.to_string(), b.clone());
                b
            }
            None => {
                if self.asked.insert(path.to_string()) {
                    ask_thumb(path, self.hwnd);
                }
                None
            }
        }
    }

    fn draw(&mut self, c: &Canvas, w: f32, h: f32) {
        let g = geo(w, h, self.mode);
        self.geo = g;
        let full = R::new(0.0, 0.0, w, h);
        c.round(full, RADIUS, SMOKE);
        // the sidebar a shade darker, inside the rounded corners
        c.clip(g.side);
        c.round(full, RADIUS, 0x1A00_0000);
        c.unclip();
        c.fill(R::new(g.side.right(), 0.0, 1.0, h), white(0x1E));
        self.draw_side(c, g.side);
        self.draw_top(c, &g);
        c.fill(R::new(g.side.right() + 1.0, TOP_H - 1.0, w - g.side.right() - 1.0, 1.0), white(0x1E));
        // the folder: slides in and fades in when it changes
        let s = self.slide.pos;
        let dx = s * 36.0;
        let alpha = (1.0 - s.abs()).clamp(0.0, 1.0);
        // the bottom edge dissolves while there is more below (the column header at the top stays crisp)
        let below = (max_scroll(self) - self.scroll).clamp(0.0, 28.0);
        let layered = c.fade_clip(R::new(g.side.right() + 1.0, TOP_H, w - g.side.right() - 1.0, g.foot_line - TOP_H), 0.0, below);
        c.fade(alpha);
        match self.mode {
            Mode::List => self.draw_list(c, &g, dx),
            Mode::Grid => self.draw_grid(c, &g, dx),
        }
        c.unfade();
        c.unfade_clip(layered);
        self.draw_foot(c, &g, w);
        c.outline(full, RADIUS, white(0x40), 1.0);
        if self.ql.pos > 0.004 {
            self.draw_ql(c, w, h);
        }
    }

    fn draw_side(&mut self, c: &Canvas, side: R) {
        self.place_rects.clear();
        if self.pill_a.pos > 0.01 {
            let p = R::new(10.0, self.pill_y.pos, side.w - 20.0, self.pill_h.pos);
            c.round(p, 9.0, white((0x2A as f32 * self.pill_a.pos) as u32));
        }
        let mut y = 20.0;
        for s in &self.places {
            let hgt = side_h(s);
            match s {
                Side::Head(t) => {
                    c.text(t, Style::new(11.5, Weight::Semi, Align::Left), R::new(22.0, y + 8.0, side.w - 30.0, hgt - 8.0), white(0x80));
                }
                Side::Place { label, path, icon, sub } => {
                    let row = R::new(10.0, y, side.w - 20.0, hgt);
                    let on = path.eq_ignore_ascii_case(&self.cur);
                    let ink = if on { 0xFFFF_FFFF } else { white(0xD8) };
                    c.icon(*icon, Style::icons(16.0, Align::Center), R::new(row.x + 6.0, y + (SIDE_ROW - 22.0) / 2.0, 22.0, 22.0), ink);
                    c.text(label, TITLE, R::new(row.x + 36.0, y, row.w - 42.0, SIDE_ROW), ink);
                    if let Some(sub) = sub.as_ref().filter(|s| !s.is_empty()) {
                        c.text(sub, Style::new(11.0, Weight::Normal, Align::Left), R::new(row.x + 36.0, y + SIDE_ROW - 8.0, row.w - 42.0, 14.0), white(0x80));
                    }
                    self.place_rects.push((row, path.clone()));
                }
            }
            y += hgt;
        }
    }

    fn draw_top(&mut self, c: &Canvas, g: &Geo) {
        let tool = Style::icons(18.0, Align::Center);
        c.icon(Icon::ChevronLeft, tool, g.back, if self.nav.back.is_empty() { white(0x50) } else { white(0xE0) });
        c.icon(Icon::ChevronRight, tool, g.fwd, if self.nav.fwd.is_empty() { white(0x50) } else { white(0xE0) });
        // the path, the last pieces first when it does not fit
        self.crumb_rects.clear();
        let parts = crumbs(&self.cur);
        let sep = 18.0;
        let widths: Vec<f32> = parts.iter().map(|p| ui::text_width(&p.0, CRUMB) + 12.0).collect();
        let mut first = parts.len().saturating_sub(1);
        let mut total = widths.last().copied().unwrap_or(0.0);
        while first > 0 && total + sep + widths[first - 1] + 30.0 <= g.path.w {
            first -= 1;
            total += sep + widths[first];
        }
        let mut x = g.path.x;
        if first > 0 {
            c.text("\u{2026}", CRUMB, R::new(x, g.path.y, 18.0, g.path.h), white(0x99));
            x += 18.0;
            c.icon(Icon::ChevronRight, Style::icons(12.0, Align::Center), R::new(x, g.path.y, sep, g.path.h), white(0x66));
            x += sep;
        }
        c.clip(g.path);
        for (n, (label, path)) in parts.iter().enumerate().skip(first) {
            let last = n + 1 == parts.len();
            let r = R::new(x, g.path.y, widths[n].min(g.path.right() - x).max(0.0), g.path.h);
            c.text(label, CRUMB, R::new(r.x + 6.0, r.y, r.w - 6.0, r.h), if last { 0xFFFF_FFFF } else { white(0xA6) });
            self.crumb_rects.push((r, path.clone()));
            x += widths[n];
            if !last {
                c.icon(Icon::ChevronRight, Style::icons(12.0, Align::Center), R::new(x, g.path.y, sep, g.path.h), white(0x66));
                x += sep;
            }
        }
        c.unclip();
        // the folder's filter
        let f = g.field;
        c.round(f, f.h / 2.0, if self.typing { white(0x26) } else { white(0x14) });
        if self.typing {
            c.outline(f, f.h / 2.0, white(0x30), 1.0);
        }
        c.icon(Icon::Search, Style::icons(14.0, Align::Center), R::new(f.x + 6.0, f.y, 24.0, f.h), white(0x99));
        let tr = R::new(f.x + 32.0, f.y, f.w - 42.0, f.h);
        c.clip(tr);
        if self.tb.text.is_empty() {
            c.text("Buscar nesta pasta", FIELD, tr, white(0x80));
            if self.typing && self.caret_on {
                c.fill(R::new(tr.x, tr.y + 8.0, 1.5, tr.h - 16.0), 0xFFFF_FFFF);
            }
        } else {
            let cx = ui::text_width(self.tb.before_caret(), FIELD);
            let shift = (cx - tr.w + 4.0).max(0.0);
            if self.tb.all {
                c.round(R::new(tr.x - shift, tr.y + 7.0, ui::text_width(&self.tb.text, FIELD), tr.h - 14.0), 4.0, 0x667C_5CFF);
            }
            c.text(&self.tb.text, FIELD, R::new(tr.x - shift, tr.y, tr.w + shift + 400.0, tr.h), 0xFFFF_FFFF);
            if self.typing && self.caret_on && !self.tb.all {
                c.fill(R::new(tr.x - shift + cx, tr.y + 8.0, 1.5, tr.h - 16.0), 0xFFFF_FFFF);
            }
        }
        c.unclip();
        for (r, icon, m) in [(g.list_btn, Icon::List, Mode::List), (g.grid_btn, Icon::LayoutGrid, Mode::Grid)] {
            if self.mode == m {
                c.round(r, 8.0, white(0x26));
            }
            c.icon(icon, Style::icons(16.0, Align::Center), r, if self.mode == m { 0xFFFF_FFFF } else { white(0xA6) });
        }
        c.icon(Icon::X, Style::icons(16.0, Align::Center), g.close, white(0xC8));
    }

    fn row_back(&self, c: &Canvas, pos: usize, r: R, radius: f32) {
        if self.sel.set.contains(&pos) {
            c.round(r, radius, white(0x2A));
        } else {
            let a = if self.hover == Some(pos) {
                self.hover_a.pos
            } else if self.fading == Some(pos) {
                self.fade_a.pos
            } else {
                0.0
            };
            if a > 0.01 {
                c.round(r, radius, white((0x14 as f32 * a.clamp(0.0, 1.0)) as u32));
            }
        }
    }

    fn draw_list(&mut self, c: &Canvas, g: &Geo, dx: f32) {
        let cols = columns(g.head.w);
        self.col_rects.clear();
        let head = g.head.offset(dx, 0.0);
        for &(k, x, cw) in &cols {
            let r = R::new(head.x + x, head.y, cw, head.h);
            let label = match k {
                SortKey::Name => "Nome",
                SortKey::Date => "Modificado em",
                SortKey::Size => "Tamanho",
                SortKey::Kind => "Tipo",
            };
            let on = self.sort.0 == k;
            let pad = if k == SortKey::Name { 44.0 } else { 10.0 };
            c.text(label, LABEL, R::new(r.x + pad, r.y, r.w - pad - 4.0, r.h), if on { white(0xE0) } else { white(0x99) });
            if on {
                let tw = ui::text_width(label, LABEL);
                c.icon(if self.sort.1 { Icon::ChevronUp } else { Icon::ChevronDown }, Style::icons(12.0, Align::Left), R::new(r.x + pad + tw + 6.0, r.y, 14.0, r.h), white(0xC0));
            }
            self.col_rects.push((R::new(g.head.x + x, g.head.y, cw, g.head.h), k));
        }
        c.fill(R::new(g.head.x, g.head.bottom() - 1.0, g.head.w, 1.0), white(0x14));
        let b = g.body;
        c.clip(b);
        if self.view.is_empty() {
            self.draw_empty(c, b);
        }
        let today = to_local(now_ticks()) / TICKS_PER_DAY;
        let first = (self.scroll / ROW) as usize;
        let last = ((self.scroll + b.h) / ROW) as usize + 1;
        for pos in first..last.min(self.view.len()) {
            let i = self.view[pos];
            let y = b.y + pos as f32 * ROW - self.scroll;
            let row = R::new(b.x + dx, y, b.w, ROW);
            self.row_back(c, pos, row.inset(1.0), 8.0);
            let e = self.all[i].clone();
            let ir = R::new(row.x + 12.0, y + (ROW - 20.0) / 2.0, 20.0, 20.0);
            let name = self.icon_name(&e);
            if let Some(bm) = ui::icon_bitmap(&c.dc, &mut self.icons, &name, crate::icons::SMALL) {
                c.bitmap(bm, ir, 1.0);
            }
            let (_, _, name_w) = cols[0];
            let nr = R::new(row.x + 44.0, y, name_w - 48.0, ROW);
            match self.rename.as_ref().filter(|r| r.0 == i) {
                Some((_, tb)) => draw_edit(c, tb, nr, TITLE, self.caret_on),
                None => c.text(&e.name, TITLE, nr, 0xFFFF_FFFF),
            }
            for &(k, x, cw) in &cols[1..] {
                let s = match k {
                    SortKey::Date => fmt_date(to_local(e.modified), today),
                    SortKey::Size if !e.dir => fmt_size(e.size),
                    SortKey::Kind => kind_label(&e),
                    _ => String::new(),
                };
                c.text(&s, SMALL, R::new(row.x + x + 10.0, y, cw - 14.0, ROW), white(0xA6));
            }
        }
        c.unclip();
        self.draw_thumb_bar(c, b, ROW * self.view.len() as f32);
    }

    fn draw_grid(&mut self, c: &Canvas, g: &Geo, dx: f32) {
        self.col_rects.clear();
        let b = g.body;
        c.clip(b);
        if self.view.is_empty() {
            self.draw_empty(c, b);
        }
        let cols = grid_cols(b.w);
        let first = (self.scroll / CELL_H) as usize * cols;
        let last = (((self.scroll + b.h) / CELL_H) as usize + 1) * cols;
        let label = Style::new(12.5, Weight::Normal, Align::Center).wrapped();
        for pos in first..last.min(self.view.len()) {
            let i = self.view[pos];
            let (x, y) = item_pos(Mode::Grid, pos, b.w);
            let cell = R::new(b.x + x + dx, b.y + y - self.scroll, CELL_W, CELL_H);
            let pic = R::new(cell.x + (CELL_W - THUMB) / 2.0, cell.y + 8.0, THUMB, THUMB);
            self.row_back(c, pos, R::new(cell.x + 6.0, cell.y + 2.0, CELL_W - 12.0, CELL_H - 4.0), 12.0);
            let e = self.all[i].clone();
            let thumb = if e.dir { None } else { self.thumb(&c.dc, &e.path) };
            match thumb {
                Some(bm) => {
                    let s = unsafe { bm.GetPixelSize() };
                    let k = (THUMB / s.width as f32).min(THUMB / s.height as f32);
                    let (tw, th) = (s.width as f32 * k, s.height as f32 * k);
                    let r = R::new(pic.x + (THUMB - tw) / 2.0, pic.y + (THUMB - th) / 2.0, tw, th);
                    c.bitmap(&bm, r, 1.0);
                    c.outline(r, 4.0, white(0x30), 1.0);
                }
                None => {
                    let name = self.icon_name(&e);
                    if let Some(bm) = ui::icon_bitmap(&c.dc, &mut self.icons, &name, crate::icons::LARGE) {
                        c.bitmap(bm, pic.inset(8.0), 1.0);
                    }
                }
            }
            let nr = R::new(cell.x + 8.0, pic.bottom() + 6.0, CELL_W - 16.0, 32.0);
            match self.rename.as_ref().filter(|r| r.0 == i) {
                Some((_, tb)) => draw_edit(c, tb, R::new(cell.x + 2.0, nr.y, CELL_W - 4.0, 22.0), Style::new(12.5, Weight::Normal, Align::Left), self.caret_on),
                None => c.text(&e.name, label, nr, 0xFFFF_FFFF),
            }
        }
        c.unclip();
        self.draw_thumb_bar(c, b, content_h(Mode::Grid, self.view.len(), b.w));
    }

    fn draw_empty(&self, c: &Canvas, b: R) {
        let t = if self.tb.text.trim().is_empty() { "Pasta vazia".to_string() } else { format!("Nada aqui com \u{201C}{}\u{201D}", self.tb.text.trim()) };
        c.text(&t, Style::new(15.0, Weight::Normal, Align::Center), R::new(b.x, b.y + b.h / 2.0 - 40.0, b.w, 30.0), white(0x80));
    }

    fn draw_thumb_bar(&self, c: &Canvas, b: R, total: f32) {
        if total > b.h && b.h > 0.0 {
            let th = (b.h * b.h / total).max(24.0);
            let ty = b.y + (b.h - th) * (self.scroll / (total + 8.0 - b.h).max(1.0)).clamp(0.0, 1.0);
            c.round(R::new(b.right() - 4.0, ty, 3.0, th), 1.5, white(0x40));
        }
    }

    fn draw_foot(&self, c: &Canvas, g: &Geo, w: f32) {
        c.fill(R::new(g.side.right() + 1.0, g.foot_line, w - g.side.right() - 1.0, 1.0), white(0x1E));
        let r = R::new(g.side.right() + 20.0, g.foot_line + 1.0, w - g.side.right() - 40.0, FOOT_H - 1.0);
        match &self.status {
            Some(s) => c.text(s, Style::new(12.5, Weight::Semi, Align::Left), r, 0xFFFF_D27A),
            None => {
                let n = self.view.len();
                let k = self.sel.set.len();
                let mut s = if k > 0 { format!("{k} de {n} selecionado{}", if k == 1 { "" } else { "s" }) } else if n == 1 { "1 item".into() } else { format!("{n} itens") };
                if !self.free.is_empty() {
                    s.push_str(&format!("  \u{00B7}  {}", self.free));
                }
                c.text(&s, Style::new(12.0, Weight::Normal, Align::Left), r, white(0x99));
            }
        }
        c.text("Espaço  Prévia      F2  Renomear      \u{232B}  Voltar", Style::new(12.0, Weight::Normal, Align::Right), r, white(0x80));
    }

    fn draw_ql(&mut self, c: &Canvas, w: f32, h: f32) {
        let t = self.ql.pos.clamp(0.0, 1.05);
        let full = R::new(0.0, 0.0, w, h);
        c.round(full, RADIUS, ((0xA0 as f32 * t.min(1.0)) as u32) << 24);
        let Some(i) = self.sel.cur.and_then(|p| self.view.get(p).copied()) else { return };
        let e = self.all[i].clone();
        if self.ql_img.as_ref().is_none_or(|q| q.0 != e.path) {
            let big = if e.dir { None } else { crate::icons::thumbnail(&e.path, 1600).and_then(|p| ui::px_bitmap(&c.dc, &p)) };
            let big = big.map(|b| {
                let s = unsafe { b.GetPixelSize() };
                (b, s.width as f32, s.height as f32)
            });
            self.ql_img = Some((e.path.clone(), big));
        }
        let card = R::new(w * 0.12, h * 0.09, w * 0.76, h * 0.82);
        c.scale(w / 2.0, h / 2.0, anim::lerp(0.9, 1.0, t));
        c.fade(t.min(1.0));
        c.round(card, 20.0, 0xFF24_1E1E);
        c.outline(card, 20.0, white(0x40), 1.0);
        let info_h = 70.0;
        let area = R::new(card.x + 24.0, card.y + 24.0, card.w - 48.0, card.h - 48.0 - info_h - 14.0);
        match self.ql_img.as_ref().and_then(|q| q.1.clone()) {
            Some((b, bw, bh)) => {
                let k = (area.w / bw).min(area.h / bh).min(2.0);
                let (fw, fh) = (bw * k, bh * k);
                let r = R::new(area.x + (area.w - fw) / 2.0, area.y + (area.h - fh) / 2.0, fw, fh);
                c.bitmap(&b, r, 1.0);
            }
            None => {
                let name = self.icon_name(&e);
                if let Some(bm) = ui::icon_bitmap(&c.dc, &mut self.icons, &name, crate::icons::LARGE) {
                    let s = 128.0f32.min(area.h);
                    c.bitmap(bm, R::new(area.x + (area.w - s) / 2.0, area.y + (area.h - s) / 2.0, s, s), 1.0);
                }
            }
        }
        let today = to_local(now_ticks()) / TICKS_PER_DAY;
        let ty = card.bottom() - 24.0 - info_h;
        c.fill(R::new(card.x + 24.0, ty, card.w - 48.0, 1.0), white(0x1E));
        c.text(&e.name, Style::new(17.0, Weight::Semi, Align::Center), R::new(card.x + 24.0, ty + 10.0, card.w - 48.0, 28.0), 0xFFFF_FFFF);
        let mut info = vec![kind_label(&e)];
        if !e.dir {
            info.push(fmt_size(e.size));
        }
        info.push(format!("modificado {}", fmt_date(to_local(e.modified), today).to_lowercase()));
        c.text(&info.join("  \u{00B7}  "), Style::new(13.0, Weight::Normal, Align::Center), R::new(card.x + 24.0, ty + 40.0, card.w - 48.0, 22.0), white(0xA6));
        c.unfade();
        c.unscale();
    }
}

/// A text box drawn in place (the rename): a field behind, the text, the caret.
fn draw_edit(c: &Canvas, tb: &TextBox, r: R, style: Style, caret_on: bool) {
    let f = R::new(r.x - 4.0, r.y + (r.h - 24.0) / 2.0, r.w + 4.0, 24.0);
    c.round(f, 6.0, 0xE0_2A2424);
    c.outline(f, 6.0, 0xFF7C_5CFF, 1.5);
    c.clip(f);
    let cx = ui::text_width(tb.before_caret(), style);
    let shift = (cx - f.w + 12.0).max(0.0);
    let tr = R::new(f.x + 4.0 - shift, f.y, f.w + shift + 400.0, f.h);
    if tb.all {
        c.round(R::new(tr.x, f.y + 3.0, ui::text_width(&tb.text, style), f.h - 6.0), 3.0, 0x667C_5CFF);
    }
    c.text(&tb.text, Style { align: Align::Left, ..style }, tr, 0xFFFF_FFFF);
    if caret_on && !tb.all {
        c.fill(R::new(tr.x + cx, f.y + 4.0, 1.5, f.h - 8.0), 0xFFFF_FFFF);
    }
    c.unclip();
}

// ------------------------------------------------------------------ messages

impl Panel for Explorer {
    fn msg(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_NCHITTEST => return Some(self.hit_nc(hwnd, lp)),
            WM_NCCALCSIZE if wp.0 != 0 => return Some(LRESULT(0)),
            WM_CLOSE => self.hide(),
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 != WA_INACTIVE && self.v.visible && self.v.rename.is_none() => {
                self.reload(); // back from another app: what it changed in the folder shows
                self.paint();
            }
            WM_SIZE => {
                self.win.resized((lp.0 & 0xFFFF) as i32, ((lp.0 >> 16) & 0xFFFF) as i32);
                self.paint();
                let m = max_scroll(&self.v);
                self.v.scroll = self.v.scroll.min(m);
                self.v.target = self.v.target.min(m);
            }
            WM_GETMINMAXINFO => {
                unsafe {
                    let m = &mut *(lp.0 as *mut MINMAXINFO);
                    m.ptMinTrackSize = POINT { x: (MIN_W * self.win.scale) as i32, y: (MIN_H * self.win.scale) as i32 };
                }
                return Some(LRESULT(0));
            }
            WM_DPICHANGED => {
                self.win.scale = (wp.0 & 0xFFFF) as f32 / 96.0;
                rf_glass::set_options(hwnd.0 as isize, glass(self.win.scale));
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                return Some(LRESULT(0));
            }
            WM_TIMER => match wp.0 {
                T_CARET => {
                    self.v.caret_on = !self.v.caret_on;
                    if self.v.typing || self.v.rename.is_some() {
                        self.paint();
                    }
                }
                T_STATUS => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), T_STATUS);
                    }
                    self.v.status = None;
                    self.paint();
                }
                _ => return None,
            },
            WM_THUMB => self.paint(),
            anim::WM_FRAME => {
                self.frame();
                return Some(LRESULT(0));
            }
            WM_CHAR => {
                let u = wp.0 as u16;
                let ch = if (0xD800..0xDC00).contains(&u) {
                    self.v.high = Some(u);
                    return Some(LRESULT(0));
                } else if let Some(h) = self.v.high.take() {
                    String::from_utf16_lossy(&[h, u])
                } else {
                    String::from_utf16_lossy(&[u])
                };
                self.on_char(&ch);
                return Some(LRESULT(0));
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if self.key(wp.0 as u16) {
                    return Some(LRESULT(0));
                }
                return None;
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
                if !self.v.ql_on {
                    self.v.target = (self.v.target - delta * 1.2).clamp(0.0, max_scroll(&self.v));
                    self.animate();
                }
                return Some(LRESULT(0));
            }
            WM_MOUSEMOVE => {
                let (x, y) = self.to_dip(lp);
                let h = if self.v.ql_on { None } else { self.item_under(x, y) };
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                unsafe {
                    let _ = TrackMouseEvent(&mut t);
                }
                self.set_hover(h);
            }
            WM_MOUSELEAVE => self.set_hover(None),
            WM_LBUTTONDOWN => {
                let (x, y) = self.to_dip(lp);
                self.click(x, y);
            }
            WM_RBUTTONUP => {
                let (x, y) = self.to_dip(lp);
                self.right_click(x, y);
            }
            WM_XBUTTONUP => {
                // the mouse's side buttons: back and forward
                if (wp.0 >> 16) & 0xFFFF == 1 { self.back() } else { self.forward() }
                self.paint();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, dir: bool, size: u64, modified: u64) -> Entry {
        Entry { name: name.into(), path: format!("C:\\t\\{name}"), dir, size, modified }
    }

    fn names(v: &[Entry]) -> Vec<&str> {
        v.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn names_sort_like_the_explorer() {
        assert_eq!(natural_cmp("foto 2", "foto 10"), Ordering::Less);
        assert_eq!(natural_cmp("Água", "abacate"), Ordering::Greater, "accents and case do not count");
        assert_eq!(natural_cmp("a", "A"), Ordering::Equal);
        assert_eq!(natural_cmp("x01", "x1"), Ordering::Greater, "same number: the longer spelling after");
        assert_eq!(natural_cmp("item", "item 1"), Ordering::Less);
        assert_eq!(natural_cmp("99999999999999999999b", "100000000000000000000a"), Ordering::Less, "numbers past u64 still compare");
    }

    #[test]
    fn folders_come_first_whatever_the_order() {
        let mut v = vec![e("b.txt", false, 10, 3), e("Zeta", true, 0, 1), e("a.png", false, 500, 2), e("alfa", true, 0, 9)];
        sort_entries(&mut v, SortKey::Name, true);
        assert_eq!(names(&v), ["alfa", "Zeta", "a.png", "b.txt"]);
        sort_entries(&mut v, SortKey::Name, false);
        assert_eq!(names(&v), ["Zeta", "alfa", "b.txt", "a.png"]);
        sort_entries(&mut v, SortKey::Size, false);
        assert_eq!(names(&v)[2..], ["a.png", "b.txt"]);
        sort_entries(&mut v, SortKey::Date, true);
        assert_eq!(names(&v), ["Zeta", "alfa", "a.png", "b.txt"]);
        sort_entries(&mut v, SortKey::Kind, true);
        assert_eq!(names(&v)[2..], ["b.txt", "a.png"], "Documento TXT before Imagem PNG");
    }

    #[test]
    fn the_filter_keeps_every_word_in_any_order() {
        let v = vec![e("Relatório Final.pdf", false, 1, 1), e("final", true, 0, 1), e("Foto.jpg", false, 1, 1)];
        assert_eq!(filter_view(&v, ""), [0, 1, 2]);
        assert_eq!(filter_view(&v, "FINAL"), [0, 1]);
        assert_eq!(filter_view(&v, "final relat"), [0]);
        assert_eq!(filter_view(&v, "relatorio"), [0], "no accents needed");
        assert!(filter_view(&v, "zzz").is_empty());
    }

    #[test]
    fn a_path_splits_into_its_crumbs() {
        let c = crumbs(r"C:\Users\Edu\Downloads");
        assert_eq!(c, [("C:".into(), r"C:\".into()), ("Users".into(), r"C:\Users".into()), ("Edu".into(), r"C:\Users\Edu".into()), ("Downloads".into(), r"C:\Users\Edu\Downloads".into())]);
        assert_eq!(crumbs(r"c:\"), [("C:".to_string(), r"C:\".to_string())]);
        assert_eq!(crumbs("d:/fotos/"), [("D:".to_string(), r"D:\".to_string()), ("fotos".to_string(), r"D:\fotos".to_string())]);
        let u = crumbs(r"\\nas\fotos\2024\ferias");
        assert_eq!(u[0], (r"\\nas\fotos".to_string(), r"\\nas\fotos\".to_string()));
        assert_eq!(u[2], ("ferias".to_string(), r"\\nas\fotos\2024\ferias".to_string()));
        assert_eq!(u.len(), 3);
        assert_eq!(crumbs(r"\\nas\fotos").len(), 1);
    }

    #[test]
    fn up_stops_at_the_root() {
        assert_eq!(parent_of(r"C:\Users\Edu").as_deref(), Some(r"C:\Users"));
        assert_eq!(parent_of(r"C:\Users").as_deref(), Some(r"C:\"));
        assert_eq!(parent_of(r"C:\"), None);
        assert_eq!(parent_of(r"\\nas\fotos\2024").as_deref(), Some(r"\\nas\fotos\"));
        assert_eq!(parent_of(r"\\nas\fotos"), None);
        assert_eq!(normalize("c:/a/b/"), r"C:\a\b");
        assert_eq!(normalize("c:"), r"C:\");
    }

    #[test]
    fn click_ctrl_and_shift_select_like_the_explorer() {
        let mut s = Sel::default();
        s.click(2, false, false);
        assert_eq!(s.set, BTreeSet::from([2]));
        s.click(5, false, true);
        assert_eq!(s.set, BTreeSet::from([2, 3, 4, 5]), "shift: from the anchor");
        s.click(0, false, true);
        assert_eq!(s.set, BTreeSet::from([0, 1, 2]), "the anchor stays where the plain click was");
        s.click(7, true, false);
        assert_eq!(s.set, BTreeSet::from([0, 1, 2, 7]));
        s.click(1, true, false);
        assert_eq!(s.set, BTreeSet::from([0, 2, 7]), "ctrl toggles");
        assert_eq!((s.anchor, s.cur), (Some(1), Some(1)));
        s.move_to(3, true);
        assert_eq!(s.set, BTreeSet::from([1, 2, 3]));
        s.move_to(4, false);
        assert_eq!(s.set, BTreeSet::from([4]));
        s.all(3);
        assert_eq!((s.set.len(), s.cur), (3, Some(2)));
        s.clear();
        assert!(s.set.is_empty() && s.cur.is_none());
    }

    #[test]
    fn keys_move_and_stop_at_the_ends() {
        assert_eq!(key_target(None, 5, 1), Some(0));
        assert_eq!(key_target(None, 5, -1), Some(4));
        assert_eq!(key_target(Some(4), 5, 1), Some(4));
        assert_eq!(key_target(Some(1), 5, -1_000_000), Some(0), "Home");
        assert_eq!(key_target(Some(1), 5, 1_000_000), Some(4), "End");
        assert_eq!(key_target(Some(0), 0, 1), None);
    }

    #[test]
    fn back_and_forward_are_two_stacks() {
        let mut n = Nav::default();
        n.went(""); // the first folder: nothing to go back to
        assert!(n.back.is_empty());
        n.went("A"); // A -> B
        n.went("B"); // B -> C
        assert_eq!(n.back, ["A", "B"]);
        n.went_back("C"); // C -> B
        assert_eq!((n.back.clone(), n.fwd.clone()), (vec!["A".to_string()], vec!["C".to_string()]));
        n.went_back("B"); // B -> A
        n.went_forward("A"); // A -> B
        assert_eq!((n.back.clone(), n.fwd.clone()), (vec!["A".to_string()], vec!["C".to_string()]));
        n.went("B"); // B -> D: forward is gone
        assert!(n.fwd.is_empty());
        assert_eq!(n.back, ["A", "B"]);
        n.went("B"); // the same folder twice is one step back
        assert_eq!(n.back, ["A", "B"]);
    }

    #[test]
    fn sizes_read_the_brazilian_way() {
        assert_eq!(fmt_size(0), "0 bytes");
        assert_eq!(fmt_size(1), "1 byte");
        assert_eq!(fmt_size(1023), "1023 bytes");
        assert_eq!(fmt_size(1024), "1 KB");
        assert_eq!(fmt_size(1536), "1,5 KB");
        assert_eq!(fmt_size(1_572_864), "1,5 MB");
        assert_eq!(fmt_size(12_900_000), "12,3 MB");
        assert_eq!(fmt_size(150 * 1024 * 1024 * 1024), "150 GB");
        assert_eq!(fmt_size(1023 * 1024 + 1000), "1 MB", "never \"1024 KB\"");
        assert_eq!(fmt_size(1023 * 1024), "1023 KB");
    }

    #[test]
    fn dates_say_today_and_yesterday() {
        let t = 134_420_763_000_000_000u64; // 2026-12-18 14:05
        let today = t / TICKS_PER_DAY;
        assert_eq!(today, 155_579);
        assert_eq!(fmt_date(t, today), "Hoje, 14:05");
        assert_eq!(fmt_date(134_419_734_000_000_000, today), "Ontem, 09:30");
        assert_eq!(fmt_date(133_855_492_200_000_000, today), "04/03/2025 08:07");
        assert_eq!(fmt_date(t, today - 3), "18/12/2026 14:05", "a clock behind: no \"Hoje\" for a future date");
        assert_eq!(fmt_date(0, today), "");
    }

    #[test]
    fn new_names_and_bad_names() {
        let taken = ["Nova pasta", "Nova pasta (2)"];
        assert_eq!(unique_name("Nova pasta", |n| taken.contains(&n)), "Nova pasta (3)");
        assert_eq!(unique_name("Outra", |n| taken.contains(&n)), "Outra");
        assert!(bad_name("ok.txt").is_none());
        assert!(bad_name("  ").is_some());
        assert!(bad_name("a/b").is_some());
        assert!(bad_name("a?").is_some());
        assert!(bad_name("fim.").is_some());
    }

    #[test]
    fn the_list_drops_columns_when_narrow_and_the_grid_wraps() {
        let k = |w: f32| columns(w).iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(k(800.0), [SortKey::Name, SortKey::Date, SortKey::Size, SortKey::Kind]);
        assert_eq!(k(500.0), [SortKey::Name, SortKey::Date, SortKey::Size]);
        assert_eq!(k(330.0), [SortKey::Name, SortKey::Size]);
        assert_eq!(k(200.0), [SortKey::Name]);
        let c = columns(800.0);
        assert_eq!(c.last().map(|l| l.1 + l.2), Some(800.0), "the columns fill the width");
        assert_eq!(grid_cols(CELL_W * 5.5), 5);
        assert_eq!(grid_cols(10.0), 1);
        let bw = CELL_W * 4.0;
        assert_eq!(item_pos(Mode::Grid, 5, bw), (CELL_W, CELL_H));
        assert_eq!(item_at(Mode::Grid, 10, bw, CELL_W * 1.5, CELL_H * 1.5), Some(5));
        assert_eq!(item_at(Mode::Grid, 5, bw, CELL_W * 1.5, CELL_H * 1.5), None, "past the last item");
        assert_eq!(item_at(Mode::List, 3, bw, 10.0, ROW * 2.5), Some(2));
        assert_eq!(content_h(Mode::Grid, 9, bw), CELL_H * 3.0);
        let g = geo(980.0, 620.0, Mode::List);
        assert!(g.path.right() < g.field.x && g.field.right() < g.list_btn.x && g.grid_btn.right() < g.close.x);
        assert!(g.body.y >= g.head.bottom() && g.body.bottom() <= g.foot_line);
    }

    #[test]
    fn kinds_have_names() {
        assert_eq!(kind_label(&e("x", true, 0, 0)), "Pasta");
        let f = |p: &str| Entry { name: p.into(), path: format!("C:\\{p}"), ..Default::default() };
        assert_eq!(kind_label(&f("a.PNG")), "Imagem PNG");
        assert_eq!(kind_label(&f("a.pdf")), "Documento PDF");
        assert_eq!(kind_label(&f("a.zip")), "Arquivo ZIP");
        assert_eq!(kind_label(&f("LEIAME")), "Arquivo");
        assert_eq!(kind_label(&f("a.lnk")), "Atalho");
    }
}
