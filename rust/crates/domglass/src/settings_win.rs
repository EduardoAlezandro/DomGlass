//! The settings window (C#: SettingsWindow.cs): which monitors get the bar and the dock, the Windows key, start with Windows, the
//! accent colour, how dark the glass is, and the apps pinned to the dock. A glass window that draws its own checkboxes, slider and
//! list; every change is applied when Salvar is pressed.

use std::cell::RefCell;
use std::rc::Rc;

use rf_glass::GlassOptions;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::lucide::Icon;
use crate::settings::{self, Settings};
use crate::ui::{self, Align, Argb, Canvas, Panel, R, Style, TextBox, Weight, Win, white};

const W: f32 = 560.0;
const TITLE_H: f32 = 44.0;
const X0: f32 = 22.0;
const WIDE: f32 = W - 2.0 * X0;
const RADIUS: f32 = 12.0;
const LIST_H: f32 = 140.0;
const ROW_H: f32 = 28.0;
const SLIDER_X: f32 = X0 + 200.0;
const SMOKE: Argb = 0x5914_1418;

/// What a click can hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Id {
    Close,
    Bar(usize),
    Dock(usize),
    HideTaskbar,
    WinKey,
    Startup,
    Folders,
    Accent,
    Glass,
    Pin(usize),
    Add,
    Remove,
    Up,
    Down,
    Quit,
    Save,
}

/// The window's height in DIP for `monitors` monitor rows (the sum of the sections below).
pub fn height(monitors: usize) -> f32 {
    TITLE_H + 4.0 // title row
        + 42.0 + 40.0 + monitors as f32 * 30.0 // Monitores: header, note, one row each
        + 42.0 + 4.0 * 28.0 + 42.0 + 44.0 // Geral: header, four checks, accent, glass
        + 42.0 + LIST_H + 42.0 // Fixados no dock: header, list, buttons
        + 58.0 + 22.0 // the action row and the bottom margin
}

/// Snaps a slider position (0..=1 along the track) to the 5 % steps of 0 to 90 %.
pub fn slider_value(t: f32) -> i32 {
    (((t.clamp(0.0, 1.0) * 90.0) / 5.0).round() as i32 * 5).clamp(0, 90)
}

/// `list` with the item at `i` moved by `delta` (Subir / Descer); the new index.
pub fn move_item(list: &mut [String], i: usize, delta: i32) -> Option<usize> {
    let j = i as i32 + delta;
    if i >= list.len() || j < 0 || j as usize >= list.len() {
        return None;
    }
    list.swap(i, j as usize);
    Some(j as usize)
}

struct MonRow {
    key: String,
    label: String,
    bar: bool,
    dock: bool,
}

pub struct SettingsWin {
    win: Win,
    mons: Vec<MonRow>,
    hide_taskbar: bool,
    win_key: bool,
    startup: bool,
    /// folders open in DomGlass (the registry, see explorer::shell)
    folders: bool,
    accent: TextBox,
    accent_focus: bool,
    glass: i32,
    pinned: Vec<String>,
    sel: Option<usize>,
    list_scroll: usize,
    hits: Vec<(R, Id)>,
    hover: Option<Id>,
    dragging: bool,
    visible: bool,
    caret_on: bool,
}

thread_local! {
    static INSTANCE: RefCell<Option<Rc<RefCell<SettingsWin>>>> = const { RefCell::new(None) };
}

/// Opens the window (or brings it up, with the settings as they are now).
pub fn open() {
    let rc = INSTANCE.with_borrow_mut(|i| {
        if i.is_none() {
            match SettingsWin::create() {
                Ok(s) => *i = Some(s),
                Err(e) => log::error!("settings window: {e}"),
            }
        }
        i.clone()
    });
    if let Some(rc) = rc
        && let Ok(mut s) = rc.try_borrow_mut()
    {
        s.show();
    }
}

pub fn close_all() {
    INSTANCE.with_borrow_mut(|i| {
        if let Some(rc) = i.take()
            && let Ok(s) = rc.try_borrow()
        {
            crate::pop::cut(s.win.hwnd);
            rf_glass::detach(s.win.hwnd.0 as isize);
            ui::unregister_panel(s.win.hwnd);
            unsafe {
                let _ = DestroyWindow(s.win.hwnd);
            }
        }
    });
}

impl SettingsWin {
    fn create() -> windows::core::Result<Rc<RefCell<SettingsWin>>> {
        let hwnd = ui::create_popup((0, 0, 560, 600), true)?;
        // a normal window in the taskbar's sense: it keeps the focus when clicked away from, and is not a tool window
        let s = SettingsWin {
            win: Win::new(hwnd, 1.0)?,
            mons: Vec::new(),
            hide_taskbar: true,
            win_key: true,
            startup: false,
            folders: false,
            accent: TextBox::default(),
            accent_focus: false,
            glass: 10,
            pinned: Vec::new(),
            sel: None,
            list_scroll: 0,
            hits: Vec::new(),
            hover: None,
            dragging: false,
            visible: false,
            caret_on: true,
        };
        let rc = Rc::new(RefCell::new(s));
        ui::register_panel(hwnd, rc.clone());
        if !rf_glass::attach_with(hwnd.0 as isize, GlassOptions { radius_px: Some(RADIUS), cut_corners: true, ..GlassOptions::window(true) }) {
            log::warn!("settings window: rf-glass did not attach");
        }
        Ok(rc)
    }

    /// Loads the current settings into the controls and shows the window on the monitor under the mouse.
    fn show(&mut self) {
        let cfg = settings::get();
        let mut mons = crate::app::monitors();
        mons.sort_by_key(|m| !m.primary);
        self.mons = mons
            .iter()
            .enumerate()
            .map(|(n, m)| {
                let key = settings::key(m.rect.l, m.rect.t, m.rect.r, m.rect.b);
                MonRow {
                    label: format!("Monitor {}: {}x{}{}", n + 1, m.rect.r - m.rect.l, m.rect.b - m.rect.t, if m.primary { " (principal)" } else { "" }),
                    bar: settings::shows(&cfg.bar_monitors, &key, m.primary),
                    dock: settings::shows(&cfg.dock_monitors, &key, m.primary),
                    key,
                }
            })
            .collect();
        self.hide_taskbar = cfg.hide_taskbar;
        self.win_key = cfg.win_key_opens_search;
        self.startup = crate::app::startup_enabled();
        self.folders = crate::explorer::is_default_explorer();
        self.accent = TextBox { text: cfg.accent.clone(), caret: cfg.accent.chars().count(), all: false };
        self.accent_focus = false;
        self.glass = cfg.glass_opacity.clamp(0, 90);
        self.pinned = cfg.pinned.clone();
        self.sel = None;
        self.list_scroll = 0;
        let Some(mon) = ui::under_mouse() else { return };
        self.win.scale = mon.scale;
        let (w, h) = ((W * mon.scale) as i32, (height(self.mons.len()) * mon.scale) as i32);
        let (cx, cy) = ((mon.work.left + mon.work.right) / 2, (mon.work.top + mon.work.bottom) / 2);
        unsafe {
            let _ = SetWindowPos(self.win.hwnd, Some(HWND_TOP), cx - w / 2, cy - h / 2, w, h, SWP_NOACTIVATE);
        }
        self.win.resized(w, h);
        rf_glass::set_options(self.win.hwnd.0 as isize, GlassOptions { radius_px: Some(RADIUS * mon.scale), cut_corners: true, ..GlassOptions::window(true) });
        self.visible = true;
        unsafe {
            let _ = ShowWindow(self.win.hwnd, SW_SHOW);
            SetTimer(Some(self.win.hwnd), 1, 530, None);
        }
        let opts = GlassOptions { radius_px: Some(RADIUS * mon.scale), cut_corners: true, ..GlassOptions::window(true) };
        crate::pop::show(self.win.hwnd, &self.win.gfx.visual, &self.win.gfx.dcomp, opts, crate::pop::DIALOG);
        rf_glass::shown(self.win.hwnd.0 as isize);
        ui::force_foreground(self.win.hwnd);
        self.paint();
    }

    fn close(&mut self) {
        self.visible = false;
        unsafe {
            let _ = KillTimer(Some(self.win.hwnd), 1);
        }
        crate::pop::hide(self.win.hwnd);
    }

    /// The settings as the controls say, over the current ones (layouts, orders and the tray's lists are kept).
    fn collect(&self) -> Settings {
        let mut s = settings::get();
        s.bar_monitors = Some(self.mons.iter().filter(|m| m.bar).map(|m| m.key.clone()).collect());
        s.dock_monitors = Some(self.mons.iter().filter(|m| m.dock).map(|m| m.key.clone()).collect());
        s.pinned = self.pinned.clone();
        s.accent = self.accent.text.trim().to_string();
        s.hide_taskbar = self.hide_taskbar;
        s.win_key_opens_search = self.win_key;
        s.glass_opacity = self.glass;
        s
    }

    fn click(&mut self, id: Id, x: f32) {
        self.accent_focus = id == Id::Accent;
        match id {
            Id::Close => self.close(),
            Id::Bar(i) => self.mons[i].bar = !self.mons[i].bar,
            Id::Dock(i) => self.mons[i].dock = !self.mons[i].dock,
            Id::HideTaskbar => self.hide_taskbar = !self.hide_taskbar,
            Id::WinKey => self.win_key = !self.win_key,
            Id::Startup => self.startup = !self.startup,
            Id::Folders => self.folders = !self.folders,
            Id::Accent => {}
            Id::Glass => self.set_glass(x),
            Id::Pin(i) => self.sel = Some(i),
            Id::Add => {
                if let Some(p) = pick_program(self.win.hwnd) {
                    self.pinned.push(p);
                    self.sel = Some(self.pinned.len() - 1);
                }
            }
            Id::Remove => {
                if let Some(i) = self.sel.filter(|&i| i < self.pinned.len()) {
                    self.pinned.remove(i);
                    self.sel = None;
                }
            }
            Id::Up => self.sel = self.sel.and_then(|i| move_item(&mut self.pinned, i, -1)).or(self.sel),
            Id::Down => self.sel = self.sel.and_then(|i| move_item(&mut self.pinned, i, 1)).or(self.sel),
            Id::Quit => {
                self.close();
                unsafe { PostQuitMessage(0) };
            }
            Id::Save => {
                let s = self.collect();
                self.close();
                if self.folders != crate::explorer::is_default_explorer() && !crate::explorer::set_default_explorer(self.folders) {
                    log::warn!("settings: could not change which app opens folders");
                }
                crate::app::save_settings(s, self.startup);
            }
        }
    }

    fn set_glass(&mut self, x: f32) {
        let track = R::new(SLIDER_X, 0.0, X0 + WIDE - SLIDER_X, 0.0);
        self.glass = slider_value((x - track.x) / track.w);
    }

    fn at(&self, lp: LPARAM) -> (f32, f32, Option<Id>) {
        let s = self.win.scale;
        let (x, y) = ((((lp.0 & 0xFFFF) as i16) as f32) / s, ((((lp.0 >> 16) & 0xFFFF) as i16) as f32) / s);
        (x, y, self.hits.iter().rev().find(|h| h.0.contains(x, y)).map(|h| h.1))
    }

    fn paint(&mut self) {
        if !self.visible {
            return;
        }
        let (mons, hide, wk, st, glass, folders) = (&self.mons, self.hide_taskbar, self.win_key, self.startup, self.glass, self.folders);
        let (accent, focus, pinned, sel, hover, caret) = (&self.accent, self.accent_focus, &self.pinned, self.sel, self.hover, self.caret_on);
        let (scroll, hits) = (self.list_scroll, &mut self.hits);
        let r = self.win.draw(1.0, |c, w, h| {
            hits.clear();
            let full = R::new(0.0, 0.0, w, h);
            c.round(full, RADIUS, SMOKE);
            c.round(full, RADIUS, white(0x12));
            c.outline(full, RADIUS, white(0x50), 1.0);
            let mut y = 0.0;
            c.text("DomGlass", Style::new(15.0, Weight::Semi, Align::Left), R::new(X0, 0.0, 300.0, TITLE_H), 0xFFFF_FFFF);
            let close = R::new(W - 14.0 - 40.0, 6.0, 40.0, 32.0);
            button_glyph(c, close, Icon::X, hover == Some(Id::Close));
            hits.push((close, Id::Close));
            y += TITLE_H + 4.0;

            y = header(c, y, "Monitores");
            c.text(
                "Se nenhuma barra marcada, o monitor principal mantém a dele, para estas configurações continuarem acessíveis.",
                Style::new(13.0, Weight::Normal, Align::Left).wrapped(),
                R::new(X0, y - 6.0, WIDE, 36.0),
                white(0xA6),
            );
            y += 34.0;
            for (i, m) in mons.iter().enumerate() {
                c.text(&m.label, Style::new(13.0, Weight::Normal, Align::Left), R::new(X0, y, 300.0, 30.0), 0xFFFF_FFFF);
                check(c, hits, R::new(X0 + 300.0, y, 90.0, 30.0), "Barra", m.bar, Id::Bar(i));
                check(c, hits, R::new(X0 + 400.0, y, 90.0, 30.0), "Dock", m.dock, Id::Dock(i));
                y += 30.0;
            }

            y = header(c, y, "Geral");
            for (label, on, id) in [
                ("Esconder barra de tarefas do Windows", hide, Id::HideTaskbar),
                ("Tecla Windows abre a busca do DomGlass (Ctrl+Esc abre o Iniciar)", wk, Id::WinKey),
                ("Iniciar com o Windows", st, Id::Startup),
                ("Abrir pastas no DomGlass (Win+E e pastas de outros apps)", folders, Id::Folders),
            ] {
                check(c, hits, R::new(X0, y - 4.0, WIDE, 28.0), label, on, id);
                y += 28.0;
            }
            y += 6.0;
            c.text("Cor de destaque (#RRGGBB)", Style::new(13.0, Weight::Normal, Align::Left), R::new(X0, y, 200.0, 30.0), 0xFFFF_FFFF);
            let field = R::new(SLIDER_X, y, 110.0, 30.0);
            c.round(field, 6.0, white(0x1A));
            c.outline(field, 6.0, if focus { 0xFF7C_5CFF } else { white(0x40) }, 1.0);
            c.clip(field.inset(2.0));
            c.text(&accent.text, Style::new(13.0, Weight::Normal, Align::Left), field.offset(8.0, 0.0), 0xFFFF_FFFF);
            if focus && caret {
                c.fill(R::new(field.x + 8.0 + ui::text_width(accent.before_caret(), Style::new(13.0, Weight::Normal, Align::Left)), field.y + 6.0, 1.5, 18.0), 0xFFFF_FFFF);
            }
            c.unclip();
            hits.push((field, Id::Accent));
            let (r8, g8, b8) = settings::parse_accent(&accent.text);
            c.round(R::new(field.right() + 10.0, y + 5.0, 20.0, 20.0), 5.0, 0xFF00_0000 | (r8 as u32) << 16 | (g8 as u32) << 8 | b8 as u32);
            y += 42.0;

            c.text(&format!("Escurecer o vidro: {glass}%"), Style::new(13.0, Weight::Normal, Align::Left), R::new(X0, y, 200.0, 30.0), 0xFFFF_FFFF);
            let track = R::new(SLIDER_X, y + 13.0, X0 + WIDE - SLIDER_X, 4.0);
            c.round(track, 2.0, white(0x40));
            let tx = track.x + track.w * glass as f32 / 90.0;
            c.round(R::new(track.x, track.y, tx - track.x, 4.0), 2.0, 0xFF7C_5CFF);
            c.round(R::new(tx - 8.0, y + 7.0, 16.0, 16.0), 8.0, 0xFFFF_FFFF);
            hits.push((R::new(track.x - 8.0, y, track.w + 16.0, 30.0), Id::Glass));
            y += 44.0;

            y = header(c, y, "Fixados no dock");
            let list = R::new(X0, y, WIDE, LIST_H);
            c.round(list, 6.0, white(0x1A));
            c.outline(list, 6.0, white(0x40), 1.0);
            c.clip(list.inset(1.0));
            for (n, p) in pinned.iter().enumerate().skip(scroll).take((LIST_H / ROW_H) as usize + 1) {
                let row = R::new(list.x + 2.0, list.y + 2.0 + (n - scroll) as f32 * ROW_H, list.w - 4.0, ROW_H);
                if sel == Some(n) {
                    c.round(row, 6.0, white(0x26));
                }
                c.text(p, Style::new(13.0, Weight::Normal, Align::Left), R::new(row.x + 8.0, row.y, row.w - 16.0, ROW_H), 0xFFFF_FFFF);
                hits.push((row.intersect_y(list.y, list.bottom()), Id::Pin(n)));
            }
            c.unclip();
            y += LIST_H + 6.0;
            let mut bx = X0;
            for (label, id) in [("Adicionar...", Id::Add), ("Remover", Id::Remove), ("Subir", Id::Up), ("Descer", Id::Down)] {
                bx += button(c, hits, bx, y, label, id, hover) + 8.0;
            }
            y += 36.0;

            y += 22.0;
            let (qw, sw) = (ui::text_width("Sair do DomGlass", BTN) + 28.0, ui::text_width("Salvar", BTN) + 28.0);
            button(c, hits, X0 + WIDE - sw, y, "Salvar", Id::Save, hover);
            button(c, hits, X0 + WIDE - sw - 8.0 - qw, y, "Sair do DomGlass", Id::Quit, hover);
        });
        if let Err(e) = r {
            log::warn!("settings window: draw failed: {e}");
        }
    }
}

const BTN: Style = Style::new(13.0, Weight::Normal, Align::Left);

impl R {
    /// The part of this rect between two y values (a list row cut by the list's edge must not be clickable outside it).
    fn intersect_y(&self, top: f32, bottom: f32) -> R {
        let (t, b) = (self.y.max(top), self.bottom().min(bottom));
        R::new(self.x, t, self.w, (b - t).max(0.0))
    }
}

fn header(c: &Canvas, y: f32, text: &str) -> f32 {
    c.text(text, Style::new(16.0, Weight::Semi, Align::Left), R::new(X0, y + 14.0, WIDE, 22.0), 0xFFFF_FFFF);
    y + 42.0
}

fn check(c: &Canvas, hits: &mut Vec<(R, Id)>, row: R, label: &str, on: bool, id: Id) {
    let b = R::new(row.x, row.y + (row.h - 18.0) / 2.0, 18.0, 18.0);
    if on {
        c.round(b, 4.0, 0xFF7C_5CFF);
        c.icon(Icon::Check, Style::icons(12.0, Align::Center), b, 0xFFFF_FFFF);
    } else {
        c.outline(b, 4.0, white(0x99), 1.5);
    }
    c.text(label, Style::new(13.0, Weight::Normal, Align::Left), R::new(b.right() + 10.0, row.y, row.w - 30.0, row.h), 0xFFFF_FFFF);
    hits.push((row, id));
}

fn button(c: &Canvas, hits: &mut Vec<(R, Id)>, x: f32, y: f32, label: &str, id: Id, hover: Option<Id>) -> f32 {
    let w = ui::text_width(label, BTN) + 28.0;
    let r = R::new(x, y, w, 32.0);
    c.round(r, 10.0, if hover == Some(id) { white(0x30) } else { white(0x1A) });
    c.text(label, Style::new(13.0, Weight::Normal, Align::Center), r, 0xFFFF_FFFF);
    hits.push((r, id));
    w
}

fn button_glyph(c: &Canvas, r: R, glyph: Icon, hot: bool) {
    if hot {
        c.round(r, 10.0, white(0x24));
    }
    c.icon(glyph, Style::icons(14.0, Align::Center), r, 0xFFFF_FFFF);
}

/// The open-file dialog for an exe or a shortcut (links are followed, as the C# dialog does).
fn pick_program(owner: HWND) -> Option<String> {
    use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW};
    use windows::core::PWSTR;
    let filter: Vec<u16> = "Programas e atalhos\0*.exe;*.lnk\0\0".encode_utf16().collect();
    let mut file = vec![0u16; 1024];
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let n = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    Some(String::from_utf16_lossy(&file[..n]))
}

impl Panel for SettingsWin {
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
                let over_close = self.hits.iter().any(|h| h.1 == Id::Close && h.0.contains(x, y));
                return Some(LRESULT(if y < TITLE_H && !over_close { HTCAPTION } else { HTCLIENT } as isize)); // the top 44 DIP drag the window
            }
            WM_SIZE => {
                self.win.resized((lp.0 & 0xFFFF) as i32, ((lp.0 >> 16) & 0xFFFF) as i32);
                self.paint();
            }
            WM_DPICHANGED => {
                self.win.scale = (wp.0 & 0xFFFF) as f32 / 96.0;
                return Some(LRESULT(0));
            }
            WM_CLOSE => self.close(),
            WM_TIMER => {
                self.caret_on = !self.caret_on;
                if self.accent_focus {
                    self.paint();
                }
            }
            WM_MOUSEMOVE => {
                let (x, _, id) = self.at(lp);
                if self.dragging {
                    self.set_glass(x);
                    self.paint();
                } else if id != self.hover {
                    self.hover = id;
                    self.paint();
                }
            }
            WM_LBUTTONDOWN => {
                let (x, _, id) = self.at(lp);
                match id {
                    Some(id) => {
                        if id == Id::Glass {
                            self.dragging = true;
                            unsafe {
                                SetCapture(hwnd);
                            }
                        }
                        self.click(id, x);
                    }
                    None => self.accent_focus = false,
                }
                self.paint();
            }
            WM_LBUTTONUP => {
                if self.dragging {
                    self.dragging = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
                let max = self.pinned.len().saturating_sub((LIST_H / ROW_H) as usize);
                self.list_scroll = if delta > 0 { self.list_scroll.saturating_sub(1) } else { (self.list_scroll + 1).min(max) };
                self.paint();
            }
            WM_CHAR if self.accent_focus => {
                let ch = String::from_utf16_lossy(&[wp.0 as u16]);
                if !ui::key_down(ui::VK_CONTROL) && self.accent.insert(&ch) {
                    self.paint();
                }
            }
            WM_KEYDOWN if self.accent_focus => {
                use windows::Win32::UI::Input::KeyboardAndMouse::*;
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_BACK => {
                        self.accent.backspace();
                    }
                    VK_DELETE => {
                        self.accent.delete();
                    }
                    VK_LEFT => self.accent.left(),
                    VK_RIGHT => self.accent.right(),
                    VK_HOME => self.accent.home(),
                    VK_END => self.accent.end(),
                    _ => return None,
                }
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

    #[test]
    fn the_slider_snaps_to_5_percent_between_0_and_90() {
        assert_eq!(slider_value(0.0), 0);
        assert_eq!(slider_value(1.0), 90);
        assert_eq!(slider_value(0.5), 45);
        assert_eq!(slider_value(0.12), 10);
        assert_eq!(slider_value(-3.0), 0);
        assert_eq!(slider_value(9.0), 90);
    }

    #[test]
    fn pins_move_one_place_and_stop_at_the_ends() {
        let mut l: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(move_item(&mut l, 1, -1), Some(0));
        assert_eq!(l, ["b", "a", "c"]);
        assert_eq!(move_item(&mut l, 0, -1), None);
        assert_eq!(move_item(&mut l, 2, 1), None);
        assert_eq!(move_item(&mut l, 0, 1), Some(1));
        assert_eq!(l, ["a", "b", "c"]);
        assert_eq!(move_item(&mut l, 9, 1), None);
    }

    #[test]
    fn the_window_grows_by_one_row_per_monitor() {
        assert_eq!(height(2) - height(1), 30.0);
        // fits a 1080p screen at 125 % with room for the bar: 1080 / 1.25 = 864
        assert!(height(1) > 500.0 && height(1) < 760.0, "{}", height(1));
    }

    #[test]
    fn a_list_row_is_clickable_only_inside_the_list() {
        let row = R::new(0.0, 90.0, 10.0, 28.0);
        let cut = row.intersect_y(100.0, 200.0);
        assert_eq!((cut.y, cut.h), (100.0, 18.0));
        assert_eq!(R::new(0.0, 300.0, 5.0, 28.0).intersect_y(100.0, 200.0).h, 0.0);
    }
}
