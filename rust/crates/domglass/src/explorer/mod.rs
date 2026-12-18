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

mod ops;
mod preview;
mod shell;

pub use shell::{folder_arg, menu_msg};

/// Folders open in DomGlass (read from the registry at start, kept in step by [`set_default_explorer`]): the Win+E hook reads it on
/// every key, so it must not touch the registry there.
pub static FOLDERS_HERE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn is_default_explorer() -> bool {
    let on = shell::is_default();
    FOLDERS_HERE.store(on, AtomicOrdering::Relaxed);
    on
}

/// Folders (and Win+E) open in DomGlass, or in the Windows Explorer again. False when the registry refused.
pub fn set_default_explorer(on: bool) -> bool {
    let ok = shell::set_default(on);
    if is_default_explorer() {
        crate::winkey::start(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }); // Win+E, now (called on the UI thread)
    }
    log::info!("explorer: folders open in {} ({})", if FOLDERS_HERE.load(AtomicOrdering::Relaxed) { "DomGlass" } else { "the Windows Explorer" }, if ok { "ok" } else { "failed" });
    ok
}

use crate::anim::{self, Clock, Spring};
use crate::icons::Px;
use crate::lucide::Icon;
use crate::search::{self, Kind};
use crate::ui::{self, Align, Argb, Canvas, Panel, R, Style, TextBox, Weight, Win, white};

const RADIUS: f32 = 26.0;
/// The same smoky glass as the search.
const SMOKE: Argb = 0x8C1E_1818;
const SIDE_W: f32 = 212.0;
/// the tab strip, then the toolbar
const TAB_H: f32 = 40.0;
const TOOL_H: f32 = 50.0;
const TOP_H: f32 = TAB_H + TOOL_H;
/// a pane's own title row when the tab is split
const PANE_H: f32 = 28.0;
const WIN_BTN: f32 = 40.0;
const TAB_W: f32 = 200.0;
const PREVIEW_W: f32 = 300.0;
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

#[derive(Clone, Copy, Debug, Default)]
pub struct Geo {
    pub side: R,
    /// the tab strip (between the sidebar and the window buttons) and its "+"
    pub tabs: R,
    pub min: R,
    pub max: R,
    pub close: R,
    pub back: R,
    pub fwd: R,
    pub up: R,
    pub path: R,
    pub field: R,
    pub list_btn: R,
    pub grid_btn: R,
    pub split_btn: R,
    pub preview_btn: R,
    /// where the panes go, side by side when split
    pub panes: R,
    /// the preview column (0 wide when off)
    pub preview: R,
    pub foot_line: f32,
}

/// The window's layout, `preview_w` the preview column's width now (it animates open).
pub fn geo(w: f32, h: f32, preview_w: f32) -> Geo {
    let x0 = SIDE_W;
    let wb = |n: f32| R::new(w - 10.0 - WIN_BTN * n, 6.0, WIN_BTN, 28.0);
    let (close, max, min) = (wb(1.0), wb(2.0), wb(3.0));
    let tabs = R::new(x0 + 10.0, 4.0, (min.x - 8.0 - x0 - 10.0).max(0.0), TAB_H - 6.0);
    let y = TAB_H + 10.0;
    let preview_btn = R::new(w - 16.0 - 30.0, y, 30.0, 30.0);
    let split_btn = R::new(preview_btn.x - 32.0, y, 30.0, 30.0);
    let grid_btn = R::new(split_btn.x - 14.0 - 30.0, y, 30.0, 30.0);
    let list_btn = R::new(grid_btn.x - 32.0, y, 30.0, 30.0);
    let fw = ((w - x0) * 0.26).clamp(130.0, 230.0);
    let field = R::new(list_btn.x - 12.0 - fw, y - 1.0, fw, 32.0);
    let back = R::new(x0 + 14.0, y, 30.0, 30.0);
    let fwd = R::new(back.right() + 2.0, y, 30.0, 30.0);
    let up = R::new(fwd.right() + 2.0, y, 30.0, 30.0);
    let path = R::new(up.right() + 10.0, y - 1.0, (field.x - 12.0 - up.right() - 10.0).max(0.0), 32.0);
    let foot_line = h - FOOT_H;
    let pw = preview_w.min((w - x0 - 200.0).max(0.0));
    let panes = R::new(x0 + 1.0, TOP_H, (w - x0 - 1.0 - pw).max(0.0), (foot_line - TOP_H).max(0.0));
    let preview = R::new(panes.right(), TOP_H, pw, panes.h);
    Geo { side: R::new(0.0, 0.0, x0, h), tabs, min, max, close, back, fwd, up, path, field, list_btn, grid_btn, split_btn, preview_btn, panes, preview, foot_line }
}

/// The `n` panes of a tab side by side in `area` (1 DIP apart, for the divider).
pub fn pane_areas(area: R, n: usize) -> Vec<R> {
    let n = n.max(1);
    let w = (area.w - (n - 1) as f32) / n as f32;
    (0..n).map(|i| R::new(area.x + i as f32 * (w + 1.0), area.y, w, area.h)).collect()
}

/// Inside one pane's area: its label (split only, the folder's name), the column titles (list mode) and the items.
pub fn pane_parts(area: R, mode: Mode, labeled: bool) -> (R, R, R) {
    let label = R::new(area.x, area.y, area.w, if labeled { PANE_H } else { 0.0 });
    let head = R::new(area.x + 8.0, label.bottom(), (area.w - 16.0).max(0.0), if mode == Mode::List { HEAD_H } else { 0.0 });
    let top = head.bottom() + if mode == Mode::List { 0.0 } else { 6.0 };
    let body = R::new(area.x + 8.0, top, (area.w - 16.0).max(0.0), (area.bottom() - top - 4.0).max(0.0));
    (label, head, body)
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

pub(crate) fn known(id: &windows::core::GUID) -> Option<String> {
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

/// SHFileOperation, the shell's own delete (to the Recycle Bin, with its confirmation when the bin cannot take it; copy and move
/// are ours, see `ops`). Ok(true) = done,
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

const FO_DELETE: u32 = 3;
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
static WORKER: OnceLock<Mutex<Sender<(String, u32, u64, isize)>>> = OnceLock::new();

fn ready() -> std::sync::MutexGuard<'static, Option<HashMap<String, Option<Arc<Px>>>>> {
    READY.lock().unwrap_or_else(|p| p.into_inner())
}

/// The key of a picture in the caches: the path and the size asked for.
fn thumb_key(path: &str, px: u32) -> String {
    format!("{path}\u{1}{px}")
}

fn ask_thumb(path: &str, px: u32, hwnd: HWND) {
    let tx = WORKER.get_or_init(|| {
        let (tx, rx) = channel::<(String, u32, u64, isize)>();
        let _ = std::thread::Builder::new().name("DomGlass.Thumbs".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            }
            while let Ok((path, px, generation, hwnd)) = rx.recv() {
                if generation != GEN.load(AtomicOrdering::Relaxed) {
                    continue;
                }
                let pic = crate::icons::thumbnail(&path, px).map(Arc::new);
                ready().get_or_insert_with(HashMap::new).insert(thumb_key(&path, px), pic);
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_THUMB, WPARAM(0), LPARAM(0));
                }
            }
        });
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap_or_else(|p| p.into_inner()).send((path.to_string(), px, GEN.load(AtomicOrdering::Relaxed), hwnd.0 as isize));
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

/// One folder on screen: its entries, selection, history, filter and scroll. A tab holds one, or two side by side (split).
struct Pane {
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
    col_rects: Vec<(R, SortKey)>,
    /// where the pane is drawn (set by the last paint): its column titles and its items
    head: R,
    body: R,
    /// representative file per extension for the type icons (one shell icon per type, not per file)
    reps: HashMap<String, String>,
    scroll: f32,
    target: f32,
    hover: Option<usize>,
    hover_a: Spring,
    fading: Option<usize>,
    fade_a: Spring,
    /// -1..1: the folder's content slides in from that side while it fades in
    slide: Spring,
    last_click: (Instant, Option<usize>),
    free: String,
}

impl Default for Pane {
    fn default() -> Self {
        Pane {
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
            col_rects: Vec::new(),
            head: R::default(),
            body: R::default(),
            reps: HashMap::new(),
            scroll: 0.0,
            target: 0.0,
            hover: None,
            hover_a: Spring::new(0.0, anim::SNAPPY),
            fading: None,
            fade_a: Spring::new(0.0, anim::SNAPPY),
            slide: Spring::new(0.0, anim::SNAPPY),
            last_click: (Instant::now(), None),
            free: String::new(),
        }
    }
}

impl Pane {
    /// One frame of its springs and scroll glide; true while something still moves.
    fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for s in [&mut self.slide, &mut self.hover_a, &mut self.fade_a] {
            moving |= s.step(dt);
        }
        if self.scroll != self.target {
            self.scroll = ui::glide(self.scroll, self.target, dt);
            moving = true;
        }
        if self.fade_a.pos <= 0.01 {
            self.fading = None;
        }
        moving
    }

    /// The tab's title: the folder's name.
    fn title(&self) -> String {
        crumbs(&self.cur).last().map_or_else(|| "Arquivos".to_string(), |c| c.0.clone())
    }
}

/// A tab: one pane, or two side by side. `focus` is the one the keyboard and the toolbar act on.
struct Tab {
    panes: Vec<Pane>,
    focus: usize,
}

/// Everything but the window, so the drawing (a closure on the window) can borrow it whole. The focused pane of the active tab
/// lives in `p` (so the code reaches its fields directly); its slot in `tabs` holds an empty stand-in until the focus moves.
struct View {
    hwnd: HWND,
    p: Pane,
    tabs: Vec<Tab>,
    tab: usize,
    caret_on: bool,
    high: Option<u16>,
    status: Option<String>,
    places: Vec<Side>,
    place_rects: Vec<(R, String)>,
    crumb_rects: Vec<(R, String)>,
    /// tab strip: (rect, tab) for the tab, (rect, tab) for its close cross
    tab_rects: Vec<(R, usize)>,
    tab_x_rects: Vec<(R, usize)>,
    /// each pane's whole area in the active tab (clicks in the other one move the focus there)
    pane_rects: Vec<R>,
    geo: Geo,
    icons: HashMap<(String, u32), Option<ID2D1Bitmap1>>,
    thumbs: HashMap<String, Option<ID2D1Bitmap1>>,
    asked: std::collections::HashSet<String>,
    pill_y: Spring,
    pill_h: Spring,
    pill_a: Spring,
    ql: Spring,
    ql_on: bool,
    ql_img: Option<(String, Option<(ID2D1Bitmap1, f32, f32)>)>,
    /// the preview column at the right: on/off and its width (0..1, animated)
    preview_on: bool,
    preview_a: Spring,
    preview: preview::Cache,
    /// maximized: the window's rectangle before, to come back to
    restore: Option<RECT>,
    /// the left button went down on an item here (DIP): moving far enough from it starts a drag
    press: Option<(f32, f32)>,
    /// something is dragged over this place, which takes it
    drop_hot: Option<R>,
    clock: Clock,
    visible: bool,
}

impl View {
    /// The pane at `(tab, slot)`: the live focused one, or the stored one.
    fn pane(&self, tab: usize, slot: usize) -> &Pane {
        if tab == self.tab && slot == self.tabs[tab].focus { &self.p } else { &self.tabs[tab].panes[slot] }
    }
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

/// The window, while it is on screen: the dock shows it under the Windows Explorer's icon (it is ours, so the window list skips it).
pub fn window() -> Option<HWND> {
    INSTANCE.with_borrow(|i| i.as_ref().and_then(|rc| rc.try_borrow().ok().filter(|e| e.v.visible).map(|e| e.v.hwnd)))
}

/// `explorer.exe` (the Windows Explorer's path, as the dock and the pins name it).
pub fn is_windows_explorer(exe: &str) -> bool {
    exe.rsplit(['\\', '/']).next().is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"))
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
            let start = if e.v.p.cur.is_empty() { known(&windows::Win32::UI::Shell::FOLDERID_Profile).unwrap_or_else(|| "C:\\".into()) } else { e.v.p.cur.clone() };
            e.show_at(&start, None);
        }
    }
}

/// Screenshots without touching the mouse or the keyboard (debug builds only): the test instance is started with
/// `DOMGLASS_EXPLORER_DEMO=<folder>|<step>` and `--open explorer` shows that state. Steps: `grid`, `ql` (Quick Look on the first
/// picture), `slide` (the transition into the first subfolder, held at its middle), `menu` (the context menu of the first item),
/// `tabs` (three tabs), `split` (the folder and its parent side by side), `preview` (the preview column on a picture or a text),
/// `max` (maximized), `all` (split, two tabs and the preview).
#[cfg(debug_assertions)]
fn demo(e: &mut Explorer) -> bool {
    let Ok(d) = std::env::var("DOMGLASS_EXPLORER_DEMO") else { return false };
    let (dir, step) = d.split_once('|').unwrap_or((d.as_str(), ""));
    e.show_at(dir, None);
    match step {
        "grid" => e.set_mode(Mode::Grid),
        "ql" => {
            let v = &mut e.v;
            if let Some(p) = v.p.view.iter().position(|&i| search::kind_of(&v.p.all[i].path, v.p.all[i].dir) == Kind::Image) {
                v.p.sel.only(p);
                e.toggle_ql();
            }
        }
        "slide" => {
            if let Some(d) = e.v.p.all.iter().find(|x| x.dir).map(|x| x.path.clone()) {
                e.go(&d, How::Go);
                e.v.p.slide.snap(0.45);
                e.v.p.slide.to(0.45);
            }
        }
        "tabs" => {
            let d = known(&windows::Win32::UI::Shell::FOLDERID_Downloads).unwrap_or_else(|| "C:\\".into());
            e.new_tab(&d);
            e.new_tab("C:\\");
            e.focus(1, 0);
        }
        "split" | "all" => {
            e.toggle_split();
            if let Some(p) = parent_of(dir) {
                e.go(&p, How::Go);
            }
            if step == "all" {
                let d = known(&windows::Win32::UI::Shell::FOLDERID_Downloads).unwrap_or_else(|| "C:\\".into());
                e.new_tab(&d);
                e.focus(0, 0);
                e.toggle_preview();
                e.v.preview_a.snap(1.0);
                if let Some(p) = e.v.p.view.iter().position(|&i| !e.v.p.all[i].dir) {
                    e.v.p.sel.only(p);
                }
            }
        }
        "preview" => {
            e.toggle_preview();
            e.v.preview_a.snap(1.0);
            let v = &mut e.v.p;
            let pick = v.view.iter().position(|&i| search::kind_of(&v.all[i].path, v.all[i].dir) == Kind::Image).or_else(|| v.view.iter().position(|&i| preview::is_text(&v.all[i].path)));
            if let Some(p) = pick {
                v.sel.only(p);
            }
        }
        "max" => e.toggle_max(),
        "menu" => {
            e.v.p.sel.only(0);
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

/// Runs `f` on the explorer when it is free (not in the middle of another of its messages).
fn with(f: impl FnOnce(&mut Explorer)) {
    if let Some(rc) = INSTANCE.with_borrow(|i| i.clone())
        && let Ok(mut e) = rc.try_borrow_mut()
    {
        f(&mut e);
    }
}

/// A pane that is not the live one reads its folder again, keeping what was selected.
fn refresh(p: &mut Pane) {
    let Ok(mut all) = list_dir(&p.cur) else { return };
    let keep: Vec<String> = p.sel.set.iter().filter_map(|&i| p.view.get(i)).map(|&i| p.all[i].path.clone()).collect();
    sort_entries(&mut all, p.sort.0, p.sort.1);
    p.reps.clear();
    for e in &all {
        let ext = e.ext();
        if !e.dir && !OWN_ICON.contains(&ext.as_str()) {
            p.reps.entry(ext).or_insert_with(|| e.path.clone());
        }
    }
    p.all = all;
    p.view = filter_view(&p.all, &p.tb.text);
    p.sel.clear();
    for (pos, &i) in p.view.iter().enumerate() {
        if keep.iter().any(|k| k == &p.all[i].path) {
            p.sel.set.insert(pos);
            p.sel.cur = Some(pos);
            p.sel.anchor.get_or_insert(pos);
        }
    }
    p.free = free_space(&p.cur);
    p.scroll = p.scroll.min(max_scroll(p));
    p.target = p.target.min(max_scroll(p));
}

// ------------------------------------------------------------------ dropping into the window

/// The folder a drop at window point (DIP) goes into, and the rectangle to light up: a tab, a place in the sidebar, a folder
/// item, or the pane's own folder.
fn drop_target(e: &Explorer, x: f32, y: f32) -> Option<(String, R)> {
    let v = &e.v;
    if let Some(&(r, t)) = v.tab_rects.iter().find(|r| r.0.contains(x, y) && r.1 != usize::MAX) {
        return Some((v.pane(t, v.tabs[t].focus).cur.clone(), r));
    }
    if let Some((r, p)) = v.place_rects.iter().find(|r| r.0.contains(x, y)) {
        return Some((p.clone(), *r));
    }
    let slot = e.slot_at(x, y)?;
    let pane = v.pane(v.tab, slot);
    if pane.cur.is_empty() {
        return None;
    }
    let b = pane.body;
    if b.contains(x, y)
        && let Some(pos) = item_at(pane.mode, pane.view.len(), b.w, x - b.x, y - b.y + pane.scroll)
        && let Some(&i) = pane.view.get(pos)
        && pane.all[i].dir
    {
        let (ix, iy) = item_pos(pane.mode, pos, b.w);
        let (iw, ih) = item_size(pane.mode, b.w);
        return Some((pane.all[i].path.clone(), R::new(b.x + ix, b.y + iy - pane.scroll, iw, ih)));
    }
    Some((pane.cur.clone(), v.pane_rects[slot].inset(3.0)))
}

fn screen_to_dip(e: &Explorer, pt: POINT) -> (f32, f32) {
    let mut p = pt;
    unsafe {
        let _ = ScreenToClient(e.v.hwnd, &mut p);
    }
    (p.x as f32 / e.win.scale, p.y as f32 / e.win.scale)
}

use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_MOVE as OLE_MOVE, DROPEFFECT_NONE};

fn drag_over(_: HWND, files: &[String], pt: POINT, keys: windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS) -> DROPEFFECT {
    let mut out = DROPEFFECT_NONE;
    with(|e| {
        let (x, y) = screen_to_dip(e, pt);
        let hit = drop_target(e, x, y);
        // MK_CONTROL 0x8, MK_SHIFT 0x4
        out = hit.as_ref().map_or(DROPEFFECT_NONE, |(dest, _)| shell::effect_for(files, dest, keys.0 & 0x8 != 0, keys.0 & 0x4 != 0));
        let hot = hit.filter(|_| out != DROPEFFECT_NONE).map(|h| h.1);
        if hot != e.v.drop_hot {
            e.v.drop_hot = hot;
            e.paint();
        }
    });
    out
}

fn drag_left(_: HWND) {
    with(|e| {
        if e.v.drop_hot.take().is_some() {
            e.paint();
        }
    });
}

fn dropped(hwnd: HWND, files: Vec<String>, pt: POINT, effect: DROPEFFECT) {
    let mut dest = None;
    with(|e| {
        let (x, y) = screen_to_dip(e, pt);
        dest = drop_target(e, x, y).map(|d| d.0);
    });
    let Some(dest) = dest else { return };
    let moving = effect == OLE_MOVE;
    // after the drag loop has let go of the source: the conflict question is a modal menu of its own
    ui::defer(hwnd, move || when_free(move |e| {
        e.transfer(files, &dest, moving);
    }));
}

/// Win+E: the user's folder, in a new tab when the window is open (the Windows Explorer opens a new window each time).
pub fn open_new() {
    when_free(|e| {
        let home = known(&windows::Win32::UI::Shell::FOLDERID_Profile).unwrap_or_else(|| "C:\\".into());
        if e.v.visible {
            e.new_tab(&home);
            ui::force_foreground(e.v.hwnd);
        } else {
            e.show_at(&home, None);
        }
    });
}

/// `--open-folder <path>` (folders opening in DomGlass): the folder in the window, in a new tab when it is already open.
pub fn open_folder(path: &str) {
    let path = path.to_string();
    when_free(move |e| e.show_at(&path, None));
}

/// Runs `f` on the window now, or (it is in a modal loop: a menu, a question) as soon as it is free: a folder sent by another app
/// or a drop must not be lost because a menu was open.
fn when_free(f: impl FnOnce(&mut Explorer) + 'static) {
    let Some(rc) = instance() else { return };
    let Ok(mut e) = rc.try_borrow_mut() else {
        ui::later(move || when_free(f));
        return;
    };
    f(&mut e);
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
            shell::revoke_drop(e.v.hwnd);
            rf_glass::detach(e.v.hwnd.0 as isize);
            ui::unregister_panel(e.v.hwnd);
            unsafe {
                let _ = DestroyWindow(e.v.hwnd);
            }
        }
    });
}

fn glass(scale: f32, radius: f32) -> GlassOptions {
    GlassOptions { radius_px: Some(radius * scale), cut_corners: radius > 0.0, ..GlassOptions::window(true) }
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
            p: Pane::default(),
            tabs: vec![Tab { panes: vec![Pane::default()], focus: 0 }],
            tab: 0,
            caret_on: true,
            high: None,
            status: None,
            places: Vec::new(),
            place_rects: Vec::new(),
            crumb_rects: Vec::new(),
            tab_rects: Vec::new(),
            tab_x_rects: Vec::new(),
            pane_rects: Vec::new(),
            geo: geo(980.0, 620.0, 0.0),
            icons: HashMap::new(),
            thumbs: HashMap::new(),
            asked: Default::default(),
            pill_y: Spring::new(0.0, anim::SNAPPY),
            pill_h: Spring::new(SIDE_ROW, anim::SNAPPY),
            pill_a: Spring::new(0.0, anim::SNAPPY),
            ql: Spring::new(0.0, anim::SNAPPY),
            ql_on: false,
            ql_img: None,
            preview_on: false,
            preview_a: Spring::new(0.0, anim::SNAPPY),
            preview: preview::Cache::default(),
            restore: None,
            press: None,
            drop_hot: None,
            clock: Clock::new(),
            visible: false,
        };
        let rc = Rc::new(RefCell::new(Explorer { win, v }));
        shell::register_drop(hwnd, drag_over, dropped, drag_left);
        ui::register_panel(hwnd, rc.clone());
        if !rf_glass::attach_with(hwnd.0 as isize, glass(1.0, RADIUS)) {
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
            rf_glass::set_options(self.v.hwnd.0 as isize, glass(mon.scale, RADIUS));
            unsafe {
                let _ = SetWindowPos(self.v.hwnd, Some(HWND_TOP), mon.work.left + (ww - w) / 2, mon.work.top + (wh - h) / 2, w, h, SWP_NOACTIVATE);
            }
            self.win.resized(w, h);
            self.v.places = places();
        }
        let target = normalize(path);
        if first {
            // a fresh start: one tab, no "back" into the folders of the last time; the list or grid choice stays
            let mode = self.v.p.mode;
            self.v.p = Pane { mode, ..Pane::default() };
            self.v.tabs = vec![Tab { panes: vec![Pane::default()], focus: 0 }];
            self.v.tab = 0;
            self.v.restore = None;
        } else if !target.eq_ignore_ascii_case(&self.v.p.cur) {
            // already open somewhere else: the folder comes in a tab of its own, like a second Explorer window would
            self.new_tab(&target);
            if let Some(name) = select {
                self.select_name(name);
            }
            ui::force_foreground(self.v.hwnd);
            self.paint();
            return;
        }
        if (target != self.v.p.cur || first) && !self.go(&target, How::Go) && self.v.p.cur.is_empty() {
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
            crate::pop::show(self.v.hwnd, &self.win.gfx.visual, &self.win.gfx.dcomp, glass(self.win.scale, self.v.radius()), crate::pop::DIALOG);
            rf_glass::shown(self.v.hwnd.0 as isize);
        }
        // the demo runs on the test monitor while Eduardo types on the other one: it must not take his keys
        if !(cfg!(debug_assertions) && std::env::var_os("DOMGLASS_EXPLORER_DEMO").is_some()) {
            ui::force_foreground(self.v.hwnd);
        }
        self.paint();
    }

    fn hide(&mut self) {
        if !self.v.visible {
            return;
        }
        self.v.visible = false;
        self.v.ql_on = false;
        self.v.ql.snap(0.0);
        self.v.p.rename = None;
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

    // -------------------------------------------------------------- tabs, panes and the window's buttons

    /// The live pane goes back to its slot (the slot's stand-in comes out); `unstash` is the reverse.
    fn stash(&mut self) {
        let v = &mut self.v;
        let f = v.tabs[v.tab].focus;
        std::mem::swap(&mut v.p, &mut v.tabs[v.tab].panes[f]);
    }

    fn unstash(&mut self) {
        self.stash();
    }

    /// Moves the keyboard to pane `slot` of tab `tab`.
    fn focus(&mut self, tab: usize, slot: usize) {
        if tab >= self.v.tabs.len() || slot >= self.v.tabs[tab].panes.len() || (tab == self.v.tab && slot == self.v.tabs[tab].focus) {
            return;
        }
        let other_tab = tab != self.v.tab;
        self.commit_rename();
        self.stash();
        self.v.tab = tab;
        self.v.tabs[tab].focus = slot;
        self.unstash();
        if self.v.ql_on {
            self.toggle_ql();
        }
        self.after_focus(other_tab);
    }

    /// The window follows the focused pane: its title, the sidebar's pill, the preview.
    fn after_focus(&mut self, slide: bool) {
        let title = self.v.p.title();
        unsafe {
            let _ = SetWindowTextW(self.v.hwnd, &HSTRING::from(title));
        }
        if slide {
            self.v.p.slide.snap(0.25);
            self.v.p.slide.to(0.0);
        }
        self.aim_pill();
        self.paint();
    }

    /// Ctrl+T, the "+" and the middle click: `path` in a new tab right after the active one.
    fn new_tab(&mut self, path: &str) {
        self.commit_rename();
        let mode = self.v.p.mode;
        self.stash();
        let at = self.v.tab + 1;
        self.v.tabs.insert(at, Tab { panes: vec![Pane { mode, ..Pane::default() }], focus: 0 });
        self.v.tab = at;
        self.unstash();
        if !self.go(path, How::Go) {
            let home = known(&windows::Win32::UI::Shell::FOLDERID_Profile).unwrap_or_else(|| "C:\\".into());
            self.go(&home, How::Go);
        }
        self.after_focus(true);
    }

    /// Closes tab `t`; the last one closes the window.
    fn close_tab(&mut self, t: usize) {
        if self.v.tabs.len() <= 1 {
            self.hide();
            return;
        }
        self.commit_rename();
        self.stash();
        self.v.tabs.remove(t);
        if self.v.tab > t || self.v.tab >= self.v.tabs.len() {
            self.v.tab = self.v.tab.saturating_sub(1);
        }
        self.unstash();
        self.after_focus(true);
    }

    fn cycle_tab(&mut self, d: i32) {
        let n = self.v.tabs.len() as i32;
        if n > 1 {
            let t = (self.v.tab as i32 + d).rem_euclid(n) as usize;
            let slot = self.v.tabs[t].focus;
            self.focus(t, slot);
        }
    }

    /// One pane or two side by side. Splitting opens the same folder on the right; unsplitting keeps the focused one.
    fn toggle_split(&mut self) {
        self.commit_rename();
        let t = self.v.tab;
        if self.v.tabs[t].panes.len() > 1 {
            self.stash();
            let keep = self.v.tabs[t].focus;
            let pane = self.v.tabs[t].panes.swap_remove(keep);
            self.v.tabs[t].panes = vec![pane];
            self.v.tabs[t].focus = 0;
            self.unstash();
            self.after_focus(false);
        } else {
            let (cur, mode) = (self.v.p.cur.clone(), self.v.p.mode);
            self.stash();
            self.v.tabs[t].panes.push(Pane { mode, ..Pane::default() });
            self.v.tabs[t].focus = 1;
            self.unstash();
            self.go(&cur, How::Go);
            self.after_focus(true);
        }
    }

    /// The other pane of a split tab, if any.
    fn other_slot(&self) -> Option<usize> {
        let t = &self.v.tabs[self.v.tab];
        (t.panes.len() > 1).then_some(1 - t.focus)
    }

    fn toggle_preview(&mut self) {
        self.v.preview_on = !self.v.preview_on;
        self.v.preview_a.to(if self.v.preview_on { 1.0 } else { 0.0 });
        self.animate();
    }

    fn minimize(&mut self) {
        self.commit_rename();
        unsafe {
            let _ = ShowWindow(self.v.hwnd, SW_MINIMIZE);
        }
    }

    /// Fills the monitor's work area (square corners), or goes back to where it was.
    fn toggle_max(&mut self) {
        let hwnd = self.v.hwnd;
        match self.v.restore.take() {
            Some(r) => unsafe {
                rf_glass::set_options(hwnd.0 as isize, glass(self.win.scale, RADIUS));
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            },
            None => {
                let Some(mon) = ui::monitor_of(hwnd) else { return };
                let mut r = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut r);
                }
                self.v.restore = Some(r);
                let mut w = mon.work;
                // the shell does not always take the bar's strip out of the work area (seen with our tray host): never under the bar
                let f = mon.full;
                w.top = w.top.max(crate::logic::top_strip(crate::logic::Rect { l: f.left, t: f.top, r: f.right, b: f.bottom }, mon.scale).b);
                unsafe {
                    rf_glass::set_options(hwnd.0 as isize, glass(self.win.scale, 0.0));
                    let _ = SetWindowPos(hwnd, None, w.left, w.top, w.right - w.left, w.bottom - w.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
        }
        // SetWindowPos sent WM_SIZE while this panel was borrowed, so it never got here: take the new size by hand
        self.fit_client();
    }

    /// The surface follows the client size and paints; then (the layout is new) the scroll stays inside the list.
    fn fit_client(&mut self) {
        let mut c = RECT::default();
        unsafe {
            let _ = GetClientRect(self.v.hwnd, &mut c);
        }
        self.win.resized(c.right - c.left, c.bottom - c.top);
        self.paint();
        let m = max_scroll(&self.v.p);
        self.v.p.scroll = self.v.p.scroll.min(m);
        self.v.p.target = self.v.p.target.min(m);
    }

    fn save_layout(&self) {
        if self.v.restore.is_some() {
            return; // maximized: the size to keep is the one it comes back to
        }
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
        let came_from = v.p.cur.clone();
        match how {
            How::Go | How::Up => v.p.nav.went(&came_from),
            How::Back => v.p.nav.went_back(&came_from),
            How::Forward => v.p.nav.went_forward(&came_from),
            How::Reload => {}
        }
        let keep: Vec<String> = if how == How::Reload { v.p.sel.set.iter().filter_map(|&i| v.p.view.get(i)).map(|&i| v.p.all[i].path.clone()).collect() } else { Vec::new() };
        // the recent items read best newest first
        let recent = recent_dir().is_some_and(|r| r.eq_ignore_ascii_case(&path));
        if how != How::Reload {
            if recent {
                v.p.sort = (SortKey::Date, false);
            } else if v.p.sort == (SortKey::Date, false) && recent_dir().is_some_and(|r| r.eq_ignore_ascii_case(&came_from)) {
                v.p.sort = (SortKey::Name, true);
            }
        }
        sort_entries(&mut all, v.p.sort.0, v.p.sort.1);
        v.p.reps.clear();
        for e in &all {
            let ext = e.ext();
            if !e.dir && !OWN_ICON.contains(&ext.as_str()) {
                v.p.reps.entry(ext).or_insert_with(|| e.path.clone());
            }
        }
        v.p.all = all;
        v.p.cur = path.clone();
        v.p.rename = None;
        if how != How::Reload {
            v.p.tb.clear();
            v.p.typing = false;
            v.p.scroll = 0.0;
            v.p.target = 0.0;
            v.p.hover = None;
            v.p.fading = None;
            new_folder_generation();
            v.thumbs.clear();
            v.asked.clear();
            // forward slides in from the right, back from the left
            let from = if matches!(how, How::Back | How::Up) { -1.0 } else { 1.0 };
            if v.visible {
                v.p.slide.snap(from);
                v.p.slide.to(0.0);
                self.animate();
            }
        }
        let v = &mut self.v;
        v.p.view = filter_view(&v.p.all, &v.p.tb.text);
        v.p.sel.clear();
        if how == How::Reload {
            for (pos, &i) in v.p.view.iter().enumerate() {
                if keep.iter().any(|k| k == &v.p.all[i].path) {
                    v.p.sel.set.insert(pos);
                    v.p.sel.cur = Some(pos);
                    v.p.sel.anchor.get_or_insert(pos);
                }
            }
        } else if how == How::Up && let Some(pos) = v.p.view.iter().position(|&i| v.p.all[i].path.eq_ignore_ascii_case(&came_from)) {
            v.p.sel.only(pos); // back up: the folder we came out of is selected
            self.scroll_to_sel();
        }
        let v = &mut self.v;
        v.p.free = free_space(&path);
        let title = crumbs(&path).last().map_or("Arquivos".to_string(), |c| c.0.clone());
        unsafe {
            let _ = SetWindowTextW(v.hwnd, &HSTRING::from(title));
        }
        self.aim_pill();
        true
    }

    fn up(&mut self) {
        if let Some(p) = parent_of(&self.v.p.cur) {
            self.go(&p, How::Up);
        }
    }

    fn back(&mut self) {
        if let Some(p) = self.v.p.nav.back.last().cloned() {
            self.go(&p, How::Back);
        }
    }

    fn forward(&mut self) {
        if let Some(p) = self.v.p.nav.fwd.last().cloned() {
            self.go(&p, How::Forward);
        }
    }

    fn reload(&mut self) {
        let cur = self.v.p.cur.clone();
        if !cur.is_empty() {
            self.go(&cur, How::Reload);
        }
    }

    fn select_name(&mut self, name: &str) {
        let v = &mut self.v;
        if let Some(pos) = v.p.view.iter().position(|&i| Path::new(&v.p.all[i].path).file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))) {
            v.p.sel.only(pos);
            self.scroll_to_sel();
        }
    }

    /// Opens the entry: a folder (or a shortcut to one) here, anything else with its app.
    fn open_entry(&mut self, i: usize) {
        let Some(e) = self.v.p.all.get(i).cloned() else { return };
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
        let picked: Vec<usize> = v.p.sel.set.iter().filter_map(|&p| v.p.view.get(p).copied()).collect();
        let Some(&first) = v.p.sel.cur.and_then(|c| v.p.view.get(c)).or(picked.first()) else { return };
        if v.p.all[first].dir || picked.len() == 1 {
            self.open_entry(first);
            return;
        }
        for i in picked {
            if !self.v.p.all[i].dir {
                self.open_entry(i);
            }
        }
    }

    // -------------------------------------------------------------- selection and scrolling

    fn selected_paths(&self) -> Vec<String> {
        self.v.p.sel.set.iter().filter_map(|&p| self.v.p.view.get(p)).map(|&i| self.v.p.all[i].path.clone()).collect()
    }

    fn scroll_to_sel(&mut self) {
        let v = &mut self.v;
        let Some(c) = v.p.sel.cur else { return };
        let bw = v.p.body.w;
        let (_, y) = item_pos(v.p.mode, c, bw);
        let (_, h) = item_size(v.p.mode, bw);
        let t = ui::keep_visible(v.p.target, v.p.body.h, y, h).clamp(0.0, max_scroll(&v.p));
        v.p.target = t;
        self.animate();
    }

    fn move_by(&mut self, delta: i32) {
        let v = &mut self.v;
        let step = if v.p.mode == Mode::Grid && delta.abs() == 1000 { grid_cols(v.p.body.w) as i32 * delta.signum() } else { delta };
        if let Some(t) = key_target(v.p.sel.cur, v.p.view.len(), step) {
            v.p.sel.move_to(t, ui::key_down(ui::VK_SHIFT));
            self.scroll_to_sel();
            self.ql_follow();
        }
    }

    fn set_filter_text(&mut self) {
        let v = &mut self.v;
        v.p.view = filter_view(&v.p.all, &v.p.tb.text);
        v.p.sel.clear();
        if !v.p.view.is_empty() && !v.p.tb.text.trim().is_empty() {
            v.p.sel.only(0);
        }
        v.p.scroll = 0.0;
        v.p.target = 0.0;
        v.caret_on = true;
    }

    fn set_sort(&mut self, key: SortKey) {
        let v = &mut self.v;
        v.p.sort = if v.p.sort.0 == key { (key, !v.p.sort.1) } else { (key, key == SortKey::Name || key == SortKey::Kind) };
        let keep: Vec<String> = self.selected_paths();
        let v = &mut self.v;
        sort_entries(&mut v.p.all, v.p.sort.0, v.p.sort.1);
        v.p.view = filter_view(&v.p.all, &v.p.tb.text);
        v.p.sel.clear();
        for (pos, &i) in v.p.view.iter().enumerate() {
            if keep.contains(&v.p.all[i].path) {
                v.p.sel.set.insert(pos);
                v.p.sel.cur = Some(pos);
                v.p.sel.anchor.get_or_insert(pos);
            }
        }
    }

    fn set_mode(&mut self, m: Mode) {
        if self.v.p.mode != m {
            self.v.p.mode = m;
            self.v.p.slide.snap(0.35);
            self.v.p.slide.to(0.0);
            self.v.p.scroll = 0.0;
            self.v.p.target = 0.0;
            let (w, h) = (self.win.px.0 as f32 / self.win.scale, self.win.px.1 as f32 / self.win.scale);
            self.v.layout(w, h);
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
        let Some(i) = v.p.sel.cur.and_then(|c| v.p.view.get(c).copied()) else { return };
        v.p.sel.only(v.p.sel.cur.unwrap_or(0));
        let e = &v.p.all[i];
        let mut tb = TextBox::default();
        // the whole name, the extension kept out of the way like the Explorer: the caret before it
        let file = Path::new(&e.path).file_name().map_or(e.name.clone(), |n| n.to_string_lossy().into_owned());
        tb.insert(&file);
        if let Some(dot) = file.rfind('.').filter(|&d| d > 0 && !e.dir) {
            tb.caret = file[..dot].chars().count();
        }
        v.p.rename = Some((i, tb));
        v.caret_on = true;
        self.scroll_to_sel();
    }

    fn commit_rename(&mut self) {
        let Some((i, tb)) = self.v.p.rename.take() else { return };
        let Some(e) = self.v.p.all.get(i).cloned() else { return };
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
                let next = self.v.p.sel.set.iter().next().copied();
                self.reload();
                let n = self.v.p.view.len();
                self.v.p.sel.clear();
                if let Some(p) = next.filter(|_| n > 0) {
                    self.v.p.sel.only(p.min(n - 1));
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
            ops::set_cut(if cut { &paths } else { &[] });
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
        let dest = self.v.p.cur.clone();
        if self.transfer(files, &dest, cut) && cut {
            ops::set_cut(&[]);
            unsafe {
                if OpenClipboard(Some(self.v.hwnd)).is_ok() {
                    let _ = EmptyClipboard(); // moved: the files are not where the clipboard says any more
                    let _ = CloseClipboard();
                }
            }
        }
    }

    /// Copies or moves `files` into `dest` on the operations thread, asking first what to do with names already there. False when
    /// nothing was queued (cancelled, or nothing to do).
    fn transfer(&mut self, files: Vec<String>, dest: &str, moving: bool) -> bool {
        // moving into the folder the files are already in is nothing to do
        if moving && files.iter().all(|f| parent_of(f).is_some_and(|p| p.eq_ignore_ascii_case(dest))) {
            return false;
        }
        let taken = ops::conflicts(&files, dest, |p| Path::new(p).exists());
        let conflict = if taken.is_empty() {
            ops::Conflict::KeepBoth
        } else {
            match self.ask_conflict(&taken) {
                Some(c) => c,
                None => return false,
            }
        };
        let kind = if moving { ops::Kind::Move } else { ops::Kind::Copy };
        ops::run(ops::Job { kind, sources: files, dest: dest.to_string(), conflict }, self.v.hwnd);
        self.paint();
        true
    }

    /// Names already in the destination: replace them, keep both (a "(2)" name) or skip them, asked once for the whole job.
    fn ask_conflict(&mut self, taken: &[String]) -> Option<ops::Conflict> {
        use crate::menu::{disabled, item, sep};
        const REPLACE: usize = 1;
        const BOTH: usize = 2;
        const SKIP: usize = 3;
        let head = if taken.len() == 1 { format!("\u{201C}{}\u{201D} já existe aqui", taken[0]) } else { format!("{} itens já existem aqui", taken.len()) };
        let items = vec![
            disabled(0, &head, None),
            sep(),
            item(REPLACE, "Substituir", Some(Icon::RotateCcw)),
            item(BOTH, "Manter os dois", Some(Icon::Copy)),
            item(SKIP, "Pular", Some(Icon::ArrowRight)),
            sep(),
            item(4, "Cancelar", Some(Icon::X)),
        ];
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.v.hwnd, &mut r);
        }
        let at = (r.left + (r.right - r.left) / 2 - (120.0 * self.win.scale) as i32, r.top + (r.bottom - r.top) / 3);
        match crate::menu::pick(at, crate::menu::Corner::TopLeft, items)? {
            REPLACE => Some(ops::Conflict::Replace),
            BOTH => Some(ops::Conflict::KeepBoth),
            SKIP => Some(ops::Conflict::Skip),
            _ => None,
        }
    }

    /// The selection into a .zip next to it (named after the one item, or the folder).
    fn compress(&mut self) {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        let dir = self.v.p.cur.clone();
        let base = if paths.len() == 1 { Path::new(&paths[0]).file_stem().map_or("Arquivos".into(), |s| s.to_string_lossy().into_owned()) } else { self.v.p.title() };
        let name = ops::keep_both_name(&format!("{base}.zip"), false, |n| Path::new(&dir).join(n).exists());
        let zip = Path::new(&dir).join(name).to_string_lossy().into_owned();
        ops::run(ops::Job { kind: ops::Kind::Zip(zip), sources: paths, dest: dir, conflict: ops::Conflict::KeepBoth }, self.v.hwnd);
        self.paint();
    }

    /// Each selected archive into a folder named after it, next to it.
    fn extract(&mut self) {
        let dir = self.v.p.cur.clone();
        for a in self.selected_paths().into_iter().filter(|p| ops::is_archive(p)) {
            let into = ops::extract_dir(&a, |p| Path::new(p).exists());
            ops::run(ops::Job { kind: ops::Kind::Extract(into), sources: vec![a], dest: dir.clone(), conflict: ops::Conflict::KeepBoth }, self.v.hwnd);
        }
        self.paint();
    }

    /// A job ended: the folders it touched reload, what arrived is selected, and the footer says how it went.
    fn on_ops_done(&mut self) {
        for d in ops::take_done() {
            let here = d.dest.eq_ignore_ascii_case(&self.v.p.cur);
            self.reload();
            if here {
                self.v.p.sel.clear();
                for n in &d.names {
                    if let Some(pos) = self.v.p.view.iter().position(|&i| Path::new(&self.v.p.all[i].path).file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(n))) {
                        self.v.p.sel.set.insert(pos);
                        self.v.p.sel.cur = Some(pos);
                        self.v.p.sel.anchor.get_or_insert(pos);
                    }
                }
                self.scroll_to_sel();
            }
            // the other pane of a split tab may show the source or the destination
            if let Some(o) = self.other_slot() {
                let t = self.v.tab;
                let q = &mut self.v.tabs[t].panes[o];
                if !q.cur.is_empty() {
                    refresh(q);
                }
            }
            self.say(&d.message);
        }
        self.paint();
    }

    fn new_folder(&mut self) {
        let dir = self.v.p.cur.clone();
        let name = unique_name("Nova pasta", |n| Path::new(&dir).join(n).exists());
        match std::fs::create_dir(Path::new(&dir).join(&name)) {
            Ok(()) => {
                self.v.p.tb.clear();
                self.reload();
                self.select_name(&name);
                self.start_rename();
            }
            Err(e) => self.say(&format!("Não foi possível criar a pasta: {}", plain_error(&e))),
        }
    }

    fn copy_path(&mut self) {
        let paths = self.selected_paths();
        let text = if paths.is_empty() { self.v.p.cur.clone() } else { paths.join("\r\n") };
        ui::set_clipboard(self.v.hwnd, &text);
        self.say("Caminho copiado");
    }

    fn windows_explorer(&self) {
        let paths = self.selected_paths();
        match paths.first() {
            Some(p) => search::show_location(p),
            None => shell::open_in_windows_explorer(&self.v.p.cur),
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
        const TAB: usize = 11;
        const OTHER: usize = 12;
        const ZIP: usize = 13;
        const UNZIP: usize = 14;
        const MORE: usize = 15;
        const TO_OTHER: usize = 16;
        let can_paste = unsafe { windows::Win32::System::DataExchange::IsClipboardFormatAvailable(CF_HDROP) }.is_ok();
        use crate::menu::{disabled, item, sep};
        let on = |id: usize, text: &str, icon: Icon, ok: bool| if ok { item(id, text, Some(icon)) } else { disabled(id, text, Some(icon)) };
        let one = self.v.p.sel.set.len() == 1;
        let folder = one && self.v.p.sel.cur.and_then(|c| self.v.p.view.get(c)).and_then(|&i| self.folder_of(i)).is_some();
        let archives = self.selected_paths().iter().any(|p| ops::is_archive(p));
        let split = self.other_slot().is_some();
        let mut items = Vec::new();
        if on_item {
            items.push(item(OPEN, "Abrir\tEnter", Some(Icon::FolderOpen)));
            if folder {
                items.push(item(TAB, "Abrir em nova aba\tClique do meio", Some(Icon::Plus)));
                items.push(item(OTHER, if split { "Abrir no outro painel" } else { "Abrir ao lado" }, Some(Icon::Columns2)));
            }
            items.extend([
                on(LOOK, "Visualização rápida\tEspaço", Icon::Eye, one),
                sep(),
                on(RENAME, "Renomear\tF2", Icon::Pencil, one),
                item(COPY, "Copiar\tCtrl+C", Some(Icon::Copy)),
                item(CUT, "Recortar\tCtrl+X", Some(Icon::Scissors)),
                on(PASTE, "Colar\tCtrl+V", Icon::ClipboardPaste, can_paste),
            ]);
            if split {
                items.push(item(TO_OTHER, "Copiar para o outro painel", Some(Icon::ArrowRight)));
            }
            items.push(item(ZIP, "Compactar em ZIP", Some(Icon::Archive)));
            if archives {
                items.push(item(UNZIP, "Extrair aqui", Some(Icon::PackageOpen)));
            }
            items.extend([item(TRASH, "Mover para a Lixeira\tDelete", Some(Icon::Trash2)), sep()]);
        } else {
            items.extend([on(PASTE, "Colar\tCtrl+V", Icon::ClipboardPaste, can_paste), item(NEW, "Nova pasta\tCtrl+Shift+N", Some(Icon::FolderPlus)), sep()]);
        }
        items.extend([
            item(PATH, "Copiar caminho\tCtrl+Shift+C", Some(Icon::Link)),
            item(WINDOWS, "Abrir no Explorer do Windows", Some(Icon::ExternalLink)),
            item(MORE, "Mais opções do Windows", Some(Icon::Ellipsis)),
        ]);
        let cmd = crate::menu::pick(at, crate::menu::Corner::TopLeft, items).unwrap_or(0);
        match cmd {
            OPEN => self.open_selected(),
            TAB => {
                if let Some(d) = self.v.p.sel.cur.and_then(|c| self.v.p.view.get(c)).and_then(|&i| self.folder_of(i)) {
                    self.new_tab(&d);
                }
            }
            OTHER => {
                if let Some(d) = self.v.p.sel.cur.and_then(|c| self.v.p.view.get(c)).and_then(|&i| self.folder_of(i)) {
                    self.open_in_other(&d);
                }
            }
            LOOK => self.toggle_ql(),
            RENAME => self.start_rename(),
            COPY => self.copy(false),
            CUT => self.copy(true),
            PASTE => self.paste(),
            TO_OTHER => self.to_other_pane(false),
            NEW => self.new_folder(),
            ZIP => self.compress(),
            UNZIP => self.extract(),
            TRASH => self.trash(),
            PATH => self.copy_path(),
            WINDOWS => self.windows_explorer(),
            MORE => {
                let paths = self.selected_paths();
                let targets = if paths.is_empty() { vec![self.v.p.cur.clone()] } else { paths };
                shell::context_menu(self.v.hwnd, &targets, at);
                self.reload();
            }
            _ => {}
        }
    }

    /// `dir` in the other pane (splitting the tab when it is not).
    fn open_in_other(&mut self, dir: &str) {
        if self.other_slot().is_none() {
            self.toggle_split();
        } else {
            let (t, o) = (self.v.tab, self.other_slot().unwrap_or(0));
            self.focus(t, o);
        }
        self.go(dir, How::Go);
        self.paint();
    }

    /// F5 / F6 in a split tab (Total Commander's keys): the selection copied or moved into the other pane's folder.
    fn to_other_pane(&mut self, moving: bool) {
        let Some(o) = self.other_slot() else { return };
        let dest = self.v.tabs[self.v.tab].panes[o].cur.clone();
        let paths = self.selected_paths();
        if !paths.is_empty() && !dest.is_empty() {
            self.transfer(paths, &dest, moving);
        }
    }

    // -------------------------------------------------------------- Quick Look

    fn toggle_ql(&mut self) {
        if self.v.ql_on {
            self.v.ql_on = false;
            self.v.ql.to(0.0);
        } else {
            if self.v.p.sel.cur.is_none() {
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
                && path.eq_ignore_ascii_case(&v.p.cur)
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
        let mut moving = v.p.step(dt);
        for s in [&mut v.pill_y, &mut v.pill_h, &mut v.pill_a, &mut v.ql, &mut v.preview_a] {
            moving |= s.step(dt);
        }
        // the other pane of a split tab glides too (a wheel over it scrolls it without taking the focus)
        let t = v.tab;
        let f = v.tabs[t].focus;
        for (slot, q) in v.tabs[t].panes.iter_mut().enumerate() {
            if slot != f {
                moving |= q.step(dt);
            }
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
        if h == v.p.hover {
            return;
        }
        if v.p.hover.is_some() {
            v.p.fading = v.p.hover;
            v.p.fade_a.snap(v.p.hover_a.pos);
            v.p.fade_a.to(0.0);
        }
        v.p.hover = h;
        v.p.hover_a.snap(0.0);
        v.p.hover_a.to(1.0);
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
        let b = self.v.p.body;
        if !b.contains(x, y) {
            return None;
        }
        item_at(self.v.p.mode, self.v.p.view.len(), b.w, x - b.x, y - b.y + self.v.p.scroll)
    }

    fn hit_nc(&self, hwnd: HWND, lp: LPARAM) -> LRESULT {
        let mut p = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut p);
        }
        let (w, h) = self.win.px;
        // maximized: no edges to drag
        let edge = if self.v.restore.is_some() { 0 } else { (8.0 * self.win.scale) as i32 };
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
                    || [g.back, g.fwd, g.up, g.field, g.list_btn, g.grid_btn, g.split_btn, g.preview_btn, g.min, g.max, g.close, g.panes, g.preview, self.foot_x()]
                        .iter()
                        .any(|r| r.contains(x, y))
                    || v.place_rects.iter().any(|r| r.0.contains(x, y))
                    || v.crumb_rects.iter().any(|r| r.0.contains(x, y))
                    || v.tab_rects.iter().any(|r| r.0.contains(x, y));
                if busy { HTCLIENT } else { HTCAPTION }
            }
        };
        LRESULT(code as isize)
    }

    /// The footer's cancel cross while a file operation runs.
    fn foot_x(&self) -> R {
        if !ops::busy() {
            return R::default();
        }
        let g = &self.v.geo;
        let w = self.win.px.0 as f32 / self.win.scale;
        R::new(w - 20.0 - 26.0, g.foot_line + (FOOT_H - 26.0) / 2.0, 26.0, 26.0)
    }

    /// The pane slot of the active tab under a window point.
    fn slot_at(&self, x: f32, y: f32) -> Option<usize> {
        self.v.pane_rects.iter().position(|r| r.contains(x, y))
    }

    // -------------------------------------------------------------- input

    fn click(&mut self, x: f32, y: f32) {
        let (ctrl, shift) = (ui::key_down(ui::VK_CONTROL), ui::key_down(ui::VK_SHIFT));
        if self.v.ql_on {
            self.toggle_ql();
            return;
        }
        let g = self.v.geo;
        if self.v.p.rename.is_some() {
            self.commit_rename();
        }
        // a click in the other pane of a split tab moves the focus there first, then counts as a click there
        if let Some(slot) = self.slot_at(x, y)
            && slot != self.v.tabs[self.v.tab].focus
        {
            let t = self.v.tab;
            self.focus(t, slot);
        }
        if let Some(t) = self.v.tab_x_rects.iter().find(|r| r.0.contains(x, y)).map(|r| r.1) {
            self.close_tab(t);
            return;
        } else if let Some(t) = self.v.tab_rects.iter().find(|r| r.0.contains(x, y)).map(|r| r.1) {
            if t == usize::MAX {
                let cur = self.v.p.cur.clone();
                self.new_tab(&cur);
            } else {
                let slot = self.v.tabs[t].focus;
                self.focus(t, slot);
            }
        } else if g.min.contains(x, y) {
            self.minimize();
            return;
        } else if g.max.contains(x, y) {
            self.toggle_max();
        } else if g.close.contains(x, y) {
            self.hide();
            return;
        } else if self.foot_x().contains(x, y) {
            ops::cancel();
        } else if let Some(p) = self.v.place_rects.iter().find(|r| r.0.contains(x, y)).map(|r| r.1.clone()) {
            if ctrl {
                self.new_tab(&p);
            } else {
                self.go(&p, How::Go);
            }
        } else if let Some(p) = self.v.crumb_rects.iter().find(|r| r.0.contains(x, y)).map(|r| r.1.clone()) {
            if !p.eq_ignore_ascii_case(&self.v.p.cur) {
                let up = self.v.p.cur.to_lowercase().starts_with(&p.to_lowercase());
                self.go(&p, if up { How::Up } else { How::Go });
            }
        } else if g.back.contains(x, y) {
            self.back();
        } else if g.fwd.contains(x, y) {
            self.forward();
        } else if g.up.contains(x, y) {
            self.up();
        } else if g.field.contains(x, y) {
            self.v.p.typing = true;
            self.v.caret_on = true;
        } else if g.list_btn.contains(x, y) {
            self.set_mode(Mode::List);
        } else if g.grid_btn.contains(x, y) {
            self.set_mode(Mode::Grid);
        } else if g.split_btn.contains(x, y) {
            self.toggle_split();
        } else if g.preview_btn.contains(x, y) {
            self.toggle_preview();
        } else if let Some(k) = self.v.p.col_rects.iter().find(|r| r.0.contains(x, y)).map(|r| r.1) {
            self.set_sort(k);
        } else if self.v.p.body.contains(x, y) {
            self.v.p.typing = false;
            match self.item_under(x, y) {
                Some(i) => {
                    let now = Instant::now();
                    let double = self.v.p.last_click.1 == Some(i) && now.duration_since(self.v.p.last_click.0) < Duration::from_millis(unsafe { GetDoubleClickTime() } as u64) && !ctrl && !shift;
                    self.v.p.last_click = (now, Some(i));
                    if double {
                        self.v.p.last_click.1 = None;
                        self.v.p.sel.only(i);
                        self.open_selected();
                    } else {
                        if !self.v.p.sel.set.contains(&i) || ctrl || shift {
                            self.v.p.sel.click(i, ctrl, shift);
                        }
                        self.ql_follow();
                        // pressed on an item: a drag may start from here (see WM_MOUSEMOVE)
                        self.v.press = Some((x, y));
                    }
                }
                None => {
                    if !ctrl && !shift {
                        self.v.p.sel.clear();
                    }
                }
            }
        }
        self.paint();
    }

    /// The button came up where it went down: a plain click on a selected item leaves only that one selected (the press kept the
    /// group for a drag).
    fn release(&mut self, x: f32, y: f32) {
        if self.v.press.take().is_some()
            && !ui::key_down(ui::VK_CONTROL)
            && !ui::key_down(ui::VK_SHIFT)
            && let Some(i) = self.item_under(x, y)
            && self.v.p.sel.set.len() > 1
        {
            self.v.p.sel.only(i);
            self.paint();
        }
    }

    fn right_click(&mut self, x: f32, y: f32) {
        if self.v.ql_on {
            return;
        }
        if let Some(slot) = self.slot_at(x, y)
            && slot != self.v.tabs[self.v.tab].focus
        {
            let t = self.v.tab;
            self.focus(t, slot);
        }
        if let Some(t) = self.v.tab_rects.iter().find(|r| r.0.contains(x, y) && r.1 != usize::MAX).map(|r| r.1) {
            self.tab_menu(t);
            return;
        }
        if !self.v.p.body.contains(x, y) {
            return;
        }
        self.commit_rename();
        let on = self.item_under(x, y);
        if let Some(i) = on
            && !self.v.p.sel.set.contains(&i)
        {
            self.v.p.sel.only(i);
        }
        if on.is_none() {
            self.v.p.sel.clear();
        }
        self.paint();
        let p = ui::cursor();
        self.context_menu(on.is_some(), (p.x, p.y));
        self.paint();
    }

    /// The middle button on a folder: it opens in a new tab (the browser's habit, and the Explorer's since tabs came).
    fn middle_click(&mut self, x: f32, y: f32) {
        if let Some(t) = self.v.tab_rects.iter().find(|r| r.0.contains(x, y) && r.1 != usize::MAX).map(|r| r.1) {
            self.close_tab(t);
            return;
        }
        if let Some(p) = self.v.place_rects.iter().find(|r| r.0.contains(x, y)).map(|r| r.1.clone()) {
            self.new_tab(&p);
            return;
        }
        let Some(pos) = self.item_under(x, y) else { return };
        let Some(&i) = self.v.p.view.get(pos) else { return };
        if let Some(dir) = self.folder_of(i) {
            self.new_tab(&dir);
        }
    }

    /// The folder an entry opens: itself, or where a shortcut to a folder points.
    fn folder_of(&self, i: usize) -> Option<String> {
        let e = self.v.p.all.get(i)?;
        if e.dir {
            return Some(e.path.clone());
        }
        (e.ext() == "lnk").then(|| lnk_target(&e.path)).flatten().filter(|t| Path::new(t).is_dir())
    }

    fn tab_menu(&mut self, t: usize) {
        use crate::menu::{item, sep};
        const DUP: usize = 1;
        const CLOSE: usize = 2;
        const OTHERS: usize = 3;
        let mut items = vec![item(DUP, "Duplicar aba", Some(Icon::Copy)), sep(), item(CLOSE, "Fechar aba\tCtrl+W", Some(Icon::X))];
        if self.v.tabs.len() > 1 {
            items.push(item(OTHERS, "Fechar as outras abas", Some(Icon::X)));
        }
        let p = ui::cursor();
        match crate::menu::pick((p.x, p.y), crate::menu::Corner::TopLeft, items).unwrap_or(0) {
            DUP => {
                let slot = self.v.tabs[t].focus;
                self.focus(t, slot);
                let cur = self.v.p.cur.clone();
                self.new_tab(&cur);
            }
            CLOSE => self.close_tab(t),
            OTHERS => {
                let slot = self.v.tabs[t].focus;
                self.focus(t, slot);
                self.stash();
                let keep = self.v.tabs.remove(t);
                self.v.tabs = vec![keep];
                self.v.tab = 0;
                self.unstash();
                self.after_focus(false);
            }
            _ => {}
        }
        self.paint();
    }

    fn on_char(&mut self, ch: &str) {
        // Ctrl+letter is a shortcut; Ctrl+Alt is AltGr, which types (@ on the ABNT2 keyboard)
        if ui::key_down(ui::VK_CONTROL) && !ui::key_down(0x12) {
            return;
        }
        if let Some((_, tb)) = self.v.p.rename.as_mut() {
            tb.insert(ch);
            self.v.caret_on = true;
        } else if ch == " " && !self.v.p.typing {
            self.toggle_ql();
        } else if self.v.p.typing || ch.chars().all(|c| !c.is_control()) {
            if self.v.p.tb.insert(ch) {
                self.v.p.typing = true;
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
        if let Some((_, tb)) = self.v.p.rename.as_mut() {
            match k {
                VK_RETURN => self.commit_rename(),
                VK_ESCAPE => self.v.p.rename = None,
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
        let typing = self.v.p.typing;
        match k {
            VK_LEFT if alt => self.back(),
            VK_RIGHT if alt => self.forward(),
            VK_UP if alt => self.up(),
            VK_ESCAPE => {
                if self.v.ql_on {
                    self.toggle_ql();
                } else if !self.v.p.tb.text.is_empty() || typing {
                    self.v.p.tb.clear();
                    self.v.p.typing = false;
                    self.set_filter_text();
                } else {
                    self.v.p.sel.clear();
                }
            }
            VK_BACK if typing && !self.v.p.tb.text.is_empty() => {
                if self.v.p.tb.backspace() {
                    self.set_filter_text();
                }
            }
            VK_BACK => self.up(),
            VK_DELETE if typing => {
                if self.v.p.tb.delete() {
                    self.set_filter_text();
                }
            }
            VK_LEFT if typing => self.v.p.tb.left(),
            VK_RIGHT if typing => self.v.p.tb.right(),
            VK_HOME if typing => self.v.p.tb.home(),
            VK_END if typing => self.v.p.tb.end(),
            VK_UP => self.move_by(if self.v.p.mode == Mode::Grid { -1000 } else { -1 }),
            VK_DOWN => self.move_by(if self.v.p.mode == Mode::Grid { 1000 } else { 1 }),
            VK_LEFT if self.v.p.mode == Mode::Grid => self.move_by(-1),
            VK_RIGHT if self.v.p.mode == Mode::Grid => self.move_by(1),
            VK_PRIOR => self.move_by(-((self.v.p.body.h / item_size(self.v.p.mode, self.v.p.body.w).1) as i32).max(1) * if self.v.p.mode == Mode::Grid { grid_cols(self.v.p.body.w) as i32 } else { 1 }),
            VK_NEXT => self.move_by(((self.v.p.body.h / item_size(self.v.p.mode, self.v.p.body.w).1) as i32).max(1) * if self.v.p.mode == Mode::Grid { grid_cols(self.v.p.body.w) as i32 } else { 1 }),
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
                self.v.p.typing = true;
                self.v.caret_on = true;
            }
            VK_A if ctrl && typing => self.v.p.tb.select_all(),
            VK_A if ctrl => {
                let n = self.v.p.view.len();
                self.v.p.sel.all(n);
            }
            VK_C if ctrl && shift => self.copy_path(),
            VK_C if ctrl => self.copy(false),
            VK_X if ctrl => self.copy(true),
            VK_V if ctrl && typing => {
                if let Some(t) = ui::get_clipboard(self.v.hwnd)
                    && self.v.p.tb.insert(t.lines().next().unwrap_or(""))
                {
                    self.set_filter_text();
                }
            }
            VK_V if ctrl => self.paste(),
            VK_N if ctrl && shift => self.new_folder(),
            VK_1 if ctrl => self.set_mode(Mode::List),
            VK_2 if ctrl => self.set_mode(Mode::Grid),
            VK_W if ctrl => {
                let t = self.v.tab;
                self.close_tab(t);
                return true;
            }
            VK_T if ctrl => {
                let cur = self.v.p.cur.clone();
                self.new_tab(&cur);
            }
            VK_TAB if ctrl => self.cycle_tab(if shift { -1 } else { 1 }),
            VK_TAB | VK_F6 if !typing && self.other_slot().is_some() => {
                let (t, o) = (self.v.tab, self.other_slot().unwrap_or(0));
                self.focus(t, o);
            }
            VK_P if alt => self.toggle_preview(),
            VK_S if ctrl && shift => self.toggle_split(),
            _ => return false,
        }
        self.paint();
        true
    }
}

fn max_scroll(p: &Pane) -> f32 {
    (content_h(p.mode, p.view.len(), p.body.w) + 8.0 - p.body.h).max(0.0)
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

/// The shell icon for an entry: a type's icon is asked once per type (any file of it), apps and shortcuts have their own.
fn icon_name(places: &[Side], reps: &HashMap<String, String>, e: &Entry) -> String {
    if e.dir {
        let special = places.iter().any(|s| matches!(s, Side::Place { path, .. } if path.eq_ignore_ascii_case(&e.path)));
        return if special { e.path.clone() } else { std::env::temp_dir().to_string_lossy().into_owned() };
    }
    let ext = e.ext();
    if OWN_ICON.contains(&ext.as_str()) {
        return e.path.clone();
    }
    reps.get(&ext).cloned().unwrap_or_else(|| e.path.clone())
}

/// What drawing a pane needs from the window: the caches and the places (for the special folders' icons).
struct Kit<'a> {
    hwnd: HWND,
    places: &'a [Side],
    icons: &'a mut HashMap<(String, u32), Option<ID2D1Bitmap1>>,
    thumbs: &'a mut HashMap<String, Option<ID2D1Bitmap1>>,
    asked: &'a mut std::collections::HashSet<String>,
    caret_on: bool,
}

impl Kit<'_> {
    /// The picture of `path` at `px` from the worker, asking for it the first time.
    fn thumb(&mut self, dc: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext, path: &str, px: u32) -> Option<ID2D1Bitmap1> {
        let key = thumb_key(path, px);
        if let Some(b) = self.thumbs.get(&key) {
            return b.clone();
        }
        let got = ready().as_ref().and_then(|m| m.get(&key).cloned());
        match got {
            Some(found) => {
                let b = found.and_then(|p| ui::px_bitmap(dc, &p));
                self.thumbs.insert(key, b.clone());
                b
            }
            None => {
                if self.asked.insert(key) {
                    ask_thumb(path, px, self.hwnd);
                }
                None
            }
        }
    }
}

fn row_back(p: &Pane, c: &Canvas, pos: usize, r: R, radius: f32, focused: bool) {
    if p.sel.set.contains(&pos) {
        c.round(r, radius, if focused { white(0x2A) } else { white(0x18) });
    } else {
        let a = if p.hover == Some(pos) {
            p.hover_a.pos
        } else if p.fading == Some(pos) {
            p.fade_a.pos
        } else {
            0.0
        };
        if a > 0.01 {
            c.round(r, radius, white((0x14 as f32 * a.clamp(0.0, 1.0)) as u32));
        }
    }
}

fn draw_empty(p: &Pane, c: &Canvas, b: R) {
    let t = if p.tb.text.trim().is_empty() { "Pasta vazia".to_string() } else { format!("Nada aqui com \u{201C}{}\u{201D}", p.tb.text.trim()) };
    c.text(&t, Style::new(15.0, Weight::Normal, Align::Center), R::new(b.x, b.y + b.h / 2.0 - 40.0, b.w, 30.0), white(0x80));
}

fn draw_scroll_bar(p: &Pane, c: &Canvas, b: R, total: f32) {
    if total > b.h && b.h > 0.0 {
        let th = (b.h * b.h / total).max(24.0);
        let ty = b.y + (b.h - th) * (p.scroll / (total + 8.0 - b.h).max(1.0)).clamp(0.0, 1.0);
        c.round(R::new(b.right() - 4.0, ty, 3.0, th), 1.5, white(0x40));
    }
}

/// One pane in `area`: its title row when the tab is split, then the folder (sliding and fading in when it changes).
fn draw_pane(c: &Canvas, k: &mut Kit, p: &mut Pane, area: R, labeled: bool, focused: bool) {
    let (label, head, body) = pane_parts(area, p.mode, labeled);
    p.head = head;
    p.body = body;
    if labeled {
        let ink = if focused { 0xFFFF_FFFF } else { white(0x99) };
        c.icon(Icon::Folder, Style::icons(13.0, Align::Center), R::new(label.x + 12.0, label.y, 18.0, label.h), ink);
        c.text(&p.title(), Style::new(12.5, Weight::Semi, Align::Left), R::new(label.x + 34.0, label.y, label.w - 44.0, label.h), ink);
        c.fill(R::new(label.x, label.bottom() - 1.0, label.w, 1.0), white(0x14));
        if focused {
            c.round(R::new(label.x + 10.0, label.bottom() - 2.0, label.w - 20.0, 2.0), 1.0, 0xFF7C_5CFF);
        }
    }
    let s = p.slide.pos;
    let dx = s * 36.0;
    let alpha = (1.0 - s.abs()).clamp(0.0, 1.0);
    // the bottom edge dissolves while there is more below (the column titles at the top stay crisp)
    let below = (max_scroll(p) - p.scroll).clamp(0.0, 28.0);
    let layered = c.fade_clip(R::new(area.x, label.bottom(), area.w, area.bottom() - label.bottom()), 0.0, below);
    c.fade(alpha);
    match p.mode {
        Mode::List => draw_list(c, k, p, dx, focused),
        Mode::Grid => draw_grid(c, k, p, dx, focused),
    }
    c.unfade();
    c.unfade_clip(layered);
}

fn draw_list(c: &Canvas, k: &mut Kit, p: &mut Pane, dx: f32, focused: bool) {
    let cols = columns(p.head.w);
    p.col_rects.clear();
    let head = p.head.offset(dx, 0.0);
    for &(key, x, cw) in &cols {
        let r = R::new(head.x + x, head.y, cw, head.h);
        let label = match key {
            SortKey::Name => "Nome",
            SortKey::Date => "Modificado em",
            SortKey::Size => "Tamanho",
            SortKey::Kind => "Tipo",
        };
        let on = p.sort.0 == key;
        let pad = if key == SortKey::Name { 44.0 } else { 10.0 };
        c.text(label, LABEL, R::new(r.x + pad, r.y, r.w - pad - 4.0, r.h), if on { white(0xE0) } else { white(0x99) });
        if on {
            let tw = ui::text_width(label, LABEL);
            c.icon(if p.sort.1 { Icon::ChevronUp } else { Icon::ChevronDown }, Style::icons(12.0, Align::Left), R::new(r.x + pad + tw + 6.0, r.y, 14.0, r.h), white(0xC0));
        }
        p.col_rects.push((R::new(p.head.x + x, p.head.y, cw, p.head.h), key));
    }
    c.fill(R::new(p.head.x, p.head.bottom() - 1.0, p.head.w, 1.0), white(0x14));
    let b = p.body;
    c.clip(b);
    if p.view.is_empty() {
        draw_empty(p, c, b);
    }
    let today = to_local(now_ticks()) / TICKS_PER_DAY;
    let first = (p.scroll / ROW) as usize;
    let last = ((p.scroll + b.h) / ROW) as usize + 1;
    for pos in first..last.min(p.view.len()) {
        let i = p.view[pos];
        let y = b.y + pos as f32 * ROW - p.scroll;
        let row = R::new(b.x + dx, y, b.w, ROW);
        row_back(p, c, pos, row.inset(1.0), 8.0, focused);
        let e = &p.all[i];
        let ir = R::new(row.x + 12.0, y + (ROW - 20.0) / 2.0, 20.0, 20.0);
        let name = icon_name(k.places, &p.reps, e);
        if let Some(bm) = ui::icon_bitmap(&c.dc, k.icons, &name, crate::icons::SMALL) {
            c.bitmap(bm, ir, if ops::is_cut(&e.path) { 0.45 } else { 1.0 });
        }
        let (_, _, name_w) = cols[0];
        let nr = R::new(row.x + 44.0, y, name_w - 48.0, ROW);
        match p.rename.as_ref().filter(|r| r.0 == i) {
            Some((_, tb)) => draw_edit(c, tb, nr, TITLE, k.caret_on),
            None => c.text(&e.name, TITLE, nr, 0xFFFF_FFFF),
        }
        for &(key, x, cw) in &cols[1..] {
            let s = match key {
                SortKey::Date => fmt_date(to_local(e.modified), today),
                SortKey::Size if !e.dir => fmt_size(e.size),
                SortKey::Kind => kind_label(e),
                _ => String::new(),
            };
            c.text(&s, SMALL, R::new(row.x + x + 10.0, y, cw - 14.0, ROW), white(0xA6));
        }
    }
    c.unclip();
    draw_scroll_bar(p, c, b, ROW * p.view.len() as f32);
}

fn draw_grid(c: &Canvas, k: &mut Kit, p: &mut Pane, dx: f32, focused: bool) {
    p.col_rects.clear();
    let b = p.body;
    c.clip(b);
    if p.view.is_empty() {
        draw_empty(p, c, b);
    }
    let cols = grid_cols(b.w);
    let first = (p.scroll / CELL_H) as usize * cols;
    let last = (((p.scroll + b.h) / CELL_H) as usize + 1) * cols;
    let label = Style::new(12.5, Weight::Normal, Align::Center).wrapped();
    for pos in first..last.min(p.view.len()) {
        let i = p.view[pos];
        let (x, y) = item_pos(Mode::Grid, pos, b.w);
        let cell = R::new(b.x + x + dx, b.y + y - p.scroll, CELL_W, CELL_H);
        let pic = R::new(cell.x + (CELL_W - THUMB) / 2.0, cell.y + 8.0, THUMB, THUMB);
        row_back(p, c, pos, R::new(cell.x + 6.0, cell.y + 2.0, CELL_W - 12.0, CELL_H - 4.0), 12.0, focused);
        let e = p.all[i].clone();
        let dim = if ops::is_cut(&e.path) { 0.45 } else { 1.0 };
        let thumb = if e.dir { None } else { k.thumb(&c.dc, &e.path, THUMB_PX) };
        match thumb {
            Some(bm) => {
                let s = unsafe { bm.GetPixelSize() };
                let f = (THUMB / s.width as f32).min(THUMB / s.height as f32);
                let (tw, th) = (s.width as f32 * f, s.height as f32 * f);
                let r = R::new(pic.x + (THUMB - tw) / 2.0, pic.y + (THUMB - th) / 2.0, tw, th);
                c.bitmap(&bm, r, dim);
                c.outline(r, 4.0, white(0x30), 1.0);
            }
            None => {
                let name = icon_name(k.places, &p.reps, &e);
                if let Some(bm) = ui::icon_bitmap(&c.dc, k.icons, &name, crate::icons::LARGE) {
                    c.bitmap(bm, pic.inset(8.0), dim);
                }
            }
        }
        let nr = R::new(cell.x + 8.0, pic.bottom() + 6.0, CELL_W - 16.0, 32.0);
        match p.rename.as_ref().filter(|r| r.0 == i) {
            Some((_, tb)) => draw_edit(c, tb, R::new(cell.x + 2.0, nr.y, CELL_W - 4.0, 22.0), Style::new(12.5, Weight::Normal, Align::Left), k.caret_on),
            None => c.text(&e.name, label, nr, 0xFFFF_FFFF),
        }
    }
    c.unclip();
    draw_scroll_bar(p, c, b, content_h(Mode::Grid, p.view.len(), b.w));
}

impl View {
    fn radius(&self) -> f32 {
        if self.restore.is_some() { 0.0 } else { RADIUS }
    }

    /// Lays the window out for a `w` x `h` client (DIP): the toolbar, the panes of the active tab and where each draws.
    fn layout(&mut self, w: f32, h: f32) {
        let g = geo(w, h, PREVIEW_W * self.preview_a.pos.clamp(0.0, 1.0));
        self.geo = g;
        let n = self.tabs[self.tab].panes.len();
        self.pane_rects = pane_areas(g.panes, n);
        let focus = self.tabs[self.tab].focus;
        for slot in 0..n {
            let area = self.pane_rects[slot];
            let p = if slot == focus { &mut self.p } else { &mut self.tabs[self.tab].panes[slot] };
            let (_, head, body) = pane_parts(area, p.mode, n > 1);
            p.head = head;
            p.body = body;
        }
    }

    fn draw(&mut self, c: &Canvas, w: f32, h: f32) {
        self.layout(w, h);
        let g = self.geo;
        let rad = self.radius();
        let full = R::new(0.0, 0.0, w, h);
        c.round(full, rad, SMOKE);
        // the sidebar a shade darker, inside the rounded corners
        c.clip(g.side);
        c.round(full, rad, 0x1A00_0000);
        c.unclip();
        c.fill(R::new(g.side.right(), 0.0, 1.0, h), white(0x1E));
        self.draw_side(c, g.side);
        self.draw_tabs(c, &g);
        self.draw_toolbar(c, &g);
        c.fill(R::new(g.side.right() + 1.0, TOP_H - 1.0, w - g.side.right() - 1.0, 1.0), white(0x1E));
        let n = self.tabs[self.tab].panes.len();
        let focus = self.tabs[self.tab].focus;
        let mut k = Kit { hwnd: self.hwnd, places: &self.places, icons: &mut self.icons, thumbs: &mut self.thumbs, asked: &mut self.asked, caret_on: self.caret_on };
        for slot in 0..n {
            let area = self.pane_rects[slot];
            let p = if slot == focus { &mut self.p } else { &mut self.tabs[self.tab].panes[slot] };
            draw_pane(c, &mut k, p, area, n > 1, slot == focus);
            if slot + 1 < n {
                c.fill(R::new(area.right(), area.y, 1.0, area.h), white(0x1E));
            }
        }
        if g.preview.w > 1.0 {
            self.draw_preview(c, g.preview);
        }
        if let Some(r) = self.drop_hot {
            c.round(r, 10.0, 0x307C_5CFF);
            c.outline(r, 10.0, 0xFF7C_5CFF, 2.0);
        }
        self.draw_foot(c, &g, w);
        c.outline(full, rad, white(0x40), 1.0);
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
                    let on = path.eq_ignore_ascii_case(&self.p.cur);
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

    /// The tab strip (each tab with its folder's name and a cross, then "+") and the window's buttons.
    fn draw_tabs(&mut self, c: &Canvas, g: &Geo) {
        self.tab_rects.clear();
        self.tab_x_rects.clear();
        let n = self.tabs.len();
        let plus_w = 30.0;
        let tw = ((g.tabs.w - plus_w - 6.0) / n as f32).clamp(0.0, TAB_W);
        let mut x = g.tabs.x;
        for t in 0..n {
            let r = R::new(x, g.tabs.y + 2.0, tw - 4.0, g.tabs.h - 4.0);
            let on = t == self.tab;
            let p = self.pane(t, self.tabs[t].focus);
            let title = p.title();
            if on {
                c.round(r, 10.0, white(0x24));
                c.outline(r, 10.0, white(0x1C), 1.0);
            }
            let ink = if on { 0xFFFF_FFFF } else { white(0x99) };
            c.icon(if self.tabs[t].panes.len() > 1 { Icon::Columns2 } else { Icon::Folder }, Style::icons(13.0, Align::Center), R::new(r.x + 8.0, r.y, 18.0, r.h), ink);
            let has_x = n > 1;
            c.text(&title, Style::new(12.5, if on { Weight::Semi } else { Weight::Normal }, Align::Left), R::new(r.x + 30.0, r.y, r.w - 30.0 - if has_x { 26.0 } else { 8.0 }, r.h), ink);
            if has_x {
                let xr = R::new(r.right() - 26.0, r.y + (r.h - 20.0) / 2.0, 20.0, 20.0);
                c.icon(Icon::X, Style::icons(12.0, Align::Center), xr, white(if on { 0xC0 } else { 0x70 }));
                self.tab_x_rects.push((xr, t));
            }
            self.tab_rects.push((r, t));
            x += tw;
        }
        let plus = R::new(x, g.tabs.y + (g.tabs.h - 26.0) / 2.0, 26.0, 26.0);
        c.icon(Icon::Plus, Style::icons(15.0, Align::Center), plus, white(0xB0));
        self.tab_rects.push((plus, usize::MAX));
        // minimize, maximize (restore when maximized), close
        let wb = Style::icons(15.0, Align::Center);
        c.icon(Icon::Minus, wb, g.min, white(0xC8));
        c.icon(if self.restore.is_some() { Icon::Copy } else { Icon::Square }, Style::icons(13.0, Align::Center), g.max, white(0xC8));
        c.icon(Icon::X, Style::icons(16.0, Align::Center), g.close, white(0xC8));
    }

    fn draw_toolbar(&mut self, c: &Canvas, g: &Geo) {
        let tool = Style::icons(18.0, Align::Center);
        let p = &self.p;
        c.icon(Icon::ChevronLeft, tool, g.back, if p.nav.back.is_empty() { white(0x50) } else { white(0xE0) });
        c.icon(Icon::ChevronRight, tool, g.fwd, if p.nav.fwd.is_empty() { white(0x50) } else { white(0xE0) });
        c.icon(Icon::ArrowUp, Style::icons(16.0, Align::Center), g.up, if parent_of(&p.cur).is_none() { white(0x50) } else { white(0xE0) });
        // the path, the last pieces first when it does not fit
        self.crumb_rects.clear();
        let parts = crumbs(&self.p.cur);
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
        let p = &self.p;
        let f = g.field;
        c.round(f, f.h / 2.0, if p.typing { white(0x26) } else { white(0x14) });
        if p.typing {
            c.outline(f, f.h / 2.0, white(0x30), 1.0);
        }
        c.icon(Icon::Search, Style::icons(14.0, Align::Center), R::new(f.x + 6.0, f.y, 24.0, f.h), white(0x99));
        let tr = R::new(f.x + 32.0, f.y, f.w - 42.0, f.h);
        c.clip(tr);
        if p.tb.text.is_empty() {
            c.text("Buscar nesta pasta", FIELD, tr, white(0x80));
            if p.typing && self.caret_on {
                c.fill(R::new(tr.x, tr.y + 8.0, 1.5, tr.h - 16.0), 0xFFFF_FFFF);
            }
        } else {
            let cx = ui::text_width(p.tb.before_caret(), FIELD);
            let shift = (cx - tr.w + 4.0).max(0.0);
            if p.tb.all {
                c.round(R::new(tr.x - shift, tr.y + 7.0, ui::text_width(&p.tb.text, FIELD), tr.h - 14.0), 4.0, 0x667C_5CFF);
            }
            c.text(&p.tb.text, FIELD, R::new(tr.x - shift, tr.y, tr.w + shift + 400.0, tr.h), 0xFFFF_FFFF);
            if p.typing && self.caret_on && !p.tb.all {
                c.fill(R::new(tr.x - shift + cx, tr.y + 8.0, 1.5, tr.h - 16.0), 0xFFFF_FFFF);
            }
        }
        c.unclip();
        for (r, icon, m) in [(g.list_btn, Icon::List, Mode::List), (g.grid_btn, Icon::LayoutGrid, Mode::Grid)] {
            let on = p.mode == m;
            if on {
                c.round(r, 8.0, white(0x26));
            }
            c.icon(icon, Style::icons(16.0, Align::Center), r, if on { 0xFFFF_FFFF } else { white(0xA6) });
        }
        let split = self.tabs[self.tab].panes.len() > 1;
        for (r, icon, on) in [(g.split_btn, Icon::Columns2, split), (g.preview_btn, Icon::PanelRight, self.preview_on)] {
            if on {
                c.round(r, 8.0, white(0x26));
            }
            c.icon(icon, Style::icons(16.0, Align::Center), r, if on { 0xFFFF_FFFF } else { white(0xA6) });
        }
    }

    /// The preview column: the selected item's picture (or text, or icon), its name and its details.
    fn draw_preview(&mut self, c: &Canvas, r: R) {
        c.fill(R::new(r.x, r.y, 1.0, r.h), white(0x1E));
        c.clip(r);
        let a = self.preview_a.pos.clamp(0.0, 1.0);
        c.fade(a);
        let inner = R::new(r.x + 18.0, r.y + 16.0, PREVIEW_W - 36.0, r.h - 32.0);
        let picked = self.p.sel.cur.and_then(|c| self.p.view.get(c)).map(|&i| self.p.all[i].clone());
        let Some(e) = picked else {
            let n = self.p.view.len();
            c.icon(Icon::Folder, Style::icons(40.0, Align::Center), R::new(inner.x, inner.y + inner.h / 2.0 - 70.0, inner.w, 50.0), white(0x50));
            c.text(&self.p.title(), Style::new(15.0, Weight::Semi, Align::Center), R::new(inner.x, inner.y + inner.h / 2.0 - 10.0, inner.w, 24.0), white(0xC0));
            c.text(&if n == 1 { "1 item".to_string() } else { format!("{n} itens") }, Style::new(12.5, Weight::Normal, Align::Center), R::new(inner.x, inner.y + inner.h / 2.0 + 16.0, inner.w, 20.0), white(0x80));
            c.unfade();
            c.unclip();
            return;
        };
        if self.preview.path != e.path {
            self.preview.load(&e);
        }
        // the picture: the worker's big thumbnail; a text file shows its first lines; anything else its icon
        let pic_h = (inner.h * 0.42).clamp(120.0, 260.0);
        let pic = R::new(inner.x, inner.y, inner.w, pic_h);
        if !e.dir && self.preview.img.is_none() {
            let mut k = Kit { hwnd: self.hwnd, places: &self.places, icons: &mut self.icons, thumbs: &mut self.thumbs, asked: &mut self.asked, caret_on: false };
            if let Some(b) = k.thumb(&c.dc, &e.path, preview::PICTURE_PX) {
                let s = unsafe { b.GetPixelSize() };
                self.preview.img = Some((b, s.width as f32, s.height as f32));
            }
        }
        let mut y = pic.bottom() + 14.0;
        match (&self.preview.img, &self.preview.text) {
            (Some((b, bw, bh)), _) => {
                let k = (pic.w / bw).min(pic.h / bh).min(1.5);
                let (fw, fh) = (bw * k, bh * k);
                let ir = R::new(pic.x + (pic.w - fw) / 2.0, pic.y + (pic.h - fh) / 2.0, fw, fh);
                c.bitmap(b, ir, 1.0);
                c.outline(ir, 6.0, white(0x30), 1.0);
            }
            (None, Some(lines)) => {
                c.round(pic, 10.0, 0xE6_0E0F_12); // near opaque: the glass behind would bleed through the code
                c.clip(pic.inset(10.0));
                let mono = Style::new(11.5, Weight::Normal, Align::Left);
                for (n, l) in lines.iter().enumerate() {
                    let ly = pic.y + 10.0 + n as f32 * 16.0;
                    if ly > pic.bottom() {
                        break;
                    }
                    c.text(l, mono, R::new(pic.x + 10.0, ly, pic.w * 3.0, 16.0), white(0xC8));
                }
                c.unclip();
            }
            _ => {
                let name = icon_name(&self.places, &self.p.reps, &e);
                if let Some(bm) = ui::icon_bitmap(&c.dc, &mut self.icons, &name, crate::icons::LARGE) {
                    let s = 96.0f32.min(pic.h);
                    c.bitmap(bm, R::new(pic.x + (pic.w - s) / 2.0, pic.y + (pic.h - s) / 2.0, s, s), 1.0);
                }
            }
        }
        c.text(&e.name, Style::new(15.0, Weight::Semi, Align::Center).wrapped(), R::new(inner.x, y, inner.w, 42.0), 0xFFFF_FFFF);
        y += 50.0;
        c.fill(R::new(inner.x, y, inner.w, 1.0), white(0x1E));
        y += 10.0;
        for (label, value) in &self.preview.info {
            if y + 22.0 > inner.bottom() {
                break;
            }
            c.text(label, Style::new(12.0, Weight::Normal, Align::Left), R::new(inner.x, y, 92.0, 22.0), white(0x80));
            c.text(value, Style::new(12.5, Weight::Normal, Align::Left), R::new(inner.x + 96.0, y, inner.w - 96.0, 22.0), white(0xE0));
            y += 24.0;
        }
        c.unfade();
        c.unclip();
    }

    fn draw_foot(&self, c: &Canvas, g: &Geo, w: f32) {
        c.fill(R::new(g.side.right() + 1.0, g.foot_line, w - g.side.right() - 1.0, 1.0), white(0x1E));
        let r = R::new(g.side.right() + 20.0, g.foot_line + 1.0, w - g.side.right() - 40.0, FOOT_H - 1.0);
        // a file operation running: its bar and words take the footer
        if let Some(job) = ops::progress() {
            let bar = R::new(r.x, r.y + (r.h - 4.0) / 2.0 + 9.0, (r.w * 0.36).min(260.0), 4.0);
            c.text(&job.label, Style::new(12.5, Weight::Semi, Align::Left), R::new(r.x, r.y - 4.0, r.w * 0.6, r.h), 0xFFFF_FFFF);
            c.round(bar, 2.0, white(0x24));
            if let Some(f) = job.fraction {
                c.round(R::new(bar.x, bar.y, bar.w * f.clamp(0.0, 1.0), bar.h), 2.0, 0xFF7C_5CFF);
            }
            c.text(&job.detail, Style::new(12.0, Weight::Normal, Align::Right), R::new(r.x, r.y, r.w - 30.0, r.h), white(0xA6));
            c.icon(Icon::X, Style::icons(13.0, Align::Center), R::new(r.right() - 22.0, r.y + (r.h - 22.0) / 2.0, 22.0, 22.0), white(0xC0));
            return;
        }
        match &self.status {
            Some(s) => c.text(s, Style::new(12.5, Weight::Semi, Align::Left), r, 0xFFFF_D27A),
            None => {
                let p = &self.p;
                let n = p.view.len();
                let k = p.sel.set.len();
                let mut s = if k > 0 { format!("{k} de {n} selecionado{}", if k == 1 { "" } else { "s" }) } else if n == 1 { "1 item".into() } else { format!("{n} itens") };
                if !p.free.is_empty() {
                    s.push_str(&format!("  \u{00B7}  {}", p.free));
                }
                c.text(&s, Style::new(12.0, Weight::Normal, Align::Left), r, white(0x99));
            }
        }
        c.text("Ctrl+T  Nova aba      Alt+P  Prévia      F2  Renomear", Style::new(12.0, Weight::Normal, Align::Right), r, white(0x80));
    }

    fn draw_ql(&mut self, c: &Canvas, w: f32, h: f32) {
        let t = self.ql.pos.clamp(0.0, 1.05);
        let full = R::new(0.0, 0.0, w, h);
        c.round(full, self.radius(), ((0xA0 as f32 * t.min(1.0)) as u32) << 24);
        let Some(i) = self.p.sel.cur.and_then(|p| self.p.view.get(p).copied()) else { return };
        let e = self.p.all[i].clone();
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
                let name = icon_name(&self.places, &self.p.reps, &e);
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
        if let Some(r) = shell::menu_msg(msg, wp, lp) {
            return Some(r);
        }
        match msg {
            WM_NCHITTEST => return Some(self.hit_nc(hwnd, lp)),
            WM_NCCALCSIZE if wp.0 != 0 => return Some(LRESULT(0)),
            WM_CLOSE => self.hide(),
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 != WA_INACTIVE && self.v.visible && self.v.p.rename.is_none() => {
                self.reload(); // back from another app: what it changed in the folder shows
                if let Some(o) = self.other_slot() {
                    let t = self.v.tab;
                    refresh(&mut self.v.tabs[t].panes[o]);
                }
                self.paint();
            }
            ops::WM_OPS => {
                if wp.0 == 1 {
                    self.on_ops_done();
                } else {
                    self.paint();
                }
            }
            WM_NCLBUTTONDBLCLK if wp.0 as u32 == HTCAPTION => {
                self.toggle_max();
                return Some(LRESULT(0));
            }
            WM_MBUTTONUP => {
                let (x, y) = self.to_dip(lp);
                self.middle_click(x, y);
                self.paint();
            }
            WM_LBUTTONUP => {
                let (x, y) = self.to_dip(lp);
                self.release(x, y);
            }
            WM_SIZE => {
                self.fit_client();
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
                rf_glass::set_options(hwnd.0 as isize, glass(self.win.scale, self.v.radius()));
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                return Some(LRESULT(0));
            }
            WM_TIMER => match wp.0 {
                T_CARET => {
                    self.v.caret_on = !self.v.caret_on;
                    if self.v.p.typing || self.v.p.rename.is_some() {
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
                    // the pane under the pointer scrolls, focused or not (the wheel's point is on the screen)
                    let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                    unsafe {
                        let _ = ScreenToClient(hwnd, &mut pt);
                    }
                    let (x, y) = (pt.x as f32 / self.win.scale, pt.y as f32 / self.win.scale);
                    let t = self.v.tab;
                    let q = match self.slot_at(x, y) {
                        Some(slot) if slot != self.v.tabs[t].focus => &mut self.v.tabs[t].panes[slot],
                        _ => &mut self.v.p,
                    };
                    q.target = (q.target - delta * 1.2).clamp(0.0, max_scroll(q));
                    self.animate();
                }
                return Some(LRESULT(0));
            }
            WM_MOUSEMOVE => {
                let (x, y) = self.to_dip(lp);
                // pressed on an item and moved away: the selection is dragged (out to any app, or into a pane, a tab, a place)
                if let Some((px, py)) = self.v.press
                    && wp.0 & 1 != 0 // MK_LBUTTON
                    && ((x - px).abs() > 6.0 || (y - py).abs() > 6.0)
                {
                    self.v.press = None;
                    let paths = self.selected_paths();
                    if !paths.is_empty() {
                        ui::defer(hwnd, move || {
                            let e = shell::start_drag(hwnd, &paths);
                            log::info!("explorer: drag of {} item(s) ended with effect {}", paths.len(), e.0);
                            with(|x| {
                                x.reload();
                                x.paint();
                            });
                        });
                    }
                }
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
    fn the_windows_explorer_is_known_by_its_file_name() {
        assert!(is_windows_explorer(r"C:\Windows\explorer.exe"));
        assert!(is_windows_explorer("EXPLORER.EXE"));
        assert!(!is_windows_explorer(r"C:\Apps\myexplorer.exe"));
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
        let g = geo(980.0, 620.0, 0.0);
        assert!(g.path.right() < g.field.x && g.field.right() < g.list_btn.x && g.grid_btn.right() < g.split_btn.x && g.split_btn.right() < g.preview_btn.x);
        assert!(g.tabs.right() < g.min.x && g.min.right() <= g.max.x && g.max.right() <= g.close.x && g.close.right() < 980.0);
        assert_eq!(g.preview.w, 0.0);
        let (l, h, b) = pane_parts(g.panes, Mode::List, false);
        assert!(l.h == 0.0 && b.y >= h.bottom() && b.bottom() <= g.foot_line);
        let gp = geo(980.0, 620.0, PREVIEW_W);
        assert_eq!(gp.panes.right(), gp.preview.x);
        assert!((gp.preview.right() - 980.0).abs() < 0.01);
        let two = pane_areas(gp.panes, 2);
        assert!((two[0].w - two[1].w).abs() < 0.01 && (two[1].right() - gp.panes.right()).abs() < 0.01 && two[0].right() < two[1].x);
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
