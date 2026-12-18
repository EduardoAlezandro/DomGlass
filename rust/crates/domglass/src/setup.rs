//! The installer and the uninstaller: the same exe, in a glass window like the settings. Named `DomGlass-Setup.exe` (or run with
//! `--install`) it installs; `--uninstall` (what Windows' Installed apps runs) takes it away. Per user, no admin:
//! %LOCALAPPDATA%\Programs\DomGlass\domglass.exe, a Start menu shortcut, an entry in Installed apps, and the options picked here
//! (start with Windows, folders and Win+E in DomGlass, a desktop shortcut). The settings (%APPDATA%) stay when it is removed.
//!
//! Make the installer: `cargo build --release -p domglass`, then copy target\release\domglass.exe to DomGlass-Setup.exe.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;

use rf_glass::GlassOptions;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::HSTRING;

use crate::lucide::Icon;
use crate::ui::{self, Align, Argb, Canvas, Panel, R, Style, Weight, Win, white};

const W: f32 = 440.0;
const H: f32 = 480.0;
const RADIUS: f32 = 14.0;
const X0: f32 = 30.0;
const TITLE_H: f32 = 44.0;
const SMOKE: Argb = 0x5914_1418;
const ACCENT: Argb = 0xFF7C_5CFF;
const DANGER: Argb = 0xFFE5_484D;
/// The worker moved on (the text and the fraction are in PROGRESS).
const WM_STEP: u32 = WM_APP + 0x2FC;
const T_BAR: usize = 2;
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\DomGlass";
const LINK: &str = "DomGlass.lnk";

/// `DomGlass-Setup.exe`, `domglass-setup (1).exe`...: an exe named as a setup is the installer.
pub fn wants_setup(exe_name: &str) -> bool {
    exe_name.to_lowercase().contains("setup")
}

pub fn install_dir() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    local.join("Programs").join("DomGlass")
}

fn installed_exe() -> PathBuf {
    install_dir().join("domglass.exe")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Text(String),
    Number(u32),
}

/// The values of the Installed apps entry.
pub fn uninstall_values(exe: &Path, version: &str, size_kb: u32) -> Vec<(&'static str, Value)> {
    let e = exe.to_string_lossy();
    let dir = exe.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    vec![
        ("DisplayName", Value::Text("DomGlass".into())),
        ("DisplayVersion", Value::Text(version.into())),
        ("Publisher", Value::Text("DomGlass".into())),
        ("DisplayIcon", Value::Text(format!("{e},0"))),
        ("InstallLocation", Value::Text(dir)),
        ("UninstallString", Value::Text(format!("\"{e}\" --uninstall"))),
        ("NoModify", Value::Number(1)),
        ("NoRepair", Value::Number(1)),
        ("EstimatedSize", Value::Number(size_kb)),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Install,
    Uninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Id {
    Close,
    Startup,
    Folders,
    Desktop,
    Go,
    Cancel,
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Ask,
    Working,
    Done,
    Failed,
}

#[derive(Clone, Copy)]
struct Opts {
    startup: bool,
    folders: bool,
    desktop: bool,
}

/// What the worker is doing: (text, fraction 0..=1, the end: Ok or the error to show).
type Progress = (String, f32, Option<Result<(), String>>);
static PROGRESS: Mutex<Progress> = Mutex::new((String::new(), 0.0, None));
/// The uninstall ran from inside the install folder: the folder goes once this process has exited.
static REMOVE_DIR_AT_EXIT: Mutex<Option<PathBuf>> = Mutex::new(None);

fn post_step(hwnd: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_STEP, WPARAM(0), LPARAM(0));
    }
}

fn progress(text: &str, f: f32, hwnd: isize) {
    if let Ok(mut p) = PROGRESS.lock() {
        (p.0, p.1) = (text.to_string(), f);
    }
    log::info!("setup: {text}");
    post_step(hwnd);
}

fn finish(r: Result<(), String>, hwnd: isize) {
    if let Err(e) = &r {
        log::warn!("setup: failed: {e}");
    }
    if let Ok(mut p) = PROGRESS.lock() {
        p.1 = 1.0;
        p.2 = Some(r);
    }
    post_step(hwnd);
}

// ------------------------------------------------------------------ the work (a thread of its own; the window keeps painting)

/// The DomGlass that is open closes (cleanly: it gives the taskbar back), or the exe could not be replaced.
fn close_running() -> Result<(), String> {
    if !crate::ipc::instance_running() {
        return Ok(());
    }
    crate::ipc::send_exit();
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !crate::ipc::instance_running() {
            std::thread::sleep(std::time::Duration::from_millis(400)); // the process ends a moment after it lets go of the mutex
            return Ok(());
        }
    }
    Err("O DomGlass aberto não fechou. Feche ele e tente de novo.".into())
}

/// Runs the installed exe with `args` and waits (it writes the Run key and the folder verb with its own path).
fn installed(args: &[&str]) -> Result<(), String> {
    let ok = std::process::Command::new(installed_exe()).args(args).status().map(|s| s.success()).unwrap_or(false);
    if ok { Ok(()) } else { Err(format!("domglass {} falhou", args.join(" "))) }
}

fn shortcut(lnk: &Path, target: &Path, args: &str) -> windows::core::Result<()> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface;
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.SetPath(&HSTRING::from(target.as_os_str()))?;
        l.SetArguments(&HSTRING::from(args))?;
        l.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
        if let Some(d) = target.parent() {
            l.SetWorkingDirectory(&HSTRING::from(d.as_os_str()))?;
        }
        l.SetDescription(&HSTRING::from("Barra, dock, busca e arquivos em vidro"))?;
        l.cast::<IPersistFile>()?.Save(&HSTRING::from(lnk.as_os_str()), true)
    }
}

fn start_menu() -> Option<PathBuf> {
    crate::explorer::known(&windows::Win32::UI::Shell::FOLDERID_Programs).map(PathBuf::from)
}

fn desktop() -> Option<PathBuf> {
    crate::explorer::known(&windows::Win32::UI::Shell::FOLDERID_Desktop).map(PathBuf::from)
}

fn write_uninstall_key(exe: &Path) -> Result<(), String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RegSetKeyValueW};
    let kb = std::fs::metadata(exe).map(|m| (m.len() / 1024) as u32).unwrap_or(0);
    for (name, v) in uninstall_values(exe, env!("CARGO_PKG_VERSION"), kb) {
        let (key, name_w) = (HSTRING::from(UNINSTALL_KEY), HSTRING::from(name));
        let r = unsafe {
            match &v {
                Value::Text(t) => {
                    let w: Vec<u16> = t.encode_utf16().chain(std::iter::once(0)).collect();
                    RegSetKeyValueW(HKEY_CURRENT_USER, &key, &name_w, REG_SZ.0, Some(w.as_ptr() as *const _), (w.len() * 2) as u32)
                }
                Value::Number(n) => RegSetKeyValueW(HKEY_CURRENT_USER, &key, &name_w, REG_DWORD.0, Some(n as *const u32 as *const _), 4),
            }
        };
        if r.is_err() {
            return Err(format!("o registro recusou {name}"));
        }
    }
    Ok(())
}

fn install(o: Opts, hwnd: isize) -> Result<(), String> {
    progress("Fechando o DomGlass aberto", 0.08, hwnd);
    close_running()?;
    progress("Copiando o DomGlass", 0.3, hwnd);
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let (dir, exe) = (install_dir(), installed_exe());
    std::fs::create_dir_all(&dir).map_err(|e| format!("não foi possível criar {}: {e}", dir.display()))?;
    if !same_file(&me, &exe) {
        // whole or nothing: the copy becomes the exe only once complete (a full disk leaves the old one working)
        let part = dir.join("domglass.exe.part");
        std::fs::copy(&me, &part).map_err(|e| format!("não foi possível copiar: {e}"))?;
        std::fs::rename(&part, &exe).map_err(|e| {
            let _ = std::fs::remove_file(&part);
            format!("não foi possível trocar o exe: {e}")
        })?;
    }
    progress("Criando os atalhos", 0.5, hwnd);
    let menu = start_menu().ok_or("o Menu Iniciar não foi encontrado")?;
    shortcut(&menu.join(LINK), &exe, "--tray-host").map_err(|e| format!("atalho do Menu Iniciar: {e}"))?;
    if let Some(d) = desktop() {
        if o.desktop {
            shortcut(&d.join(LINK), &exe, "--tray-host").map_err(|e| format!("atalho da Área de Trabalho: {e}"))?;
        } else {
            let _ = std::fs::remove_file(d.join(LINK));
        }
    }
    progress("Registrando no Windows", 0.68, hwnd);
    write_uninstall_key(&exe)?;
    progress("Aplicando as opções", 0.85, hwnd);
    installed(&["--startup", if o.startup { "on" } else { "off" }])?;
    installed(&["--default-explorer", if o.folders { "on" } else { "off" }])?;
    progress("Pronto", 1.0, hwnd);
    Ok(())
}

fn uninstall(hwnd: isize) -> Result<(), String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteTreeW};
    progress("Fechando o DomGlass aberto", 0.1, hwnd);
    close_running()?;
    progress("Devolvendo as pastas ao Explorer do Windows", 0.35, hwnd);
    crate::explorer::set_default_explorer(false);
    crate::app::startup::set(false, false);
    progress("Removendo os atalhos", 0.6, hwnd);
    for d in [start_menu(), desktop()].into_iter().flatten() {
        let _ = std::fs::remove_file(d.join(LINK));
    }
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(UNINSTALL_KEY)) };
    progress("Apagando os arquivos", 0.85, hwnd);
    let dir = install_dir();
    let me = std::env::current_exe().unwrap_or_default();
    if me.starts_with(&dir) {
        *REMOVE_DIR_AT_EXIT.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir); // this exe is in it: after we exit
    } else if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("não foi possível apagar {}: {e}", dir.display()))?;
    }
    progress("Pronto", 1.0, hwnd);
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

// ------------------------------------------------------------------ the window

struct Setup {
    win: Win,
    mode: Mode,
    opts: Opts,
    stage: Stage,
    /// the bar as drawn, easing toward the worker's fraction
    bar: f32,
    update: bool,
    hits: Vec<(R, Id)>,
    hover: Option<Id>,
    icons: HashMap<(String, u32), Option<ID2D1Bitmap1>>,
}

impl Setup {
    fn go(&mut self) {
        self.stage = Stage::Working;
        let (hwnd, mode, o) = (self.win.hwnd.0 as isize, self.mode, self.opts);
        let _ = std::thread::Builder::new().name("DomGlass.Setup".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
            }
            let r = match mode {
                Mode::Install => install(o, hwnd),
                Mode::Uninstall => uninstall(hwnd),
            };
            finish(r, hwnd);
        });
        unsafe {
            SetTimer(Some(self.win.hwnd), T_BAR, 16, None);
        }
    }

    fn click(&mut self, id: Id) {
        match id {
            Id::Startup => self.opts.startup = !self.opts.startup,
            Id::Folders => self.opts.folders = !self.opts.folders,
            Id::Desktop => self.opts.desktop = !self.opts.desktop,
            Id::Go => {
                if self.stage == Stage::Ask {
                    self.go();
                }
            }
            Id::Open => {
                let _ = std::process::Command::new(installed_exe()).arg("--tray-host").spawn();
                quit();
            }
            Id::Close | Id::Cancel => {
                if self.stage != Stage::Working {
                    quit();
                }
            }
        }
    }

    fn at(&self, lp: LPARAM) -> Option<Id> {
        let s = self.win.scale;
        let (x, y) = ((((lp.0 & 0xFFFF) as i16) as f32) / s, ((((lp.0 >> 16) & 0xFFFF) as i16) as f32) / s);
        self.hits.iter().rev().find(|h| h.0.contains(x, y)).map(|h| h.1)
    }

    fn paint(&mut self) {
        let (mode, opts, stage, bar, hover, update) = (self.mode, self.opts, self.stage, self.bar, self.hover, self.update);
        let (text, failure) = PROGRESS.lock().map(|p| (p.0.clone(), p.2.clone().and_then(|r| r.err()))).unwrap_or_default();
        let (hits, icons) = (&mut self.hits, &mut self.icons);
        let me = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let _ = self.win.draw(1.0, |c, w, h| {
            hits.clear();
            let full = R::new(0.0, 0.0, w, h);
            c.round(full, RADIUS, SMOKE);
            c.round(full, RADIUS, white(0x12));
            c.outline(full, RADIUS, white(0x50), 1.0);
            let title = match mode {
                Mode::Install if update => "Atualizar o DomGlass",
                Mode::Install => "Instalar o DomGlass",
                Mode::Uninstall => "Desinstalar o DomGlass",
            };
            c.text(title, Style::new(13.0, Weight::Normal, Align::Left), R::new(20.0, 0.0, 300.0, TITLE_H), white(0xB0));
            if stage != Stage::Working {
                let close = R::new(W - 12.0 - 36.0, 6.0, 36.0, 32.0);
                if hover == Some(Id::Close) {
                    c.round(close, 10.0, white(0x24));
                }
                c.icon(Icon::X, Style::icons(14.0, Align::Center), close, 0xFFFF_FFFF);
                hits.push((close, Id::Close));
            }
            // the app: its icon (the one in this exe), name, version and what it is
            let s = 92.0;
            if let Some(b) = ui::icon_bitmap(&c.dc, icons, &me, crate::icons::LARGE) {
                c.bitmap(b, R::new((W - s) / 2.0, 52.0, s, s), 1.0);
            }
            c.text("DomGlass", Style::new(24.0, Weight::Semi, Align::Center), R::new(0.0, 152.0, W, 32.0), 0xFFFF_FFFF);
            c.text(&format!("Versão {}", env!("CARGO_PKG_VERSION")), Style::new(12.5, Weight::Normal, Align::Center), R::new(0.0, 184.0, W, 18.0), white(0x80));
            c.text("Barra, dock, busca e arquivos em vidro para o Windows.", Style::new(13.5, Weight::Normal, Align::Center), R::new(X0, 210.0, W - 2.0 * X0, 20.0), white(0xC8));
            let body = 256.0;
            let foot = R::new(X0, h - 28.0 - 36.0, W - 2.0 * X0, 36.0);
            match (stage, mode) {
                (Stage::Ask, Mode::Install) => {
                    let mut y = body;
                    for (label, on, id) in [
                        ("Iniciar com o Windows", opts.startup, Id::Startup),
                        ("Abrir pastas e Win+E no DomGlass", opts.folders, Id::Folders),
                        ("Atalho na Área de Trabalho", opts.desktop, Id::Desktop),
                    ] {
                        check(c, hits, R::new(X0, y, W - 2.0 * X0, 32.0), label, on, id, hover == Some(id));
                        y += 34.0;
                    }
                    let path = install_dir().to_string_lossy().into_owned();
                    c.text(&format!("Em {path}"), Style::new(11.5, Weight::Normal, Align::Left).wrapped(), R::new(X0, y + 6.0, W - 2.0 * X0, 32.0), white(0x70));
                    buttons(c, hits, foot, hover, &[("Cancelar", Id::Cancel, None), (if update { "Atualizar" } else { "Instalar" }, Id::Go, Some(ACCENT))]);
                }
                (Stage::Ask, Mode::Uninstall) => {
                    c.text(
                        "Remove o DomGlass, os atalhos e a entrada em Aplicativos instalados. As pastas voltam a abrir no Explorer do Windows. Suas configurações ficam guardadas.",
                        Style::new(13.0, Weight::Normal, Align::Center).wrapped(),
                        R::new(X0, body + 4.0, W - 2.0 * X0, 80.0),
                        white(0xB8),
                    );
                    buttons(c, hits, foot, hover, &[("Cancelar", Id::Cancel, None), ("Desinstalar", Id::Go, Some(DANGER))]);
                }
                (Stage::Working, _) => {
                    c.text(&format!("{text}…"), Style::new(13.5, Weight::Normal, Align::Center), R::new(X0, body + 24.0, W - 2.0 * X0, 22.0), white(0xD0));
                    let track = R::new(X0 + 20.0, body + 62.0, W - 2.0 * X0 - 40.0, 6.0);
                    c.round(track, 3.0, white(0x1A));
                    c.round(R::new(track.x, track.y, (track.w * bar).max(6.0), track.h), 3.0, if mode == Mode::Uninstall { DANGER } else { ACCENT });
                }
                (Stage::Done, _) => {
                    let disc = R::new((W - 44.0) / 2.0, body + 8.0, 44.0, 44.0);
                    c.round(disc, 22.0, if mode == Mode::Uninstall { white(0x26) } else { ACCENT });
                    c.icon(Icon::Check, Style::icons(22.0, Align::Center), disc, 0xFFFF_FFFF);
                    let done = match mode {
                        Mode::Install if update => "DomGlass atualizado",
                        Mode::Install => "DomGlass instalado",
                        Mode::Uninstall => "DomGlass removido",
                    };
                    c.text(done, Style::new(15.0, Weight::Semi, Align::Center), R::new(0.0, body + 62.0, W, 24.0), 0xFFFF_FFFF);
                    if mode == Mode::Install {
                        buttons(c, hits, foot, hover, &[("Fechar", Id::Close, None), ("Abrir o DomGlass", Id::Open, Some(ACCENT))]);
                    } else {
                        buttons(c, hits, foot, hover, &[("Fechar", Id::Close, None)]);
                    }
                }
                (Stage::Failed, _) => {
                    c.text("Não deu certo", Style::new(15.0, Weight::Semi, Align::Center), R::new(0.0, body + 12.0, W, 24.0), 0xFFFF_FFFF);
                    c.text(failure.as_deref().unwrap_or(""), Style::new(13.0, Weight::Normal, Align::Center).wrapped(), R::new(X0, body + 42.0, W - 2.0 * X0, 60.0), white(0xB8));
                    buttons(c, hits, foot, hover, &[("Fechar", Id::Close, None)]);
                }
            }
        });
    }
}

/// A row with a box that fills with the accent when on (the settings' check).
fn check(c: &Canvas, hits: &mut Vec<(R, Id)>, row: R, label: &str, on: bool, id: Id, hot: bool) {
    if hot {
        c.round(R::new(row.x - 10.0, row.y, row.w + 20.0, row.h), 8.0, white(0x10));
    }
    let b = R::new(row.x, row.y + (row.h - 18.0) / 2.0, 18.0, 18.0);
    if on {
        c.round(b, 4.0, ACCENT);
        c.icon(Icon::Check, Style::icons(12.0, Align::Center), b, 0xFFFF_FFFF);
    } else {
        c.outline(b, 4.0, white(0x99), 1.5);
    }
    c.text(label, Style::new(13.5, Weight::Normal, Align::Left), R::new(b.right() + 12.0, row.y, row.w - 30.0, row.h), 0xFFFF_FFFF);
    hits.push((row, id));
}

/// The buttons, laid from the right edge of `foot`: the last one in `list` is the main action, rightmost.
fn buttons(c: &Canvas, hits: &mut Vec<(R, Id)>, foot: R, hover: Option<Id>, list: &[(&str, Id, Option<Argb>)]) {
    let style = Style::new(13.5, Weight::Semi, Align::Center);
    let mut right = foot.right();
    for &(label, id, fill) in list.iter().rev() {
        let w = (ui::text_width(label, style) + 36.0).max(104.0);
        let r = R::new(right - w, foot.y, w, foot.h);
        let hot = hover == Some(id);
        match fill {
            Some(f) => {
                c.round(r, 10.0, f);
                if hot {
                    c.round(r, 10.0, white(0x22));
                }
            }
            None => c.round(r, 10.0, if hot { white(0x30) } else { white(0x1A) }),
        }
        c.text(label, style, r, 0xFFFF_FFFF);
        hits.push((r, id));
        right -= w + 10.0;
    }
}

fn quit() {
    unsafe { PostQuitMessage(0) };
}

impl Panel for Setup {
    fn msg(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_NCCALCSIZE if wp.0 != 0 => return Some(LRESULT(0)),
            WM_NCHITTEST => {
                let mut p = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut p);
                }
                let s = self.win.scale;
                let (x, y) = (p.x as f32 / s, p.y as f32 / s);
                let on_button = self.hits.iter().any(|h| h.0.contains(x, y));
                return Some(LRESULT(if y < TITLE_H && !on_button { HTCAPTION } else { HTCLIENT } as isize));
            }
            WM_SIZE => {
                self.win.resized((lp.0 & 0xFFFF) as i32, ((lp.0 >> 16) & 0xFFFF) as i32);
                self.paint();
            }
            WM_CLOSE => self.click(Id::Close),
            WM_STEP => {
                // the end shows once the bar has got there
                let end = PROGRESS.lock().ok().and_then(|p| p.2.clone());
                if let Some(r) = end
                    && self.bar >= 0.99
                    && self.stage == Stage::Working
                {
                    self.stage = if r.is_ok() { Stage::Done } else { Stage::Failed };
                    unsafe {
                        let _ = KillTimer(Some(hwnd), T_BAR);
                    }
                }
                self.paint();
            }
            WM_TIMER if wp.0 == T_BAR => {
                let target = PROGRESS.lock().map(|p| p.1).unwrap_or(0.0);
                self.bar += (target - self.bar) * 0.18;
                if (target - self.bar).abs() < 0.004 {
                    self.bar = target;
                }
                if self.bar >= 0.99 && PROGRESS.lock().is_ok_and(|p| p.2.is_some()) {
                    post_step(hwnd.0 as isize);
                }
                self.paint();
            }
            WM_MOUSEMOVE => {
                let id = self.at(lp);
                if id != self.hover {
                    self.hover = id;
                    self.paint();
                }
            }
            WM_LBUTTONDOWN => {
                if let Some(id) = self.at(lp) {
                    self.click(id);
                    self.paint();
                }
            }
            WM_KEYDOWN if wp.0 == 0x1B => self.click(Id::Cancel), // Esc
            WM_KEYDOWN if wp.0 == 0x0D => {
                self.click(Id::Go); // Enter
                self.paint();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// The whole run of the installer or the uninstaller; the process exit code. `only`: the monitor to show on (tests).
pub fn run(mode: Mode, only: Option<(i32, i32)>) -> i32 {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    crate::app::set_opts(crate::app::Opts { only, dock_shown: false, taskbar: false });
    crate::settings::load();
    crate::app::apply_glass(&crate::settings::get());
    if let Err(e) = ui::register_popup_class() {
        log::error!("setup: {e}");
        return 1;
    }
    let Ok(hwnd) = ui::create_popup((0, 0, W as i32, H as i32), true) else { return 1 };
    let Ok(win) = Win::new(hwnd, 1.0) else { return 1 };
    let s = Setup {
        win,
        mode,
        opts: Opts { startup: true, folders: true, desktop: false },
        stage: Stage::Ask,
        bar: 0.0,
        update: installed_exe().exists(),
        hits: Vec::new(),
        hover: None,
        icons: HashMap::new(),
    };
    let rc = Rc::new(RefCell::new(s));
    ui::register_panel(hwnd, rc.clone());
    let Some(mon) = ui::under_mouse() else { return 1 };
    let opts = GlassOptions { radius_px: Some(RADIUS * mon.scale), cut_corners: true, ..GlassOptions::window(true) };
    if !rf_glass::attach_with(hwnd.0 as isize, opts) {
        log::warn!("setup: rf-glass did not attach");
    }
    {
        let mut s = rc.borrow_mut();
        s.win.scale = mon.scale;
        let (w, h) = ((W * mon.scale) as i32, (H * mon.scale) as i32);
        let (cx, cy) = ((mon.work.left + mon.work.right) / 2, (mon.work.top + mon.work.bottom) / 2);
        unsafe {
            let _ = SetWindowPos(hwnd, Some(HWND_TOP), cx - w / 2, cy - h / 2, w, h, SWP_NOACTIVATE);
        }
        s.win.resized(w, h);
        #[cfg(debug_assertions)]
        if let Ok(step) = std::env::var("DOMGLASS_SETUP_DEMO") {
            demo(&mut s, &step);
        }
        unsafe {
            // a test run on the other monitor must not take the keyboard from whoever is typing there
            let _ = ShowWindow(hwnd, if only.is_some() { SW_SHOWNOACTIVATE } else { SW_SHOW });
        }
        crate::pop::show(hwnd, &s.win.gfx.visual, &s.win.gfx.dcomp, opts, crate::pop::DIALOG);
        rf_glass::shown(hwnd.0 as isize);
        if only.is_none() {
            ui::force_foreground(hwnd);
        }
        s.paint();
    }
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            crate::anim::dispatch(&msg);
        }
    }
    crate::pop::cut(hwnd);
    rf_glass::detach(hwnd.0 as isize);
    ui::unregister_panel(hwnd);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    if let Some(dir) = REMOVE_DIR_AT_EXIT.lock().ok().and_then(|mut d| d.take()) {
        // this exe is inside: a detached cmd waits for it to end, then takes the folder
        use std::os::windows::process::CommandExt;
        let line = format!("/c ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display());
        let _ = std::process::Command::new("cmd.exe").raw_arg(line).creation_flags(0x0800_0000 | 0x0000_0008).spawn(); // no window, detached
    }
    i32::from(PROGRESS.lock().is_ok_and(|p| matches!(p.2, Some(Err(_)))))
}

/// `DOMGLASS_SETUP_DEMO=working|done|failed` (debug builds): a stage without doing anything, for a screenshot.
#[cfg(debug_assertions)]
fn demo(s: &mut Setup, step: &str) {
    let (p, stage): (Progress, Stage) = match step {
        "working" => (("Copiando o DomGlass".into(), 0.45, None), Stage::Working),
        "done" => (("Pronto".into(), 1.0, Some(Ok(()))), Stage::Done),
        "failed" => ((String::new(), 1.0, Some(Err("O DomGlass aberto não fechou. Feche ele e tente de novo.".into()))), Stage::Failed),
        _ => return,
    };
    s.bar = p.1;
    s.stage = stage;
    if let Ok(mut g) = PROGRESS.lock() {
        *g = p;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setup_named_exe_installs() {
        assert!(wants_setup("DomGlass-Setup.exe"));
        assert!(wants_setup("domglass-setup (1).exe"));
        assert!(!wants_setup("domglass.exe"));
    }

    #[test]
    fn installed_apps_entry_points_at_the_installed_exe() {
        let exe = Path::new(r"C:\Users\Ana\AppData\Local\Programs\DomGlass\domglass.exe");
        let v = uninstall_values(exe, "1.2.3", 9000);
        let get = |n: &str| v.iter().find(|(k, _)| *k == n).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("UninstallString"), Value::Text(r#""C:\Users\Ana\AppData\Local\Programs\DomGlass\domglass.exe" --uninstall"#.into()));
        assert_eq!(get("DisplayIcon"), Value::Text(r"C:\Users\Ana\AppData\Local\Programs\DomGlass\domglass.exe,0".into()));
        assert_eq!(get("InstallLocation"), Value::Text(r"C:\Users\Ana\AppData\Local\Programs\DomGlass".into()));
        assert_eq!(get("DisplayVersion"), Value::Text("1.2.3".into()));
        assert_eq!(get("EstimatedSize"), Value::Number(9000));
    }

    #[test]
    fn it_installs_per_user_without_admin() {
        let d = install_dir();
        assert!(d.ends_with(r"Programs\DomGlass"));
        assert!(!d.starts_with(r"C:\Program Files"), "Program Files would need admin");
    }

    #[test]
    fn a_shortcut_is_written_and_points_at_its_target() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let dir = std::env::temp_dir().join(format!("domglass-lnk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lnk = dir.join(LINK);
        let target = std::env::current_exe().unwrap();
        shortcut(&lnk, &target, "--tray-host").unwrap();
        let back = crate::winlist::shortcut_target(&lnk).map(|t| t.to_lowercase());
        assert_eq!(back, Some(target.to_string_lossy().to_lowercase()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
