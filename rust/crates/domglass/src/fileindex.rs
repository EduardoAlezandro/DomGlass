//! DomGlass's own file index (C#: FileIndex): every file and folder on the fixed drives (minus noise), compact in RAM and on disk.
//! Entry i: name = blob[start[i]..start[i+1]), parent = entry of its folder (-1 = drive root), stamp = (minutes since 2000 << 1) | isFolder,
//! or -1 once deleted. Paths are rebuilt from the parent chain. Names are Latin-1 bytes (1 byte per char for pt-BR names); any other
//! UTF-16 unit becomes 4 bytes: 0x8X 0x9X 0x9X 0x9X. The file format is the C#'s ("DIX1"), so files.idx serves both apps.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetLogicalDrives, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
use windows::core::HSTRING;

const MAGIC: i32 = 0x3158_4944; // "DIX1"
const ATTR_HIDDEN_SYSTEM: u32 = 0x2 | 0x4;
const ATTR_DIR: u32 = 0x10;
const ATTR_REPARSE: u32 = 0x400;
/// 2000-01-01 as a FILETIME (100 ns since 1601).
const FILETIME_2000: i64 = 125_911_584_000_000_000;

/// Byte to lowercase without accent ("É" -> "e"). Escape bytes (0x80 to 0x9F) stay as they are.
const fn fold_byte(b: u8) -> u8 {
    match b {
        0x80..=0x9F => b,
        b'A'..=b'Z' => b + 32,
        0xC0..=0xC5 | 0xE0..=0xE5 => b'a',
        0xC7 | 0xE7 => b'c',
        0xC8..=0xCB | 0xE8..=0xEB => b'e',
        0xCC..=0xCF | 0xEC..=0xEF => b'i',
        0xD1 | 0xF1 => b'n',
        0xD2..=0xD6 | 0xF2..=0xF6 => b'o',
        0xD9..=0xDC | 0xF9..=0xFC => b'u',
        0xDD | 0xFD | 0xFF => b'y',
        0xC6 => 0xE6,
        0xD0 => 0xF0,
        0xD8 => 0xF8,
        0xDE => 0xFE,
        _ => b,
    }
}

static FOLD: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = fold_byte(i as u8);
        i += 1;
    }
    t
};

fn encode(s: &str, dst: &mut Vec<u8>) {
    for c in s.encode_utf16() {
        if c < 0x80 || (c > 0x9F && c < 0x100) {
            dst.push(c as u8);
        } else {
            dst.extend_from_slice(&[0x80 | (c >> 12) as u8, 0x90 | ((c >> 8) & 0xF) as u8, 0x90 | ((c >> 4) & 0xF) as u8, 0x90 | (c & 0xF) as u8]);
        }
    }
}

// ponytail: non-Latin letters (Greek, Cyrillic...) match case-sensitively; extend the folding table if anyone needs it.
fn key(word: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(word.len() * 2);
    encode(word, &mut b);
    b.iter_mut().for_each(|x| *x = FOLD[*x as usize]);
    b
}

fn stamp(minutes: i64, dir: bool) -> i32 {
    ((minutes.clamp(0, (i32::MAX >> 1) as i64) as i32) << 1) | dir as i32
}

/// Minutes since 2000 of a FILETIME.
fn minutes_of(filetime: u64) -> i64 {
    (filetime as i64 - FILETIME_2000) / 600_000_000
}

// Folders starting with a dot (.git, .vs, .omc, .claude, .gradle, .venv...) are hidden by convention and skipped too.
const NOISE: [&str; 8] = ["appdata", "node_modules", "obj", "bin", "build", "__pycache__", "$recycle.bin", "system volume information"];
const ROOT_NOISE: [&str; 4] = ["windows", "program files", "program files (x86)", "programdata"];

fn is_noise(name: &str, at_root: bool, dir: bool) -> bool {
    if !dir {
        return false;
    }
    let l = name.to_lowercase();
    name.starts_with('.') || NOISE.contains(&l.as_str()) || (at_root && ROOT_NOISE.contains(&l.as_str()))
}

/// Is a folder above `path` noise? (The item itself is checked once we know if it is a folder.)
fn noisy_path(path: &str) -> bool {
    let s: Vec<&str> = path.split('\\').collect();
    (1..s.len().saturating_sub(1)).any(|i| is_noise(s[i], i == 1, true))
}

/// `C:\a\b` -> `C:\a`; `C:\a` -> `C:`; `C:` -> None.
fn dir_name(path: &str) -> Option<&str> {
    let t = path.trim_end_matches('\\');
    t.rfind('\\').map(|i| &t[..i])
}

fn file_name(path: &str) -> &str {
    let t = path.trim_end_matches('\\');
    t.rfind('\\').map_or(t, |i| &t[i + 1..])
}

#[derive(Default)]
pub struct FileIndex {
    start: Vec<i32>,
    parent: Vec<i32>,
    stamp: Vec<i32>,
    blob: Vec<u8>,
    /// Folded byte histogram: a query scans for its rarest byte.
    freq: Vec<u64>,
    /// folder path (lowercase) -> entry, -1 = not indexed
    dirs: HashMap<String, i32>,
}

impl FileIndex {
    pub fn new() -> FileIndex {
        FileIndex { start: vec![0], freq: vec![0; 256], ..Default::default() }
    }

    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.parent.len()
    }

    /// Adds an entry (`minutes` since 2000) and returns its number.
    pub fn add(&mut self, par: i32, name: &str, dir: bool, minutes: i64) -> i32 {
        self.add_stamped(par, name, stamp(minutes, dir))
    }

    fn add_stamped(&mut self, par: i32, name: &str, st: i32) -> i32 {
        encode(name, &mut self.blob);
        self.start.push(self.blob.len() as i32);
        self.parent.push(par);
        self.stamp.push(st);
        self.parent.len() as i32 - 1
    }

    /// Drops spare capacity left by growing, and counts the bytes for the query planner.
    pub fn trim(&mut self) {
        self.start.shrink_to_fit();
        self.parent.shrink_to_fit();
        self.stamp.shrink_to_fit();
        self.blob.shrink_to_fit();
        self.histogram();
    }

    fn histogram(&mut self) {
        let mut f = vec![0u64; 256];
        for &b in &self.blob {
            f[FOLD[b as usize] as usize] += 1;
        }
        self.freq = f;
    }

    fn name(&self, e: usize) -> String {
        let (mut p, end) = (self.start[e] as usize, self.start[e + 1] as usize);
        let mut u: Vec<u16> = Vec::with_capacity(end - p);
        while p < end {
            let b = self.blob[p];
            if (0x80..=0x8F).contains(&b) && p + 3 < end {
                u.push(((b as u16 & 0xF) << 12) | ((self.blob[p + 1] as u16 & 0xF) << 8) | ((self.blob[p + 2] as u16 & 0xF) << 4) | (self.blob[p + 3] as u16 & 0xF));
                p += 4;
            } else {
                u.push(b as u16);
                p += 1;
            }
        }
        String::from_utf16_lossy(&u)
    }

    /// Full path, or None if the entry or a folder above it is deleted.
    fn path_of(&self, mut e: i32) -> Option<String> {
        let mut parts = Vec::new();
        while e >= 0 {
            if self.stamp[e as usize] < 0 {
                return None;
            }
            parts.push(self.name(e as usize));
            e = self.parent[e as usize];
        }
        parts.reverse();
        Some(if parts.len() == 1 { format!("{}\\", parts[0]) } else { parts.join("\\") })
    }

    // ---------------------------------------------------------------- search

    /// Every word must be in the name (case and accents ignored); newest first.
    pub fn find(&self, query: &str, max: usize) -> Vec<(String, bool)> {
        let keys: Vec<Vec<u8>> = query.split(' ').filter(|w| !w.is_empty()).map(key).filter(|k| !k.is_empty()).collect();
        if keys.is_empty() || max == 0 || self.freq.len() < 256 {
            return Vec::new();
        }
        // jump through the blob one occurrence of the rarest query byte at a time; only those names get checked
        let Some(anchor) = keys.iter().flatten().copied().min_by_key(|&b| self.freq[b as usize]) else { return Vec::new() };
        let mut hits = [false; 256];
        for b in 0..256 {
            hits[b] = FOLD[b] == anchor;
        }
        let mut top: BinaryHeap<Reverse<(i32, usize)>> = BinaryHeap::new(); // min-heap on stamp: keeps the newest `max`
        let (mut p, mut e) = (0usize, 0usize);
        while let Some(h) = self.blob[p..].iter().position(|&b| hits[b as usize]) {
            p += h;
            while self.start[e + 1] as usize <= p {
                e += 1;
            }
            if self.stamp[e] >= 0 && self.parent[e] >= 0 && self.has_all(e, &keys) {
                top.push(Reverse((self.stamp[e], e)));
                if top.len() > max {
                    top.pop();
                }
            }
            p = self.start[e + 1] as usize; // this name is done either way
        }
        top.into_sorted_vec()
            .into_iter()
            .filter_map(|Reverse((st, e))| self.path_of(e as i32).map(|p| (p, st & 1 == 1)))
            .collect()
    }

    fn has_all(&self, e: usize, keys: &[Vec<u8>]) -> bool {
        let name = &self.blob[self.start[e] as usize..self.start[e + 1] as usize];
        keys.iter().all(|k| name.len() >= k.len() && name.windows(k.len()).any(|w| w.iter().zip(k).all(|(&b, &kb)| FOLD[b as usize] == kb)))
    }

    // ---------------------------------------------------------------- live changes (watcher)

    fn find_child(&self, par: i32, name: &str) -> i32 {
        let want = name.to_lowercase();
        for i in 0..self.parent.len() {
            if self.parent[i] == par && self.stamp[i] >= 0 && self.name(i).to_lowercase() == want {
                return i as i32;
            }
        }
        -1
    }

    // ponytail: a cache miss is a linear pass over parent[] (~1 ms per million entries); index a map if events ever pile up.
    fn resolve(&mut self, dir: &str) -> i32 {
        let dir = dir.trim_end_matches('\\');
        let k = dir.to_lowercase();
        if let Some(&i) = self.dirs.get(&k) {
            return i;
        }
        if self.dirs.len() > 4096 {
            self.dirs.clear();
        }
        let i = match dir_name(dir) {
            None => self.find_child(-1, dir), // drive root, "C:"
            Some(up) => {
                let p = self.resolve(up);
                if p < 0 { -1 } else { self.find_child(p, file_name(dir)) }
            }
        };
        self.dirs.insert(k, i);
        i
    }

    fn lookup(&mut self, path: &str) -> i32 {
        let Some(up) = dir_name(path) else { return -1 };
        let p = self.resolve(up);
        if p < 0 { -1 } else { self.find_child(p, file_name(path)) }
    }

    /// New or changed item. Returns the new entry, or -1 if it already existed (date updated) or is not indexed.
    pub fn upsert(&mut self, path: &str, dir: bool, minutes: i64) -> i32 {
        let p = dir_name(path).map_or(-1, |up| self.resolve(up));
        let name = file_name(path);
        if p < 0 || is_noise(name, self.parent[p as usize] < 0, dir) {
            return -1;
        }
        let e = self.find_child(p, name);
        if e >= 0 {
            self.stamp[e as usize] = stamp(minutes, dir);
            return -1;
        }
        self.dirs.remove(&path.trim_end_matches('\\').to_lowercase()); // may have been cached as "not indexed"
        self.add(p, name, dir, minutes)
    }

    pub fn remove(&mut self, path: &str) {
        let e = self.lookup(path);
        if e < 0 {
            return;
        }
        self.stamp[e as usize] = -1; // the children hide too: path_of refuses dead folders
        self.dirs.clear();
    }

    /// False if `old` is not indexed (the caller treats `now` as new).
    // ponytail: the old name stays in the blob as garbage until the next full scan (every boot) compacts it.
    pub fn rename(&mut self, old: &str, now: &str) -> bool {
        let e = self.lookup(old);
        if e < 0 {
            return false;
        }
        let p = dir_name(now).map_or(-1, |up| self.resolve(up));
        let name = file_name(now);
        let st = self.stamp[e as usize];
        self.stamp[e as usize] = -1;
        self.dirs.clear();
        if p < 0 || is_noise(name, self.parent[p as usize] < 0, st & 1 == 1) {
            return true; // moved out of what we index
        }
        let n = self.add_stamped(p, name, st);
        for x in self.parent.iter_mut() {
            if *x == e {
                *x = n;
            }
        }
        true
    }

    // ---------------------------------------------------------------- scan

    /// Adds everything under the folder `path` (entry `root`). Hidden/system items and noise folders are skipped.
    pub fn scan_tree(&mut self, root: i32, path: &str) {
        let mut todo = vec![(root, PathBuf::from(path))];
        while let Some((entry, dir)) = todo.pop() {
            let at_root = self.parent[entry as usize] < 0;
            let Ok(rd) = std::fs::read_dir(&dir) else { continue }; // vanished or locked: keep what we got
            for x in rd.flatten() {
                let Ok(meta) = x.metadata() else { continue };
                let attrs = meta.file_attributes();
                if attrs & ATTR_HIDDEN_SYSTEM != 0 {
                    continue;
                }
                let name = x.file_name().to_string_lossy().into_owned();
                let is_dir = attrs & ATTR_DIR != 0;
                if is_noise(&name, at_root, is_dir) {
                    continue;
                }
                let e = self.add(entry, &name, is_dir, minutes_of(meta.last_write_time()));
                if !is_dir {
                    continue;
                }
                let full = x.path();
                // junctions and symlinks can loop; other reparse folders (OneDrive placeholders) are real and get walked
                if attrs & ATTR_REPARSE == 0 || std::fs::read_link(&full).is_err() {
                    todo.push((e, full));
                }
            }
        }
    }

    /// Full walk of the fixed drives. Slow (disk-bound), so it only ever runs on a low-priority thread.
    pub fn scan() -> FileIndex {
        let mut ix = FileIndex::new();
        for d in fixed_drives() {
            let root = ix.add(-1, d.trim_end_matches('\\'), true, 0);
            ix.scan_tree(root, &d);
        }
        ix.trim();
        ix
    }

    // ---------------------------------------------------------------- disk

    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        if let Some(d) = file.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut out: Vec<u8> = Vec::with_capacity(12 + self.start.len() * 4 + self.parent.len() * 8 + self.blob.len());
        for v in [MAGIC, self.parent.len() as i32, self.blob.len() as i32] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.start.iter().chain(&self.parent).chain(&self.stamp) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&self.blob);
        let tmp = file.with_extension("idx.tmp");
        std::fs::write(&tmp, out)?;
        std::fs::rename(&tmp, file)
    }

    /// None when the file is missing or damaged: the scan rebuilds it.
    pub fn load(file: &Path) -> Option<FileIndex> {
        let data = std::fs::read(file).ok()?;
        let int = |at: usize| data.get(at..at + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if int(0)? != MAGIC {
            return None;
        }
        let (count, blob_len) = (usize::try_from(int(4)?).ok()?, usize::try_from(int(8)?).ok()?);
        if data.len() != 12 + (count + 1) * 4 + count * 8 + blob_len {
            return None;
        }
        let ints = |from: usize, n: usize| -> Vec<i32> { (0..n).map(|i| int(from + i * 4).unwrap_or(0)).collect() };
        let start = ints(12, count + 1);
        let blob = data[12 + (count + 1) * 4 + count * 8..].to_vec();
        if start.first() != Some(&0) || start.last() != Some(&(blob_len as i32)) || start.windows(2).any(|w| w[0] > w[1]) {
            return None;
        }
        let mut ix = FileIndex { start, parent: ints(12 + (count + 1) * 4, count), stamp: ints(12 + (count + 1) * 4 + count * 4, count), blob, ..Default::default() };
        ix.histogram();
        Some(ix)
    }
}

fn fixed_drives() -> Vec<String> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char))
        .filter(|d| unsafe { GetDriveTypeW(&HSTRING::from(d.as_str())) } == 3 && std::fs::read_dir(d).is_ok())
        .collect()
}

// -------------------------------------------------------------------- the live index

type Change = Arc<dyn Fn(&mut FileIndex) + Send + Sync>;

struct Live {
    current: Option<FileIndex>,
    scanning: bool,
    /// changes seen during a scan, replayed on its result
    pending: Vec<Change>,
}

static LIVE: Mutex<Live> = Mutex::new(Live { current: None, scanning: false, pending: Vec::new() });

fn live() -> MutexGuard<'static, Live> {
    LIVE.lock().unwrap_or_else(|p| p.into_inner())
}

fn index_file() -> PathBuf {
    crate::settings::local_dir().join("files.idx")
}

pub fn query(q: &str, max: usize) -> Vec<(String, bool)> {
    live().current.as_ref().map(|ix| ix.find(q, max)).unwrap_or_default()
}

fn background(f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("DomGlass.Index".into()).spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
        }
        f()
    });
}

/// Boot: the last index from disk (search works at once), the watchers, then a fresh scan in the background (`rescan` false in tests).
pub fn start(rescan_now: bool) {
    background(move || {
        serve(FileIndex::load(&index_file()));
        if rescan_now {
            rescan();
        }
    });
}

/// Makes `ix` the live index (if none yet) and starts following the drives' changes.
pub fn serve(ix: Option<FileIndex>) {
    {
        let mut l = live();
        if l.current.is_none() {
            l.current = ix;
        }
    }
    fixed_drives().into_iter().for_each(watch);
}

// ponytail: during a rescan the old and new index both live (~2x RAM for a minute); an in-place rescan if that matters.
fn rescan() {
    {
        let mut l = live();
        if l.scanning {
            return;
        }
        l.scanning = true;
    }
    let mut fresh = FileIndex::scan();
    let mut l = live();
    for change in l.pending.drain(..) {
        change(&mut fresh);
    }
    if let Err(e) = fresh.save(&index_file()) {
        log::warn!("file index: could not save: {e}"); // next boot scans again
    }
    l.current = Some(fresh);
    l.scanning = false;
}

fn apply(change: Change) {
    let mut l = live();
    if let Some(ix) = l.current.as_mut() {
        change(ix);
    }
    if l.scanning {
        l.pending.push(change);
    }
}

fn watch(root: String) {
    let _ = std::thread::Builder::new().name("DomGlass.IndexWatch".into()).spawn(move || unsafe {
        let Ok(h) = CreateFileW(
            &HSTRING::from(root.as_str()),
            1, // FILE_LIST_DIRECTORY
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        ) else {
            return; // a drive without change notifications only refreshes next boot
        };
        let mut buf = vec![0u32; 16 * 1024]; // 64 KB, 4-byte aligned
        let drive = root.trim_end_matches('\\').to_string();
        let mut old: Option<String> = None;
        loop {
            let mut got = 0u32;
            let ok = ReadDirectoryChangesW(
                h,
                buf.as_mut_ptr() as *mut _,
                (buf.len() * 4) as u32,
                true,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
                Some(&mut got),
                None,
                None,
            )
            .is_ok();
            if !ok {
                break;
            }
            if got == 0 {
                background(rescan); // buffer overflow: events were lost
                continue;
            }
            let bytes = std::slice::from_raw_parts(buf.as_ptr() as *const u8, got as usize);
            let mut at = 0usize;
            while at + 12 <= bytes.len() {
                let word = |o: usize| u32::from_le_bytes([bytes[at + o], bytes[at + o + 1], bytes[at + o + 2], bytes[at + o + 3]]);
                let (next, action, len) = (word(0) as usize, word(4), word(8) as usize);
                let Some(raw) = bytes.get(at + 12..at + 12 + len) else { break };
                let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                let path = format!("{drive}\\{}", String::from_utf16_lossy(&units));
                match action {
                    1 | 3 => touch(path, None),
                    2 => {
                        if !noisy_path(&path) {
                            apply(Arc::new(move |ix: &mut FileIndex| ix.remove(&path)));
                        }
                    }
                    4 => old = Some(path),
                    5 => touch(path, old.take()),
                    _ => {}
                }
                if next == 0 {
                    break;
                }
                at += next;
            }
        }
        let _ = CloseHandle(h);
    });
}

fn touch(path: String, old: Option<String>) {
    let meta = std::fs::symlink_metadata(&path).ok();
    let hidden = meta.as_ref().is_none_or(|m| m.file_attributes() & ATTR_HIDDEN_SYSTEM != 0);
    let Some(meta) = meta.filter(|_| !noisy_path(&path) && !hidden) else {
        if let Some(o) = old.filter(|o| !noisy_path(o)) {
            apply(Arc::new(move |ix: &mut FileIndex| ix.remove(&o)));
        }
        return;
    };
    let dir = meta.file_attributes() & ATTR_DIR != 0;
    let minutes = minutes_of(meta.last_write_time());
    apply(Arc::new(move |ix: &mut FileIndex| {
        if let Some(o) = &old
            && ix.rename(o, &path)
        {
            return;
        }
        let e = ix.upsert(&path, dir, minutes);
        if e >= 0 && dir {
            ix.scan_tree(e, &path); // a folder moved in arrives with its contents
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minutes since 2000 of the first of `month` in `year`, near enough for ordering.
    fn d(year: i64, month: i64) -> i64 {
        (year - 2000) * 525_600 + (month - 1) * 43_200
    }

    fn sample() -> FileIndex {
        let mut ix = FileIndex::new();
        let c = ix.add(-1, "C:", true, d(2020, 1));
        let docs = ix.add(c, "Documentos", true, d(2020, 1));
        ix.add(docs, "Relatório Final.docx", false, d(2024, 1));
        ix.add(docs, "relatorio final v2.docx", false, d(2025, 1));
        ix.add(docs, "Final do ano.txt", false, d(2026, 1));
        let sub = ix.add(docs, "Relatórios", true, d(2023, 1));
        ix.add(sub, "日本 relatorio.pdf", false, d(2022, 1));
        ix.trim();
        ix
    }

    fn f(ix: &FileIndex, q: &str, max: usize) -> Vec<String> {
        ix.find(q, max).into_iter().map(|r| r.0).collect()
    }

    #[test]
    fn finds_all_words_ignoring_case_and_accents_newest_first() {
        let ix = sample();
        assert_eq!(f(&ix, "RELATÓRIO final", 10), [r"C:\Documentos\relatorio final v2.docx", r"C:\Documentos\Relatório Final.docx"]);
        assert_eq!(
            f(&ix, "relat", 10),
            [r"C:\Documentos\relatorio final v2.docx", r"C:\Documentos\Relatório Final.docx", r"C:\Documentos\Relatórios", r"C:\Documentos\Relatórios\日本 relatorio.pdf"]
        );
        assert!(ix.find("relatorios", 10)[0].1, "a folder is flagged");
        assert_eq!(f(&ix, "日本", 10).len(), 1);
        assert_eq!(f(&ix, "final", 1), [r"C:\Documentos\Final do ano.txt"]);
        assert!(f(&ix, "final xyz", 10).is_empty());
        assert!(f(&ix, " ", 10).is_empty());
    }

    #[test]
    fn follows_deletes_renames_and_upserts() {
        let mut ix = sample();
        ix.remove(r"C:\Documentos\Relatórios");
        assert!(f(&ix, "pdf", 10).is_empty());
        assert_eq!(f(&ix, "relat", 10).len(), 2);
        assert!(ix.rename(r"C:\Documentos\Final do ano.txt", r"C:\Documentos\Balanço.txt"));
        assert_eq!(f(&ix, "balanco", 10).len(), 1);
        assert!(f(&ix, "ano", 10).is_empty());
        assert!(!ix.rename(r"C:\Documentos\nao existe.txt", r"C:\Documentos\x.txt"));
        assert!(ix.upsert(r"C:\Documentos\novo.txt", false, d(2026, 6)) >= 0);
        assert!(ix.upsert(r"C:\Documentos\NOVO.txt", false, d(2026, 7)) < 0, "same name, only the date moves");
        assert_eq!(f(&ix, "o", 10)[0], r"C:\Documentos\novo.txt");
    }

    #[test]
    fn indexes_only_what_the_exclusions_allow() {
        let mut ix = sample();
        assert!(ix.upsert(r"C:\Documentos\node_modules", true, d(2026, 1)) < 0);
        assert!(ix.upsert(r"C:\Windows", true, d(2026, 1)) < 0, "system folders at the root");
        assert!(ix.upsert(r"C:\NaoIndexada\x.txt", false, d(2026, 1)) < 0, "parent not indexed");
        assert!(ix.upsert(r"C:\Documentos\.gradle", true, d(2026, 1)) < 0, "dot folders");
        assert!(ix.upsert(r"C:\Documentos\.env", false, d(2020, 1)) >= 0, "a dot FILE is kept");
        assert!(is_noise("Windows", true, true) && !is_noise("Windows", false, true) && !is_noise("Windows", true, false));
        assert!(noisy_path(r"C:\Users\x\AppData\Local\a.txt") && noisy_path(r"C:\proj\node_modules\a\b.js") && !noisy_path(r"C:\proj\a.txt"));
    }

    #[test]
    fn saves_and_loads_the_csharp_format() {
        let ix = sample();
        let file = std::env::temp_dir().join(format!("domglass-ix-{}.idx", std::process::id()));
        ix.save(&file).unwrap_or_else(|e| panic!("save: {e}"));
        let bytes = std::fs::read(&file).unwrap_or_default();
        assert_eq!(&bytes[..4], b"DIX1");
        let back = FileIndex::load(&file);
        let _ = std::fs::remove_file(&file);
        let Some(back) = back else { panic!("load failed") };
        assert_eq!(back.count(), ix.count());
        assert_eq!(f(&back, "RELATÓRIO final", 10), f(&ix, "RELATÓRIO final", 10));
        assert!(FileIndex::load(Path::new(r"C:\nao\existe.idx")).is_none());
    }

    #[test]
    fn a_damaged_file_is_not_loaded() {
        let file = std::env::temp_dir().join(format!("domglass-bad-{}.idx", std::process::id()));
        let _ = std::fs::write(&file, b"DIX1\x05\x00\x00\x00\x10\x00\x00\x00 truncated");
        assert!(FileIndex::load(&file).is_none());
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn scans_a_real_folder_and_skips_noise() {
        let root = std::env::temp_dir().join(format!("domglass-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(root.join("node_modules")).and_then(|_| std::fs::create_dir_all(root.join("docs")));
        let _ = std::fs::write(root.join("docs").join("Relatório.txt"), "x");
        let _ = std::fs::write(root.join("node_modules").join("lixo.js"), "x");
        let mut ix = FileIndex::new();
        let r = ix.add(-1, "T:", true, 0);
        ix.scan_tree(r, &root.to_string_lossy());
        ix.trim();
        let found = f(&ix, "relatorio", 5);
        let junk = f(&ix, "lixo", 5);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with(r"docs\Relatório.txt"));
        assert!(junk.is_empty());
    }

    #[test]
    fn dir_and_file_names_split_on_backslashes() {
        assert_eq!(dir_name(r"C:\a\b"), Some(r"C:\a"));
        assert_eq!(dir_name(r"C:\a"), Some("C:"));
        assert_eq!(dir_name("C:"), None);
        assert_eq!(dir_name(r"C:\a\"), Some("C:"));
        assert_eq!(file_name(r"C:\a\b.txt"), "b.txt");
    }
}
