//! Background apps' icons (C#: Tray.cs + TrayFlyout). The C# app lets ManagedShell host the notification area; here `--tray-host` makes
//! DomGlass create its own `Shell_TrayWnd` and take the `WM_COPYDATA` that `Shell_NotifyIcon` sends (same wire format as ManagedShell and
//! the rustyfiles trayhost, MIT, D:\Projetos\rustyfiles-ref\crates\rf-win\src\tray_wire\notify.rs).
//!
//! The host is OFF by default: two windows of class `Shell_TrayWnd` fight over who receives the icons, and while the C# DomGlass (or
//! explorer) is running it already owns the notification area. Without the flag the arrow's flyout is empty and the bar shows no icons.
//! ponytail: with the host on, icons are not forwarded to explorer's own tray, so they vanish from it while DomGlass runs (ManagedShell
//! forwards them); icon rectangles (Shell_NotifyIconGetRect) are not answered, so an app's flyout may open at a default place.
//!
//! Every icon is on the bar or inside the arrow, in a fixed order, and both choices are saved (`%APPDATA%\DomGlass\tray-rs.txt`, until the
//! settings port takes over TrayOrder/TrayHidden). Left, right and double clicks are handed to the owning app.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PWSTR, Result, w};

use crate::panel::Content;
use crate::draw::{Fonts, Img, R, T, Ui};

// ---------- pure logic (tested below) ----------

/// The slot an icon keeps in the saved order: its GUID when it has one, else its exe (C#: Tray.KeyOf). The tooltip and the icon id
/// change at will ("CPU 73%"), so they are no key.
pub fn key_of(guid: &[u8; 16], path: &str, title: &str) -> String {
    if guid.iter().any(|b| *b != 0) {
        guid.iter().map(|b| format!("{b:02x}")).collect()
    } else if !path.is_empty() {
        path.to_string()
    } else {
        title.to_string()
    }
}

/// Keys saved before as "path:id:tooltip" become the exe path; duplicates collapse, the first one wins (C#: Tray.Migrate).
pub fn migrate(keys: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in keys {
        let lower = k.to_lowercase();
        let key = lower
            .find(".exe:")
            .filter(|&at| {
                let rest = &lower[at + 5..];
                let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
                digits > 0 && rest[digits..].starts_with(':')
            })
            .map(|at| k[..at + 4].to_string())
            .unwrap_or_else(|| k.clone());
        if !out.iter().any(|o| o.eq_ignore_ascii_case(&key)) {
            out.push(key);
        }
    }
    out
}

/// Index of `key` in the saved order, or `usize::MAX` (C#: Settings.Rank).
pub fn rank(order: &[String], key: &str) -> usize {
    order.iter().position(|o| o.eq_ignore_ascii_case(key)).unwrap_or(usize::MAX)
}

/// Items placed by the saved order; the ones not in it keep their relative place after (C#: Settings.SortBy). Stable.
pub fn sort_by<T>(items: Vec<T>, key: impl Fn(&T) -> String, order: &[String]) -> Vec<T> {
    let mut v: Vec<(usize, T)> = items.into_iter().enumerate().collect();
    v.sort_by_key(|(i, x)| (rank(order, &key(x)), *i));
    v.into_iter().map(|(_, x)| x).collect()
}

/// Hidden icons that a newer icon of the same window replaced (Task Manager adds a new CPU icon every second and hides the old one).
/// An app that only hides its icon for a while (no newer one) keeps it.
pub fn dead(icons: &[(isize, bool)]) -> Vec<usize> {
    (0..icons.len()).filter(|&k| icons[k].1 && icons[k + 1..].iter().any(|n| n.0 == icons[k].0)).collect()
}

/// Drag and drop: the icon goes to `index` on the bar (`to_bar`) or inside the arrow, and both choices are saved. Returns the new saved
/// order and hidden list; `bar` and `arrow` are the keys now shown (C#: Tray.MoveTo).
pub fn move_to(order: &[String], hidden: &[String], bar: &[String], arrow: &[String], key: &str, index: usize, to_bar: bool) -> (Vec<String>, Vec<String>) {
    let mut hidden: Vec<String> = hidden.iter().filter(|h| !h.eq_ignore_ascii_case(key)).cloned().collect();
    if !to_bar {
        hidden.push(key.to_string());
    }
    let others = |v: &[String]| -> Vec<String> { v.iter().filter(|k| *k != key).cloned().collect() };
    let (mut target, other) = if to_bar { (others(bar), others(arrow)) } else { (others(arrow), others(bar)) };
    target.insert(index.min(target.len()), key.to_string());
    let seq: Vec<String> = if to_bar { target.into_iter().chain(other).collect() } else { other.into_iter().chain(target).collect() };
    let mut new_order: Vec<String> = seq.clone();
    new_order.extend(order.iter().filter(|o| !seq.iter().any(|s| s.eq_ignore_ascii_case(o))).cloned());
    (new_order, hidden)
}

/// Where a dropped icon lands among `cells` (screen rects, reading order), not counting the dragged one: rows above the point, or the
/// same row and left of it (C#: the Drop handler's reading-order rule).
pub fn drop_index(cells: &[(i32, i32, i32, i32)], dragged: Option<usize>, at: (i32, i32)) -> usize {
    cells
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != dragged)
        .filter(|(_, c)| {
            let (mid_x, mid_y, half_h) = ((c.0 + c.2) as f32 / 2.0, (c.1 + c.3) as f32 / 2.0, (c.3 - c.1) as f32 / 2.0);
            mid_y < at.1 as f32 - half_h || ((mid_y - at.1 as f32).abs() <= half_h && mid_x < at.0 as f32)
        })
        .count()
}

/// Rows of the flyout's grid for `n` icons in 4 columns.
pub fn rows(n: usize) -> usize {
    n.div_ceil(4)
}

// ---------- the model ----------

pub struct Icon {
    hwnd: isize,
    uid: u32,
    guid: [u8; 16],
    callback: u32,
    version: u32,
    hidden: bool,
    hicon: isize,
    tip: String,
    path: String,
    pid: u32,
    img: Option<Rc<Img>>,
}

impl Icon {
    fn key(&self) -> String {
        key_of(&self.guid, &self.path, &self.tip)
    }
}

#[derive(Default)]
struct Model {
    icons: Vec<Icon>,
    order: Vec<String>,
    hidden: Vec<String>,
    loaded: bool,
}

thread_local! {
    static MODEL: RefCell<Model> = RefCell::new(Model::default());
    /// An icon is being dragged: the flyout must not close when the pointer leaves it.
    pub static DRAGGING: Cell<bool> = const { Cell::new(false) };
    static ZONES: RefCell<Vec<Zone>> = const { RefCell::new(Vec::new()) };
    static LAST_CLICK: RefCell<Option<(String, Instant)>> = const { RefCell::new(None) };
    static HOST: Cell<isize> = const { Cell::new(0) };
}

/// A place where a dragged icon can be dropped, in screen pixels, registered by whoever draws icons.
struct Zone {
    owner: isize,
    rect: RECT,
    to_bar: bool,
    cells: Vec<(i32, i32, i32, i32)>,
    keys: Vec<String>,
}

#[derive(Clone)]
pub struct IconView {
    pub key: String,
    pub img: Option<Rc<Img>>,
}

fn state_file() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("DomGlass").join("tray-rs.txt")
}

fn load_state(m: &mut Model) {
    if m.loaded {
        return;
    }
    m.loaded = true;
    let text = std::fs::read_to_string(state_file()).unwrap_or_default();
    let pick = |p: &str| -> Vec<String> { text.lines().filter_map(|l| l.strip_prefix(p)).map(str::to_string).collect() };
    m.order = migrate(&pick("order:"));
    m.hidden = migrate(&pick("hidden:"));
}

fn save_state(m: &Model) {
    let mut s = String::new();
    m.order.iter().for_each(|k| s.push_str(&format!("order:{k}\n")));
    m.hidden.iter().for_each(|k| s.push_str(&format!("hidden:{k}\n")));
    let path = state_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, s);
}

impl Model {
    /// The icons the apps want shown, in the saved order; first-seen ones are appended to it (and saved).
    fn sorted(&mut self) -> Vec<&Icon> {
        load_state(self);
        let mut changed = false;
        for i in self.icons.iter().filter(|i| !i.hidden) {
            if rank(&self.order, &i.key()) == usize::MAX {
                self.order.push(i.key());
                changed = true;
            }
        }
        if changed {
            save_state(self);
        }
        let v: Vec<&Icon> = self.icons.iter().filter(|i| !i.hidden).collect();
        sort_by(v, |i| i.key(), &self.order)
    }

    fn is_hidden_by_user(&self, key: &str) -> bool {
        self.hidden.iter().any(|h| h.eq_ignore_ascii_case(key))
    }
}

fn view(i: &Icon) -> IconView {
    IconView { key: i.key(), img: i.img.clone() }
}

/// (on the bar, inside the arrow)
pub fn views() -> (Vec<IconView>, Vec<IconView>) {
    MODEL.with_borrow_mut(|m| {
        let all: Vec<IconView> = m.sorted().into_iter().map(view).collect();
        let (hid, bar): (Vec<_>, Vec<_>) = all.into_iter().partition(|v| m.is_hidden_by_user(&v.key));
        (bar, hid)
    })
}

pub fn on_bar() -> Vec<IconView> {
    views().0
}

pub fn in_arrow() -> Vec<IconView> {
    views().1
}

pub fn move_icon(key: &str, index: usize, to_bar: bool) {
    MODEL.with_borrow_mut(|m| {
        let (bar, arrow): (Vec<String>, Vec<String>) = {
            let all: Vec<String> = m.sorted().into_iter().map(|i| i.key()).collect();
            let (h, b): (Vec<_>, Vec<_>) = all.into_iter().partition(|k| m.is_hidden_by_user(k));
            (b, h)
        };
        let (order, hidden) = move_to(&m.order, &m.hidden, &bar, &arrow, key, index, to_bar);
        m.order = order;
        m.hidden = hidden;
        save_state(m);
    });
    crate::panel::CHANGED.set(true);
    crate::bar::invalidate();
}

// ---------- icon pictures and clicks ----------

/// The icon drawn into 32x32 premultiplied BGRA (an icon without alpha becomes opaque).
fn render(hicon: isize) -> Option<Img> {
    const N: i32 = 32;
    unsafe {
        let dc = CreateCompatibleDC(None);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: N,
                biHeight: -N,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, bmp.into());
        let ok = DrawIconEx(dc, 0, 0, HICON(hicon as *mut _), N, N, 0, None, DI_NORMAL).is_ok();
        let mut px = std::slice::from_raw_parts(bits as *const u8, (N * N * 4) as usize).to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        if !ok {
            return None;
        }
        if px.chunks_exact(4).all(|p| p[3] == 0) {
            // no alpha channel: whatever was drawn is opaque
            px.chunks_exact_mut(4).filter(|p| p[..3].iter().any(|c| *c != 0)).for_each(|p| p[3] = 255);
        }
        Some(Img { w: N as u32, h: N as u32, px })
    }
}

fn exe_of(hwnd: isize) -> (String, u32) {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
        if pid == 0 {
            return (String::new(), 0);
        }
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return (String::new(), pid) };
        let mut buf = [0u16; 520];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        (if ok { String::from_utf16_lossy(&buf[..n as usize]) } else { String::new() }, pid)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Click {
    Left,
    Right,
    Double,
}

/// The messages an app expects for a click on its icon. Version 4: wParam = pointer position, lParam = message and icon id; before:
/// wParam = icon id, lParam = message. Returns (message, wParam, lParam) in sending order.
pub fn click_messages(version: u32, uid: u32, click: Click, at: (i32, i32)) -> Vec<(u32, usize, isize)> {
    let msgs: &[u32] = match click {
        Click::Left => &[WM_LBUTTONDOWN, WM_LBUTTONUP],
        Click::Right => &[WM_RBUTTONDOWN, WM_RBUTTONUP],
        Click::Double => &[WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP],
    };
    let mut out: Vec<(u32, usize, isize)> = msgs.iter().map(|&m| (m, 0, 0)).collect();
    match click {
        Click::Left => out.push((0x400, 0, 0)),                // NIN_SELECT
        Click::Right => out.push((WM_CONTEXTMENU, 0, 0)),
        Click::Double => {}
    }
    for (m, w, l) in out.iter_mut() {
        if version >= 4 {
            *w = ((at.1 as usize & 0xFFFF) << 16) | (at.0 as usize & 0xFFFF);
            *l = (((uid & 0xFFFF) << 16) | (*m & 0xFFFF)) as isize;
        } else {
            *w = uid as usize;
            *l = *m as isize;
        }
    }
    // version 0 has no NIN_SELECT / WM_CONTEXTMENU
    if version < 4 {
        out.retain(|(m, _, _)| *m != 0x400 && *m != WM_CONTEXTMENU);
    }
    out
}

/// Hands a click to the app that owns the icon. Double: two left clicks inside the system's double click time.
pub fn forward(key: &str, click: Click) {
    let click = if click == Click::Left {
        let double = LAST_CLICK.with_borrow(|l| l.as_ref().is_some_and(|(k, t)| k == key && t.elapsed() < Duration::from_millis(unsafe { GetDoubleClickTime() } as u64)));
        LAST_CLICK.set(Some((key.to_string(), Instant::now())));
        if double { Click::Double } else { Click::Left }
    } else {
        click
    };
    let target = MODEL.with_borrow(|m| m.icons.iter().find(|i| i.key() == key).map(|i| (i.hwnd, i.uid, i.callback, i.version, i.pid)));
    let Some((hwnd, uid, cb, version, pid)) = target else { return };
    let mut p = POINT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p);
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
        for (m, w, l) in click_messages(version, uid, click, (p.x, p.y)) {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), cb, WPARAM(w), LPARAM(l));
            let _ = m;
        }
    }
}

// ---------- drop zones ----------

/// Whoever draws icons tells where they are (screen px), every frame, so a drag can end over another window.
pub fn register_zone(owner: isize, rect: RECT, to_bar: bool, cells: Vec<(i32, i32, i32, i32)>, keys: Vec<String>) {
    ZONES.with_borrow_mut(|z| {
        z.retain(|x| !(x.owner == owner && x.to_bar == to_bar));
        z.push(Zone { owner, rect, to_bar, cells, keys });
    });
}

pub fn forget_zones(owner: isize) {
    ZONES.with_borrow_mut(|z| z.retain(|x| x.owner != owner));
}

/// A drag of `key` ended at screen point `at`: move it where it was dropped. `chevron` rects drop it inside the arrow.
pub fn drop_at(key: &str, at: (i32, i32), chevrons: &[RECT]) {
    if chevrons.iter().any(|r| at.0 >= r.left && at.0 < r.right && at.1 >= r.top && at.1 < r.bottom) {
        move_icon(key, usize::MAX, false);
        return;
    }
    let hit = ZONES.with_borrow(|zs| {
        zs.iter()
            .find(|z| at.0 >= z.rect.left && at.0 < z.rect.right && at.1 >= z.rect.top && at.1 < z.rect.bottom)
            .map(|z| (z.to_bar, drop_index(&z.cells, z.keys.iter().position(|k| k == key), at)))
    });
    if let Some((to_bar, index)) = hit {
        move_icon(key, index, to_bar);
    }
}

// ---------- the host: Shell_NotifyIcon over WM_COPYDATA ----------

const NOTIFY_SIGNATURE: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;
const NIF_STATE: u32 = 0x8;
const NIF_GUID: u32 = 0x20;
const NIS_HIDDEN: u32 = 0x1;
// offsets into the block, handles are the low 32 bits
const OFF_HWND: usize = 12;
const OFF_UID: usize = 16;
const OFF_FLAGS: usize = 20;
const OFF_CALLBACK: usize = 24;
const OFF_ICON: usize = 28;
const OFF_TIP: usize = 32;
const OFF_STATE: usize = 288;
const OFF_STATE_MASK: usize = 292;
const OFF_VERSION: usize = 808;
const OFF_GUID: usize = 944;
const MIN_LEN: usize = OFF_TIP + 256;

fn u32_at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).unwrap_or(0)
}

fn wide_at(b: &[u8], o: usize, units: usize) -> String {
    let u: Vec<u16> = b.get(o..).unwrap_or(&[]).chunks_exact(2).take(units).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
    String::from_utf16_lossy(&u)
}

/// A 32-bit handle sent over the wire becomes a real one by sign extension.
pub fn handle(h: u32) -> isize {
    h as i32 as isize
}

/// One `Shell_NotifyIcon` block: what the app asked.
#[derive(Debug, PartialEq)]
pub struct Notify {
    pub message: u32,
    pub hwnd: u32,
    pub uid: u32,
    pub flags: u32,
    pub callback: u32,
    pub icon: u32,
    pub tip: String,
    pub state: u32,
    pub state_mask: u32,
    pub version: u32,
    pub guid: [u8; 16],
}

pub fn parse(bytes: &[u8]) -> Option<Notify> {
    if bytes.len() < MIN_LEN || u32_at(bytes, 0) != NOTIFY_SIGNATURE {
        return None;
    }
    let mut guid = [0u8; 16];
    if let Some(g) = bytes.get(OFF_GUID..OFF_GUID + 16) {
        guid.copy_from_slice(g);
    }
    Some(Notify {
        message: u32_at(bytes, 4),
        hwnd: u32_at(bytes, OFF_HWND),
        uid: u32_at(bytes, OFF_UID),
        flags: u32_at(bytes, OFF_FLAGS),
        callback: u32_at(bytes, OFF_CALLBACK),
        icon: u32_at(bytes, OFF_ICON),
        tip: wide_at(bytes, OFF_TIP, 128),
        state: u32_at(bytes, OFF_STATE),
        state_mask: u32_at(bytes, OFF_STATE_MASK),
        version: u32_at(bytes, OFF_VERSION),
        guid,
    })
}

fn apply(n: Notify) -> bool {
    let hwnd = handle(n.hwnd);
    let uses_guid = n.flags & NIF_GUID != 0 && n.guid.iter().any(|b| *b != 0);
    MODEL.with_borrow_mut(|m| {
        let at = m.icons.iter().position(|i| if uses_guid { i.guid == n.guid } else { i.hwnd == hwnd && i.uid == n.uid });
        match n.message {
            NIM_DELETE => {
                if let Some(at) = at {
                    let old = m.icons.remove(at);
                    log::info!("tray: {} left (NIM_DELETE)", old.key());
                    unsafe {
                        let _ = DestroyIcon(HICON(old.hicon as *mut _));
                    }
                }
            }
            NIM_ADD | NIM_MODIFY => {
                let at = at.unwrap_or_else(|| {
                    let (path, pid) = exe_of(hwnd);
                    log::info!("tray: icon from {path} ({})", if n.message == NIM_ADD { "add" } else { "modify" });
                    m.icons.push(Icon { hwnd, uid: n.uid, guid: if uses_guid { n.guid } else { [0; 16] }, callback: 0, version: 0, hidden: false, hicon: 0, tip: String::new(), path, pid, img: None });
                    m.icons.len() - 1
                });
                let i = &mut m.icons[at];
                i.hwnd = hwnd;
                if n.flags & NIF_MESSAGE != 0 {
                    i.callback = n.callback;
                }
                if n.flags & NIF_TIP != 0 {
                    i.tip = n.tip.clone();
                }
                if n.flags & NIF_STATE != 0 && n.state_mask & NIS_HIDDEN != 0 {
                    i.hidden = n.state & NIS_HIDDEN != 0;
                }
                if n.flags & NIF_ICON != 0 {
                    let fresh = unsafe { CopyIcon(HICON(handle(n.icon) as *mut _)) }.ok();
                    if let Some(h) = fresh {
                        if i.hicon != 0 {
                            unsafe {
                                let _ = DestroyIcon(HICON(i.hicon as *mut _));
                            }
                        }
                        i.hicon = h.0 as isize;
                        i.img = render(i.hicon).map(Rc::new);
                    }
                }
            }
            NIM_SETVERSION => {
                if let Some(at) = at {
                    m.icons[at].version = n.version;
                }
            }
            _ => {}
        }
        // hidden icons a newer one of the same window replaced
        let gone = dead(&m.icons.iter().map(|i| (i.hwnd, i.hidden)).collect::<Vec<_>>());
        for k in gone.into_iter().rev() {
            let old = m.icons.remove(k);
            log::info!("tray: {} left (replaced by a newer icon of its window)", old.key());
            unsafe {
                let _ = DestroyIcon(HICON(old.hicon as *mut _));
            }
        }
    });
    crate::panel::CHANGED.set(true);
    crate::bar::invalidate();
    true
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA && lp.0 != 0 {
        let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
        // dwData 1 = Shell_NotifyIcon; 0 (AppBar) and the rest are the shell's business, not ours
        if cds.dwData == 1 && !cds.lpData.is_null() {
            let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
            if let Some(n) = parse(bytes) {
                return LRESULT(apply(n) as isize);
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// `--tray-host`: creates the `Shell_TrayWnd` and tells the apps to send their icons again.
pub fn start_host() -> Result<()> {
    unsafe {
        let hi = GetModuleHandleW(None)?;
        let wc = WNDCLASSW { lpfnWndProc: Some(host_proc), hInstance: hi.into(), lpszClassName: w!("Shell_TrayWnd"), ..Default::default() };
        if RegisterClassW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        // Topmost: Shell_NotifyIcon finds the host with FindWindow, which returns the first Shell_TrayWnd in z-order, and explorer's
        // (hidden but still alive) taskbar is topmost. A plain popup sits behind it and every icon goes to explorer.
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST, w!("Shell_TrayWnd"), w!(""), WS_POPUP, 0, 0, 1, 1, None, None, Some(hi.into()), None)?;
        HOST.set(hwnd.0 as isize);
        claim_host(hwnd);
    }
    log::info!("tray: host on, Shell_TrayWnd created");
    Ok(())
}

/// Puts the host first among the `Shell_TrayWnd`s and asks every app to send its icons again.
/// Explorer's own taskbar goes to HWND_BOTTOM, which also drops its topmost flag (ManagedShell's SetWindowsTrayBottommost): it is
/// hidden anyway, and otherwise it re-asserts topmost now and then, takes the icons back and every app re-sends them in a loop.
fn claim_host(hwnd: HWND) {
    unsafe {
        let mut h = HWND::default();
        while let Ok(t) = FindWindowExW(None, Some(h), w!("Shell_TrayWnd"), None) {
            if t != hwnd {
                let _ = SetWindowPos(t, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            h = t;
        }
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let _ = PostMessageW(Some(HWND_BROADCAST), created, WPARAM(0), LPARAM(0));
    }
}

/// True when `FindWindow("Shell_TrayWnd")`, the lookup `Shell_NotifyIcon` does, lands on our host.
fn host_is_first(h: isize) -> bool {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.is_ok_and(|f| f.0 as isize == h)
}

/// The host leaves: apps that sent their icons here send them again to whoever owns the taskbar now (explorer), through the same
/// `TaskbarCreated` broadcast, so no icon is lost to the Windows tray when DomGlass exits.
pub fn stop_host() {
    let h = HOST.get();
    if h == 0 {
        return;
    }
    unsafe {
        let _ = DestroyWindow(HWND(h as *mut _));
        let created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let _ = PostMessageW(Some(HWND_BROADCAST), created, WPARAM(0), LPARAM(0));
    }
    HOST.set(0);
}

/// Every 500 ms: icons whose window is gone leave (explorer does the same).
pub fn tick() {
    // explorer re-asserts its taskbar as topmost (restart, display change): take the place back, or new icons go to it
    let h = HOST.get();
    if h != 0 && !host_is_first(h) {
        log::warn!("tray: explorer's Shell_TrayWnd came first, claiming the host back");
        claim_host(HWND(h as *mut _));
    }
    let changed = MODEL.with_borrow_mut(|m| {
        let before = m.icons.len();
        m.icons.retain(|i| {
            let alive = i.hwnd == 0 || unsafe { IsWindow(Some(HWND(i.hwnd as *mut _))).as_bool() };
            if !alive {
                log::info!("tray: {} left (its window is gone)", i.key());
            }
            alive
        });
        m.icons.len() != before
    });
    if changed {
        crate::panel::CHANGED.set(true);
        crate::bar::invalidate();
    }
}

// ---------- the flyout ----------

const COLS: usize = 4;
const CELL_W: f32 = 44.0;
const CELL_H: f32 = 40.0;
const ICON: f32 = 20.0;
const FLY_W: f32 = COLS as f32 * CELL_W + 16.0 + 2.0;
const EMPTY_TEXT: &str = "Arraste ícones da barra para cá para guardá-los aqui";

pub struct Flyout {
    icons: Vec<IconView>,
    empty_h: f32,
    press: Option<(String, (f32, f32))>,
    drag: Option<String>,
}

impl Flyout {
    pub fn new() -> Flyout {
        Flyout { icons: Vec::new(), empty_h: 0.0, press: None, drag: None }
    }
}

impl Content for Flyout {
    fn radius(&self) -> f32 {
        8.0
    }

    fn size(&self) -> (f32, f32) {
        let grid = if self.icons.is_empty() { self.empty_h + 28.0 } else { rows(self.icons.len()) as f32 * CELL_H };
        (FLY_W, 1.0 + 8.0 + grid + 8.0 + 1.0)
    }

    fn open(&mut self, _work_h: f32, fonts: &Fonts) {
        self.icons = in_arrow();
        self.empty_h = fonts.measure(EMPTY_TEXT, &T::ui(13.0).wrapped(), FLY_W - 2.0 - 28.0).1;
        self.press = None;
        self.drag = None;
    }

    fn close(&mut self) {
        DRAGGING.set(false);
    }

    fn tick(&mut self, _fonts: &Fonts) -> bool {
        let now = in_arrow();
        let changed = now.iter().map(|i| &i.key).ne(self.icons.iter().map(|i| &i.key));
        if changed && self.drag.is_none() {
            self.icons = now;
        }
        changed
    }

    fn centered_on_cursor(&self) -> bool {
        true
    }

    /// Right-clicking hands the focus to the app's menu: stay open, close on a click outside (C#: StayOnDeactivate).
    fn stay_open(&self) -> bool {
        true
    }

    fn frame(&mut self, ui: &Ui) {
        if self.icons.is_empty() {
            ui.text(EMPTY_TEXT, R::new(15.0, 9.0 + 14.0, FLY_W - 30.0, self.empty_h), T::ui(13.0).alpha(0.55).wrapped());
        }
        let mut cells = Vec::new();
        let mut keys = Vec::new();
        for (i, icon) in self.icons.iter().enumerate() {
            let cell = R::new(1.0 + 8.0 + (i % COLS) as f32 * CELL_W, 1.0 + 8.0 + (i / COLS) as f32 * CELL_H, CELL_W, CELL_H);
            let dim = self.drag.as_deref() == Some(icon.key.as_str());
            if !dim {
                ui.hover_plate(cell, 8.0, 0x26 as f32 / 255.0);
            }
            if let Some(img) = &icon.img {
                ui.bitmap_alpha(R::new(cell.l + (CELL_W - ICON) / 2.0, cell.t + (CELL_H - ICON) / 2.0, ICON, ICON), img, if dim { 0.35 } else { 1.0 });
            }
            cells.push(ui.to_screen(cell));
            keys.push(icon.key.clone());
            if ui.pressed.is_some_and(|(x, y)| cell.contains(x, y)) {
                self.press = Some((icon.key.clone(), (ui.pressed.map_or(0.0, |p| p.0), ui.pressed.map_or(0.0, |p| p.1))));
            }
            if ui.right_clicked.is_some_and(|(x, y)| cell.contains(x, y)) {
                forward(&icon.key, Click::Right);
            }
        }
        let whole = ui.to_screen(R::new(0.0, 0.0, ui.size.0, ui.size.1));
        register_zone(ui.window, RECT { left: whole.0, top: whole.1, right: whole.2, bottom: whole.3 }, false, cells, keys);
        // a press that moves becomes a drag instead of a click on the app
        if let (Some((key, from)), Some(at)) = (&self.press, ui.mouse) {
            if ui.down && self.drag.is_none() && ((at.0 - from.0).abs() >= 6.0 || (at.1 - from.1).abs() >= 6.0) {
                self.drag = Some(key.clone());
                DRAGGING.set(true);
            }
        }
        if !ui.down {
            if let Some(key) = self.drag.take() {
                DRAGGING.set(false);
                if let Some(p) = ui.cursor {
                    drop_at(&key, p, &crate::bar::chevron_rects());
                }
                self.icons = in_arrow();
            } else if ui.clicked.is_some() {
                if let Some((key, _)) = self.press.take() {
                    let at = ui.clicked.unwrap_or((0.0, 0.0));
                    if self.icons.iter().position(|i| i.key == key).is_some_and(|k| {
                        R::new(1.0 + 8.0 + (k % COLS) as f32 * CELL_W, 1.0 + 8.0 + (k / COLS) as f32 * CELL_H, CELL_W, CELL_H).contains(at.0, at.1)
                    }) {
                        forward(&key, Click::Left);
                    }
                }
            }
            self.press = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn the_key_is_the_guid_then_the_exe_then_the_title() {
        let mut g = [0u8; 16];
        assert_eq!(key_of(&g, r"C:\a\b.exe", "tip"), r"C:\a\b.exe");
        assert_eq!(key_of(&g, "", "tip"), "tip");
        g[0] = 0xAB;
        assert!(key_of(&g, r"C:\a\b.exe", "tip").starts_with("ab00"));
    }

    #[test]
    fn old_keys_with_id_and_tooltip_become_the_exe() {
        let keys = s(&[r"C:\x\Taskmgr.exe:12:CPU 73%", r"C:\x\taskmgr.EXE:99:CPU 10%", "guid-1", r"C:\x\plain.exe"]);
        assert_eq!(migrate(&keys), s(&[r"C:\x\Taskmgr.exe", "guid-1", r"C:\x\plain.exe"]));
        assert_eq!(migrate(&s(&[r"C:\x\a.exe:notanumber:x"])), s(&[r"C:\x\a.exe:notanumber:x"]));
    }

    #[test]
    fn unknown_icons_keep_their_relative_place_after_the_saved_ones() {
        let order = s(&["b", "a"]);
        let sorted = sort_by(vec!["x", "a", "y", "b"], |k| k.to_string(), &order);
        assert_eq!(sorted, vec!["b", "a", "x", "y"]);
    }

    #[test]
    fn a_hidden_icon_is_dead_only_when_a_newer_one_of_its_window_exists() {
        // Task Manager: icon 1 hidden then replaced by icon 2 of the same window
        assert_eq!(dead(&[(7, true), (7, false)]), vec![0]);
        assert_eq!(dead(&[(7, true), (8, false)]), Vec::<usize>::new());
        assert_eq!(dead(&[(7, false), (7, false)]), Vec::<usize>::new());
    }

    #[test]
    fn moving_to_the_bar_unhides_and_puts_it_at_the_index() {
        let (order, hidden) = move_to(&s(&["a", "b", "c"]), &s(&["c"]), &s(&["a", "b"]), &s(&["c"]), "c", 1, true);
        assert_eq!(order, s(&["a", "c", "b"]));
        assert!(hidden.is_empty());
    }

    #[test]
    fn moving_into_the_arrow_hides_it_and_keeps_the_bar_first() {
        let (order, hidden) = move_to(&s(&["a", "b", "c"]), &[], &s(&["a", "b", "c"]), &[], "a", usize::MAX, false);
        assert_eq!(order, s(&["b", "c", "a"]));
        assert_eq!(hidden, s(&["a"]));
    }

    #[test]
    fn the_drop_index_counts_the_cells_before_the_point_in_reading_order() {
        // two rows of two cells, 40x40 each
        let cells = [(0, 0, 40, 40), (40, 0, 80, 40), (0, 40, 40, 80), (40, 40, 80, 80)];
        assert_eq!(drop_index(&cells, None, (5, 10)), 0);
        assert_eq!(drop_index(&cells, None, (60, 10)), 1);
        assert_eq!(drop_index(&cells, None, (5, 60)), 2);
        assert_eq!(drop_index(&cells, None, (79, 79)), 4);
        // the dragged one does not count
        assert_eq!(drop_index(&cells, Some(0), (60, 10)), 0);
    }

    #[test]
    fn a_notify_block_is_read_from_the_wire_layout() {
        let mut b = vec![0u8; 8 + 0x3BC];
        b[0..4].copy_from_slice(&NOTIFY_SIGNATURE.to_le_bytes());
        b[4..8].copy_from_slice(&NIM_ADD.to_le_bytes());
        b[OFF_HWND..OFF_HWND + 4].copy_from_slice(&0xFFFF_FF01u32.to_le_bytes());
        b[OFF_UID..OFF_UID + 4].copy_from_slice(&7u32.to_le_bytes());
        b[OFF_FLAGS..OFF_FLAGS + 4].copy_from_slice(&(NIF_TIP | NIF_MESSAGE).to_le_bytes());
        for (i, c) in "Olá".encode_utf16().enumerate() {
            b[OFF_TIP + i * 2..OFF_TIP + i * 2 + 2].copy_from_slice(&c.to_le_bytes());
        }
        let n = parse(&b).expect("a valid block");
        assert_eq!((n.message, n.uid, n.tip.as_str()), (NIM_ADD, 7, "Olá"));
        assert_eq!(handle(n.hwnd), -255);
        // a wrong signature or a short block is refused
        b[0] = 0;
        assert!(parse(&b).is_none());
        assert!(parse(&[0u8; 20]).is_none());
    }

    #[test]
    fn a_left_click_tells_a_version_4_app_the_position_and_the_icon() {
        let m = click_messages(4, 9, Click::Left, (100, 20));
        assert_eq!(m.len(), 3);
        assert_eq!(m[0].0, WM_LBUTTONDOWN);
        assert_eq!(m[0].1, (20 << 16) | 100);
        assert_eq!(m[0].2 as u32, (9 << 16) | WM_LBUTTONDOWN);
        let old = click_messages(0, 9, Click::Left, (100, 20));
        assert_eq!(old.iter().map(|x| x.0).collect::<Vec<_>>(), vec![WM_LBUTTONDOWN, WM_LBUTTONUP]);
        assert_eq!((old[0].1, old[0].2), (9, WM_LBUTTONDOWN as isize));
    }

    #[test]
    fn the_grid_has_four_columns() {
        assert_eq!((rows(0), rows(4), rows(5), rows(9)), (0, 1, 2, 3));
    }
}
