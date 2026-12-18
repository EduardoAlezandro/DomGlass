//! File operations of the file manager, one after another on their own thread so the window never waits: copy and move (with
//! byte progress, speed, time left and cancel), compress to ZIP and extract any archive. Name conflicts are settled before a job
//! starts (replace, keep both, skip), the way the Windows Explorer asks once for the whole paste.
//!
//! Copy goes through `CopyFileExW` (attributes, timestamps and alternate streams come along, like the Explorer's own copy); a move
//! on the same volume is a rename (instant), across volumes it is a copy and then the source goes. Archives use the `tar.exe` that
//! ships with Windows (bsdtar/libarchive: writes ZIP, reads ZIP, 7z, RAR, TAR, GZ, ISO...), not a library of our own.
//! ponytail: no undo of a finished copy or move (the Recycle Bin still undoes deletes); add an op log when it is missed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    COPY_FILE_COPY_SYMLINK, COPYPROGRESSROUTINE_PROGRESS, CopyFileExW, LPPROGRESS_ROUTINE_CALLBACK_REASON, MOVEFILE_REPLACE_EXISTING, MoveFileExW,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::HSTRING;

/// Posted to the window while a job runs (wParam 0) and when it ends (wParam 1).
pub const WM_OPS: u32 = WM_APP + 0x2F9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    Replace,
    KeepBoth,
    Skip,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Copy,
    Move,
    /// compress the sources into this .zip
    Zip(String),
    /// extract the one source into this folder
    Extract(String),
}

#[derive(Clone, Debug)]
pub struct Job {
    pub kind: Kind,
    pub sources: Vec<String>,
    pub dest: String,
    pub conflict: Conflict,
}

/// What the footer shows while a job runs.
#[derive(Clone, Debug, Default)]
pub struct Shown {
    pub label: String,
    pub detail: String,
    /// None: no measure (an archive), the bar shows no fill
    pub fraction: Option<f32>,
}

/// How a job ended, for the window's status line and to select what arrived.
#[derive(Clone, Debug)]
pub struct Done {
    pub message: String,
    pub dest: String,
    /// the names that arrived in `dest` (to select them)
    pub names: Vec<String>,
}

static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);
static DONE: Mutex<Vec<Done>> = Mutex::new(Vec::new());
static QUEUED: Mutex<usize> = Mutex::new(0);
static CANCEL: AtomicBool = AtomicBool::new(false);
/// the running archive's tar.exe, to stop it on cancel
static CHILD: AtomicIsize = AtomicIsize::new(0);
static WORKER: OnceLock<Mutex<Sender<(Job, isize)>>> = OnceLock::new();
/// What Ctrl+X marked: drawn faded until it is pasted somewhere or the clipboard changes hands.
static CUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn progress() -> Option<Shown> {
    lock(&SHOWN).clone()
}

pub fn busy() -> bool {
    *lock(&QUEUED) > 0
}

pub fn cancel() {
    CANCEL.store(true, Ordering::Relaxed);
    let h = CHILD.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = windows::Win32::System::Threading::TerminateProcess(HANDLE(h as *mut _), 1);
        }
    }
}

/// The finished jobs since the last call.
pub fn take_done() -> Vec<Done> {
    std::mem::take(&mut *lock(&DONE))
}

pub fn set_cut(paths: &[String]) {
    *lock(&CUT) = paths.to_vec();
}

pub fn is_cut(path: &str) -> bool {
    lock(&CUT).iter().any(|c| c.eq_ignore_ascii_case(path))
}

/// Queues a job; `hwnd` hears WM_OPS while it runs and when it ends.
pub fn run(job: Job, hwnd: HWND) {
    *lock(&QUEUED) += 1;
    let tx = WORKER.get_or_init(|| {
        let (tx, rx) = channel::<(Job, isize)>();
        let _ = std::thread::Builder::new().name("DomGlass.FileOps".into()).spawn(move || {
            while let Ok((job, hwnd)) = rx.recv() {
                CANCEL.store(false, Ordering::Relaxed);
                let done = execute(&job, hwnd);
                *lock(&SHOWN) = None;
                {
                    let mut q = lock(&QUEUED);
                    *q = q.saturating_sub(1);
                }
                lock(&DONE).push(done);
                post(hwnd, 1);
            }
        });
        Mutex::new(tx)
    });
    let _ = lock(tx).send((job, hwnd.0 as isize));
}

fn post(hwnd: isize, w: usize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_OPS, WPARAM(w), LPARAM(0));
    }
}

// ------------------------------------------------------------------ pure: planning

/// The name a file or folder gets when a copy must keep both: "foto (2).jpg", "Pasta (3)" (the extension stays at the end).
pub fn keep_both_name(name: &str, is_dir: bool, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.').filter(|&d| d > 0 && !is_dir) {
        Some(d) => (&name[..d], &name[d..]),
        None => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|n| !taken(n)).unwrap_or_default()
}

/// The names (of `sources`) that already exist in `dest` (case does not count, as on NTFS). A source already in `dest` is not a
/// conflict: pasting a copy into its own folder makes a "(2)" without asking.
pub fn conflicts(sources: &[String], dest: &str, exists: impl Fn(&str) -> bool) -> Vec<String> {
    sources
        .iter()
        .filter(|s| !Path::new(s).parent().is_some_and(|p| same_path(&p.to_string_lossy(), dest)))
        .filter_map(|s| file_name(s))
        .filter(|n| exists(&Path::new(dest).join(n).to_string_lossy()))
        .collect()
}

/// Where each source lands (`None` = skipped), after the conflict choice. A source pasted into its own folder gets the "(2)" name,
/// like Ctrl+C, Ctrl+V in the Explorer.
pub fn targets(sources: &[String], dest: &str, conflict: Conflict, is_dir: impl Fn(&str) -> bool, exists: impl Fn(&str) -> bool) -> Vec<Option<PathBuf>> {
    let mut claimed: HashSet<String> = HashSet::new();
    sources
        .iter()
        .map(|s| {
            let name = file_name(s)?;
            let to = Path::new(dest).join(&name);
            let same = same_path(s, &to.to_string_lossy());
            let taken = |n: &str| claimed.contains(&n.to_lowercase()) || exists(&Path::new(dest).join(n).to_string_lossy());
            let out = if same || (conflict == Conflict::KeepBoth && taken(&name)) {
                Some(Path::new(dest).join(keep_both_name(&name, is_dir(s), taken)))
            } else if conflict == Conflict::Skip && taken(&name) {
                None
            } else {
                Some(to)
            };
            if let Some(o) = &out {
                claimed.insert(o.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default());
            }
            out
        })
        .collect()
}

/// A folder copied or moved into itself (or below it) would never end.
pub fn into_itself(source: &str, dest: &str) -> bool {
    let (s, d) = (norm(source), norm(dest));
    d == s || d.starts_with(&format!("{s}\\"))
}

/// Two paths on the same volume move by renaming (drive letter, or the same \\server\share).
pub fn same_volume(a: &str, b: &str) -> bool {
    root(a).is_some() && root(a) == root(b)
}

fn root(p: &str) -> Option<String> {
    let p = norm(p);
    if let Some(rest) = p.strip_prefix("\\\\") {
        let mut it = rest.split('\\');
        let (server, share) = (it.next()?, it.next()?);
        return Some(format!("\\\\{server}\\{share}"));
    }
    (p.len() >= 2 && p.as_bytes()[1] == b':').then(|| p[..2].to_string())
}

fn norm(p: &str) -> String {
    p.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

fn same_path(a: &str, b: &str) -> bool {
    norm(a) == norm(b)
}

fn file_name(p: &str) -> Option<String> {
    Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned())
}

/// The footer's words for a copy: "3 de 10 · 45 MB de 120 MB · 80 MB/s · 12 s restantes".
pub fn detail(files: (usize, usize), bytes: (u64, u64), elapsed: f64) -> String {
    let mut s = format!("{} de {}", files.0.min(files.1), files.1);
    if bytes.1 > 0 {
        s.push_str(&format!("  \u{00B7}  {} de {}", super::fmt_size(bytes.0), super::fmt_size(bytes.1)));
    }
    if elapsed >= 1.0 && bytes.0 > 0 {
        let rate = bytes.0 as f64 / elapsed;
        s.push_str(&format!("  \u{00B7}  {}/s", super::fmt_size(rate as u64)));
        let left = (bytes.1.saturating_sub(bytes.0)) as f64 / rate;
        if left >= 1.0 {
            s.push_str(&format!("  \u{00B7}  {} restantes", fmt_secs(left as u64)));
        }
    }
    s
}

pub fn fmt_secs(s: u64) -> String {
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min {:02} s", s / 60, s % 60),
        _ => format!("{} h {:02} min", s / 3600, s % 3600 / 60),
    }
}

// ------------------------------------------------------------------ running

/// Everything a copy walks, measured first so the bar means bytes: (from, to, size, is a folder).
struct Plan {
    items: Vec<(PathBuf, PathBuf, u64, bool)>,
    bytes: u64,
    files: usize,
    /// what could not be read (no access, a path too long): never copied, so a move must not delete anything
    unreadable: Vec<String>,
}

fn plan(pairs: &[(PathBuf, PathBuf)]) -> Plan {
    let mut p = Plan { items: Vec::new(), bytes: 0, files: 0, unreadable: Vec::new() };
    fn walk(from: &Path, to: &Path, p: &mut Plan) {
        let Ok(m) = std::fs::symlink_metadata(from) else {
            p.unreadable.push(name_of(from));
            return;
        };
        if m.is_dir() && !m.file_type().is_symlink() {
            p.items.push((from.to_path_buf(), to.to_path_buf(), 0, true));
            match std::fs::read_dir(from) {
                Ok(rd) => {
                    for d in rd {
                        match d {
                            Ok(d) => walk(&d.path(), &to.join(d.file_name()), p),
                            Err(_) => p.unreadable.push(name_of(from)),
                        }
                    }
                }
                Err(_) => p.unreadable.push(name_of(from)),
            }
        } else {
            p.items.push((from.to_path_buf(), to.to_path_buf(), m.len(), false));
            p.bytes += m.len();
            p.files += 1;
        }
    }
    for (from, to) in pairs {
        walk(from, to, &mut p);
    }
    p
}

struct Meter {
    hwnd: isize,
    label: String,
    files: (usize, usize),
    bytes: (u64, u64),
    /// bytes of the files already done (the running file adds its own)
    base: u64,
    start: Instant,
    last: Instant,
}

impl Meter {
    fn show(&mut self, force: bool) {
        if !force && self.last.elapsed() < Duration::from_millis(33) {
            return;
        }
        self.last = Instant::now();
        let fraction = if self.bytes.1 > 0 { self.bytes.0 as f32 / self.bytes.1 as f32 } else { self.files.0 as f32 / self.files.1.max(1) as f32 };
        *lock(&SHOWN) = Some(Shown { label: self.label.clone(), detail: detail(self.files, self.bytes, self.start.elapsed().as_secs_f64()), fraction: Some(fraction) });
        post(self.hwnd, 0);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn on_progress(
    _total: i64,
    done: i64,
    _ss: i64,
    _sd: i64,
    _n: u32,
    _why: LPPROGRESS_ROUTINE_CALLBACK_REASON,
    _a: HANDLE,
    _b: HANDLE,
    data: *const core::ffi::c_void,
) -> COPYPROGRESSROUTINE_PROGRESS {
    let m = unsafe { &mut *(data as *mut Meter) };
    m.bytes.0 = m.base + done as u64;
    m.show(false);
    // PROGRESS_CANCEL / PROGRESS_CONTINUE
    COPYPROGRESSROUTINE_PROGRESS(if CANCEL.load(Ordering::Relaxed) { 1 } else { 0 })
}

/// `path` if nothing is there yet, else its "(2)" name: the name is checked when the job runs, not when it was queued.
fn free_name(path: &str, is_dir: bool) -> String {
    let p = Path::new(path);
    if !p.exists() {
        return path.to_string();
    }
    let parent = p.parent().unwrap_or(Path::new(""));
    parent.join(keep_both_name(&name_of(p), is_dir, |n| parent.join(n).exists())).to_string_lossy().into_owned()
}

/// The hidden file a copy writes before it becomes `to`.
fn part_name(to: &Path) -> PathBuf {
    to.with_file_name(format!(".{}.domglass-part", name_of(to)))
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn execute(job: &Job, hwnd: isize) -> Done {
    let n = job.sources.len();
    let what = if n == 1 { file_name(&job.sources[0]).unwrap_or_default() } else { format!("{n} itens") };
    let done = |message: String, names: Vec<String>| Done { message, dest: job.dest.clone(), names };
    match &job.kind {
        Kind::Copy | Kind::Move => {
            let moving = job.kind == Kind::Move;
            if let Some(s) = job.sources.iter().find(|s| into_itself(s, &job.dest)) {
                return done(format!("\u{201C}{}\u{201D} não pode ir para dentro de si mesma", file_name(s).unwrap_or_default()), Vec::new());
            }
            let to = targets(&job.sources, &job.dest, job.conflict, |s| Path::new(s).is_dir(), |s| Path::new(s).exists());
            let mut names = Vec::new();
            let mut copy_pairs = Vec::new();
            let mut failed = Vec::new();
            for (s, t) in job.sources.iter().zip(&to) {
                let Some(t) = t else { continue };
                names.push(name_of(t));
                // the same volume: one rename, whatever the size (replacing a folder merges, so that one copies)
                if moving && same_volume(s, &job.dest) && !(job.conflict == Conflict::Replace && t.is_dir()) {
                    let flags = if job.conflict == Conflict::Replace { MOVEFILE_REPLACE_EXISTING } else { Default::default() };
                    if unsafe { MoveFileExW(&HSTRING::from(s.as_str()), &HSTRING::from(t.as_os_str()), flags) }.is_err() {
                        failed.push(file_name(s).unwrap_or_default());
                    }
                    continue;
                }
                copy_pairs.push((PathBuf::from(s), t.clone()));
            }
            let plan = plan(&copy_pairs);
            failed.extend(plan.unreadable.iter().cloned());
            let label = format!("{} {what}", if moving { "Movendo" } else { "Copiando" });
            let mut m = Meter { hwnd, label, files: (0, plan.files), bytes: (0, plan.bytes), base: 0, start: Instant::now(), last: Instant::now() };
            if !plan.items.is_empty() {
                m.show(true);
            }
            let mut cancelled = false;
            let mut copied = Vec::new();
            for (from, to, size, dir) in &plan.items {
                if CANCEL.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
                if *dir {
                    if let Err(e) = std::fs::create_dir_all(to) {
                        log::warn!("ops: create {}: {e}", to.display());
                        failed.push(name_of(from));
                    }
                    continue;
                }
                // into a part file first, renamed over the target only once whole: a cancel, a full disk or a failure while
                // replacing never costs the file that was there
                let part = part_name(to);
                let r = unsafe {
                    CopyFileExW(&HSTRING::from(from.as_os_str()), &HSTRING::from(part.as_os_str()), Some(on_progress), Some(&mut m as *mut Meter as *const _), None, COPY_FILE_COPY_SYMLINK)
                }
                .and_then(|_| {
                    let flags = if job.conflict == Conflict::Replace { MOVEFILE_REPLACE_EXISTING } else { Default::default() };
                    unsafe { MoveFileExW(&HSTRING::from(part.as_os_str()), &HSTRING::from(to.as_os_str()), flags) }
                });
                if r.is_err() {
                    let _ = std::fs::remove_file(&part); // ours alone
                    if CANCEL.load(Ordering::Relaxed) {
                        cancelled = true;
                        break;
                    }
                    log::warn!("ops: copy {} -> {}: {:?}", from.display(), to.display(), r);
                    failed.push(name_of(from));
                    continue;
                }
                copied.push(from.clone());
                m.base += size;
                m.bytes.0 = m.base;
                m.files.0 += 1;
                m.show(false);
            }
            // a move across volumes: the sources go only when everything arrived
            // and only what was copied: the files one by one, then each folder if that left it empty (anything that appeared
            // in it meanwhile stays, with its folder)
            if moving && !cancelled && failed.is_empty() {
                for f in &copied {
                    if let Err(e) = std::fs::remove_file(f) {
                        log::warn!("ops: remove {} after move: {e}", f.display());
                    }
                }
                for (from, _, _, dir) in plan.items.iter().rev() {
                    if *dir {
                        let _ = std::fs::remove_dir(from);
                    }
                }
            }
            let message = if cancelled {
                "Cancelado".to_string()
            } else if !failed.is_empty() {
                format!("Não foi possível {} {}", if moving { "mover" } else { "copiar" }, failed.join(", "))
            } else if names.is_empty() {
                "Nada a fazer: os itens já existem lá".to_string()
            } else {
                format!("{} {}", if names.len() == 1 { "1 item".to_string() } else { format!("{} itens", names.len()) }, if moving { "movido(s)" } else { "copiado(s)" })
            };
            done(message, names)
        }
        Kind::Zip(zip) => {
            let zip = &free_name(zip, false); // a job queued before this one may have taken the name it was given
            *lock(&SHOWN) = Some(Shown { label: format!("Compactando {what}"), detail: "em andamento".into(), fraction: None });
            post(hwnd, 0);
            let dir = Path::new(&job.sources[0]).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let mut args = vec!["-a".to_string(), "-c".into(), "-f".into(), zip.clone(), "-C".into(), dir];
            // a name that starts with '-' would be an option and one with '@' another archive to read ("--" does not stop the '@'
            // and this tar has no -s to strip a prefix): those go in as "./name"; the others stay plain
            args.extend(job.sources.iter().filter_map(|s| file_name(s)).map(|n| if n.starts_with(['-', '@']) { format!("./{n}") } else { n }));
            let name = file_name(zip).unwrap_or_default();
            match tar(&args) {
                Ok(()) => done(format!("Compactado em {name}"), vec![name]),
                Err(e) => {
                    let _ = std::fs::remove_file(zip);
                    done(format!("Não foi possível compactar: {e}"), Vec::new())
                }
            }
        }
        Kind::Extract(into) => {
            let into = &free_name(into, true);
            *lock(&SHOWN) = Some(Shown { label: format!("Extraindo {what}"), detail: "em andamento".into(), fraction: None });
            post(hwnd, 0);
            let name = file_name(into).unwrap_or_default();
            if let Err(e) = std::fs::create_dir_all(into) {
                return done(format!("Não foi possível criar a pasta: {e}"), Vec::new());
            }
            let args = vec!["-x".to_string(), "-f".into(), job.sources[0].clone(), "-C".into(), into.clone()];
            match tar(&args) {
                Ok(()) => done(format!("Extraído em {name}"), vec![name]),
                Err(e) => done(format!("Não foi possível extrair: {e}"), vec![name]),
            }
        }
    }
}

/// Runs Windows' own tar.exe (System32: the bsdtar that writes ZIP; a GNU tar on the PATH does not) with no window.
fn tar(args: &[String]) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join("tar.exe");
    let child = std::process::Command::new(exe)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .map_err(|e| e.to_string())?;
    CHILD.store(child.as_raw_handle() as isize, Ordering::Relaxed);
    let out = child.wait_with_output();
    CHILD.store(0, Ordering::Relaxed);
    let out = out.map_err(|e| e.to_string())?;
    if CANCEL.load(Ordering::Relaxed) {
        return Err("cancelado".into());
    }
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.lines().last().unwrap_or("erro do tar").trim_start_matches("tar.exe: ").to_string())
    }
}

/// Archives tar.exe can open.
pub fn is_archive(path: &str) -> bool {
    let l = path.to_lowercase();
    [".zip", ".7z", ".rar", ".tar", ".tgz", ".gz", ".bz2", ".tbz2", ".xz", ".txz", ".zst", ".iso", ".cab", ".lzh"].iter().any(|e| l.ends_with(e))
}

/// The folder an archive extracts into: next to it, named after it ("fotos.tar.gz" -> "fotos"), "(2)" when taken.
pub fn extract_dir(archive: &str, exists: impl Fn(&str) -> bool) -> String {
    let p = Path::new(archive);
    let parent = p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let mut stem = name_of(p);
    let lower = stem.to_lowercase();
    if let Some(ext) = [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"].iter().find(|e| lower.ends_with(*e)) {
        stem.truncate(stem.len() - ext.len());
    } else if let Some(d) = stem.rfind('.').filter(|&d| d > 0) {
        stem.truncate(d);
    }
    let free = keep_both_name(&stem, true, |n| exists(&Path::new(&parent).join(n).to_string_lossy()));
    Path::new(&parent).join(free).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_both_puts_the_number_before_the_extension() {
        let taken = ["foto.jpg", "foto (2).jpg", "Pasta"];
        let t = |n: &str| taken.contains(&n);
        assert_eq!(keep_both_name("foto.jpg", false, t), "foto (3).jpg");
        assert_eq!(keep_both_name("Pasta", true, t), "Pasta (2)");
        assert_eq!(keep_both_name("livre.txt", false, t), "livre.txt");
        assert_eq!(keep_both_name(".gitignore", false, |n| n == ".gitignore"), ".gitignore (2)", "a dot file has no extension");
        assert_eq!(keep_both_name("v1.2", true, |n| n == "v1.2"), "v1.2 (2)", "a folder's dot is part of its name");
    }

    #[test]
    fn targets_follow_the_conflict_choice() {
        let src = vec![r"D:\a\foto.jpg".to_string(), r"D:\a\nova.txt".to_string()];
        let exists = |p: &str| p.eq_ignore_ascii_case(r"C:\dest\foto.jpg");
        let no_dir = |_: &str| false;
        let t = |c| targets(&src, r"C:\dest", c, no_dir, exists);
        assert_eq!(t(Conflict::Replace), [Some(PathBuf::from(r"C:\dest\foto.jpg")), Some(PathBuf::from(r"C:\dest\nova.txt"))]);
        assert_eq!(t(Conflict::KeepBoth)[0], Some(PathBuf::from(r"C:\dest\foto (2).jpg")));
        assert_eq!(t(Conflict::Skip), [None, Some(PathBuf::from(r"C:\dest\nova.txt"))]);
        assert_eq!(conflicts(&src, r"C:\dest", exists), ["foto.jpg"]);
    }

    #[test]
    fn a_copy_into_the_same_folder_gets_a_new_name_without_asking() {
        let src = vec![r"C:\d\a.txt".to_string()];
        let exists = |p: &str| p.eq_ignore_ascii_case(r"C:\d\a.txt");
        assert!(conflicts(&src, r"C:\d", exists).is_empty());
        assert_eq!(targets(&src, r"C:\d", Conflict::Replace, |_| false, exists), [Some(PathBuf::from(r"C:\d\a (2).txt"))]);
    }

    #[test]
    fn two_sources_with_one_name_do_not_land_on_each_other() {
        let src = vec![r"C:\x\a.txt".to_string(), r"C:\y\a.txt".to_string()];
        let to = targets(&src, r"D:\z", Conflict::KeepBoth, |_| false, |_| false);
        assert_eq!(to, [Some(PathBuf::from(r"D:\z\a.txt")), Some(PathBuf::from(r"D:\z\a (2).txt"))]);
    }

    #[test]
    fn folders_cannot_go_into_themselves_and_volumes_compare() {
        assert!(into_itself(r"C:\a", r"C:\a\b"));
        assert!(into_itself(r"C:\a\", r"c:\A"));
        assert!(!into_itself(r"C:\a", r"C:\ab"));
        assert!(same_volume(r"C:\a", r"c:\b\c"));
        assert!(!same_volume(r"C:\a", r"D:\a"));
        assert!(same_volume(r"\\nas\fotos\a", r"\\NAS\fotos\b"));
        assert!(!same_volume(r"\\nas\fotos\a", r"\\nas\outro\b"));
    }

    #[test]
    fn the_footer_reads_speed_and_time_left() {
        assert_eq!(detail((0, 3), (0, 0), 0.0), "0 de 3");
        let s = detail((1, 10), (50 * 1024 * 1024, 150 * 1024 * 1024), 2.0);
        assert_eq!(s, "1 de 10  \u{00B7}  50 MB de 150 MB  \u{00B7}  25 MB/s  \u{00B7}  4 s restantes");
        assert_eq!(fmt_secs(75), "1 min 15 s");
        assert_eq!(fmt_secs(3725), "1 h 02 min");
    }

    #[test]
    fn archives_extract_next_to_themselves() {
        assert!(is_archive(r"C:\a\b.ZIP") && is_archive("x.tar.gz") && !is_archive("x.txt"));
        assert_eq!(extract_dir(r"C:\d\fotos.zip", |_| false), r"C:\d\fotos");
        assert_eq!(extract_dir(r"C:\d\src.tar.gz", |_| false), r"C:\d\src");
        assert_eq!(extract_dir(r"C:\d\fotos.zip", |p| p.eq_ignore_ascii_case(r"C:\d\fotos")), r"C:\d\fotos (2)");
    }

    /// The real thing on disk: a folder copied with its files, again (keep both), moved, zipped and extracted by Windows' tar.
    #[test]
    fn copy_move_zip_and_extract_on_disk() {
        let base = std::env::temp_dir().join(format!("domglass-ops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (src, dst) = (base.join("src"), base.join("dst"));
        std::fs::create_dir_all(src.join("pasta").join("sub")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("pasta").join("a.txt"), "olá").unwrap();
        std::fs::write(src.join("pasta").join("sub").join("b.bin"), vec![7u8; 300_000]).unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let copy = Job { kind: Kind::Copy, sources: vec![s(&src.join("pasta"))], dest: s(&dst), conflict: Conflict::KeepBoth };
        let d = execute(&copy, 0);
        assert_eq!(d.names, ["pasta"], "{}", d.message);
        assert_eq!(std::fs::read_to_string(dst.join("pasta").join("a.txt")).unwrap(), "olá");
        assert_eq!(std::fs::metadata(dst.join("pasta").join("sub").join("b.bin")).unwrap().len(), 300_000);
        let d = execute(&copy, 0);
        assert_eq!(d.names, ["pasta (2)"]);
        // a move on the same volume is a rename: the source is gone
        let mv = Job { kind: Kind::Move, sources: vec![s(&dst.join("pasta (2)"))], dest: s(&src), conflict: Conflict::KeepBoth };
        let d = execute(&mv, 0);
        assert_eq!(d.names, ["pasta (2)"]);
        assert!(!dst.join("pasta (2)").exists() && src.join("pasta (2)").join("a.txt").exists());
        let zip = s(&base.join("pacote.zip"));
        let z = execute(&Job { kind: Kind::Zip(zip.clone()), sources: vec![s(&src.join("pasta"))], dest: s(&base), conflict: Conflict::KeepBoth }, 0);
        assert_eq!(z.names, ["pacote.zip"], "{}", z.message);
        let into = extract_dir(&zip, |p| Path::new(p).exists());
        let x = execute(&Job { kind: Kind::Extract(into.clone()), sources: vec![zip], dest: s(&base), conflict: Conflict::KeepBoth }, 0);
        assert!(x.message.starts_with("Extraído"), "{}", x.message);
        assert_eq!(std::fs::read_to_string(Path::new(&into).join("pasta").join("a.txt")).unwrap(), "olá");
        // names that look like tar options or @archives are zipped as files (behind "./"), not read as options
        let odd = base.join("odd");
        std::fs::create_dir_all(&odd).unwrap();
        for n in ["-x.txt", "@y.txt"] {
            std::fs::write(odd.join(n), n).unwrap();
        }
        let zip2 = s(&base.join("odd.zip"));
        let z = execute(&Job { kind: Kind::Zip(zip2.clone()), sources: vec![s(&odd.join("-x.txt")), s(&odd.join("@y.txt"))], dest: s(&odd), conflict: Conflict::KeepBoth }, 0);
        assert_eq!(z.names, ["odd.zip"], "{}", z.message);
        let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("tar.exe");
        let list = std::process::Command::new(tar).args(["-tf", &zip2]).output().unwrap();
        let mut names: Vec<String> = String::from_utf8_lossy(&list.stdout).lines().map(str::to_string).collect();
        names.sort();
        assert_eq!(names, ["./-x.txt", "./@y.txt"]);
        // replace: the new content over the old, and no part file left behind
        std::fs::write(dst.join("r.txt"), "velho").unwrap();
        std::fs::write(src.join("r.txt"), "novo").unwrap();
        let d = execute(&Job { kind: Kind::Copy, sources: vec![s(&src.join("r.txt"))], dest: s(&dst), conflict: Conflict::Replace }, 0);
        assert_eq!(d.names, ["r.txt"], "{}", d.message);
        assert_eq!(std::fs::read_to_string(dst.join("r.txt")).unwrap(), "novo");
        assert!(std::fs::read_dir(&dst).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".domglass-part")));
        // across volumes (temp on C:, the build folder on D: here): copied, then the source goes, its folders too
        let other = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target").join(format!("ops-move-{}", std::process::id()));
        std::fs::create_dir_all(&other).unwrap();
        if !same_volume(&s(&src), &s(&other)) {
            let d = execute(&Job { kind: Kind::Move, sources: vec![s(&src.join("pasta"))], dest: s(&other), conflict: Conflict::KeepBoth }, 0);
            assert_eq!(d.names, ["pasta"], "{}", d.message);
            assert_eq!(std::fs::metadata(other.join("pasta").join("sub").join("b.bin")).unwrap().len(), 300_000);
            assert!(!src.join("pasta").exists(), "the moved folder left its source");
        }
        let _ = std::fs::remove_dir_all(&other);
        // into itself is refused, not looped
        let bad = execute(&Job { kind: Kind::Copy, sources: vec![s(&src)], dest: s(&src.join("pasta")), conflict: Conflict::KeepBoth }, 0);
        assert!(bad.names.is_empty() && bad.message.contains("dentro de si mesma"));
        let _ = std::fs::remove_dir_all(&base);
    }
}
