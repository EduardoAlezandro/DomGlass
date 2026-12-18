//! The search that replaces Start (C#: Launcher.cs): one glass panel with the search pill, grouped results on the left and the
//! details of the selected item with its actions on the right. Created once, only hidden and shown, so it opens at once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use rf_glass::GlassOptions;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::anim::{self, Clock, Spring};
use crate::dock::HELD;
use crate::lucide::Icon;
use crate::search::{self, Act, Item};
use crate::ui::{self, Align, Argb, Canvas, Panel, R, Style, TextBox, Weight, Win, white};

const T_CARET: usize = 1;
const T_FILES: usize = 3;
const RADIUS: f32 = 26.0;
const HEAD_H: f32 = 72.0;
/// The row of filters under the field.
const CHIPS_H: f32 = 40.0;
const CHIP: Style = Style::new(12.5, Weight::Semi, Align::Center);
/// The frame clock's id of the sliding filter pill (the window's transition has its own).
const PILL: u8 = 2;
const GLIDE: u8 = 4;
const FOOT_H: f32 = 34.0;
const DETAILS_W: f32 = 300.0;
const HEADER_ROW: f32 = 30.0;
const ROW: f32 = 48.0;
const TOP_ROW: f32 = 60.0;
const MIN_W: f32 = 480.0;
const MIN_H: f32 = 320.0;
/// The smoky glass: a dark warm tint over the blur keeps the text readable on any wallpaper while the background shows through.
const SMOKE: Argb = 0x8C1E_1818;

// ------------------------------------------------------------------ pure layout

pub fn row_h(it: &Item) -> f32 {
    if it.is_header {
        HEADER_ROW
    } else if it.is_top {
        TOP_ROW
    } else {
        ROW
    }
}

/// The top of every row, then the total height.
pub fn tops(items: &[Item]) -> Vec<f32> {
    let mut y = 0.0;
    let mut v = Vec::with_capacity(items.len() + 1);
    for it in items {
        v.push(y);
        y += row_h(it);
    }
    v.push(y);
    v
}

/// The selectable row at `y` (from the top of the list's content), if any.
pub fn row_at(items: &[Item], tops: &[f32], y: f32) -> Option<usize> {
    (0..items.len()).find(|&i| !items[i].is_header && y >= tops[i] && y < tops[i + 1])
}

/// The row `delta` selectable steps from `from` (headers are stepped over); stays where it can go no further (C#: Launcher.Move).
pub fn step(items: &[Item], from: Option<usize>, delta: i32) -> Option<usize> {
    if items.is_empty() {
        return from;
    }
    let dir = delta.signum();
    let (mut i, mut steps) = (from.map_or(-1, |f| f as i32), delta.abs());
    while steps > 0 {
        let mut j = i + dir;
        while j >= 0 && (j as usize) < items.len() && items[j as usize].is_header {
            j += dir;
        }
        if j < 0 || j as usize >= items.len() {
            break;
        }
        i = j;
        steps -= 1;
    }
    (i >= 0).then_some(i as usize)
}

pub fn first_selectable(items: &[Item]) -> Option<usize> {
    items.iter().position(|i| !i.is_header)
}

/// A pinned app as the empty search lists it.
pub struct PinRow {
    pub title: String,
    pub exe: String,
    pub launch: String,
}

fn app_item(a: &(String, String), top: bool) -> Item {
    Item { title: a.0.clone(), subtitle: "Aplicativo".into(), target: format!("{}{}", search::APPS_PREFIX, a.1), is_top: top, ..Default::default() }
}

/// What the search looks through (C#: none; Spotlight's categories). Tab and Shift+Tab, Ctrl+1 to Ctrl+7, or a click change it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Apps,
    Files,
    Folders,
    Docs,
    Images,
    Settings,
}

pub const FILTERS: [Filter; 7] = [Filter::All, Filter::Apps, Filter::Files, Filter::Folders, Filter::Docs, Filter::Images, Filter::Settings];

impl Filter {
    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "Tudo",
            Filter::Apps => "Apps",
            Filter::Files => "Arquivos",
            Filter::Folders => "Pastas",
            Filter::Docs => "Documentos",
            Filter::Images => "Imagens",
            Filter::Settings => "Configurações",
        }
    }

    pub fn index(self) -> usize {
        FILTERS.iter().position(|&f| f == self).unwrap_or(0)
    }

    /// The next filter `d` steps away, round the row.
    pub fn step(self, d: i32) -> Filter {
        FILTERS[(self.index() as i32 + d).rem_euclid(FILTERS.len() as i32) as usize]
    }

    /// Whether the results include files found after a pause, and which kinds.
    pub fn files(self) -> Option<fn(search::Kind) -> bool> {
        use search::Kind;
        match self {
            Filter::All => Some(|_| true),
            Filter::Files => Some(|k| k != Kind::Folder),
            Filter::Folders => Some(|k| k == Kind::Folder),
            Filter::Docs => Some(|k| k == Kind::Document),
            Filter::Images => Some(|k| k == Kind::Image),
            Filter::Apps | Filter::Settings => None,
        }
    }

    /// The section the files come under.
    pub fn files_header(self) -> &'static str {
        match self {
            Filter::All => "Arquivos e pastas",
            f => f.label(),
        }
    }
}

/// What the search shows for `text` with every filter (before the files, which come after a pause).
#[cfg(test)]
pub fn build_items(text: &str, apps: &[(String, String)], pins: &[PinRow]) -> Vec<Item> {
    build_items_for(text, apps, pins, Filter::All)
}

/// What the search shows for `text` under `filter` (before the files, which come after a pause): pinned + all apps when empty; the
/// calculator, the best app, the other apps and the settings pages when typing. A filter shows only its kind; the file kinds wait
/// for text.
pub fn build_items_for(text: &str, apps: &[(String, String)], pins: &[PinRow], filter: Filter) -> Vec<Item> {
    let q = text.trim();
    let mut r = Vec::new();
    match filter {
        Filter::All => {}
        Filter::Apps => {
            if q.is_empty() {
                r.push(Item::header("Todos os apps"));
                r.extend(apps.iter().map(|a| app_item(a, false)));
            } else {
                let found = search::rank(apps, q);
                if !found.is_empty() {
                    r.push(Item::header("Aplicativos"));
                    r.extend(found.iter().take(60).map(|a| app_item(a, false)));
                }
            }
            return r;
        }
        Filter::Settings => {
            let found = search::settings_results(q);
            if !found.is_empty() {
                r.push(Item::header("Configurações do Windows"));
                r.extend(found);
            }
            return r;
        }
        _ => {
            if q.is_empty() {
                r.push(Item::header(&format!("Digite para buscar em {}", filter.label().to_lowercase())));
            }
            return r;
        }
    }
    if q.is_empty() {
        if !pins.is_empty() {
            r.push(Item::header("Fixados"));
            r.extend(pins.iter().map(|p| Item { title: p.title.clone(), subtitle: "Aplicativo fixado".into(), target: p.launch.clone(), icon_path: Some(p.exe.clone()), ..Default::default() }));
        }
        r.push(Item::header("Todos os apps"));
        r.extend(apps.iter().map(|a| app_item(a, false)));
    } else {
        if let Some(v) = search::calc(q) {
            r.push(Item::header("Calculadora"));
            r.push(Item { title: v.clone(), subtitle: format!("{q} · Enter copia o resultado"), target: v, is_calc: true, ..Default::default() });
        }
        let found: Vec<(String, String)> = search::rank(apps, q).into_iter().take(8).collect();
        if let Some(best) = found.first() {
            r.push(Item::header("Melhor resultado"));
            r.push(app_item(best, true));
            if found.len() > 1 {
                r.push(Item::header("Aplicativos"));
                r.extend(found[1..].iter().map(|a| app_item(a, false)));
            }
        }
        let settings = search::settings_results(q);
        if !settings.is_empty() {
            r.push(Item::header("Configurações do Windows"));
            r.extend(settings.into_iter().take(3));
        }
    }
    r
}

/// The section a result is listed under ("Aplicativos", "Arquivos e pastas"...); the best result is an "Aplicativo".
pub fn section(items: &[Item], i: usize) -> String {
    items[..=i].iter().rev().find(|x| x.is_header).map(|h| if h.title == "Melhor resultado" { "Aplicativo".into() } else { h.title.clone() }).unwrap_or_default()
}

#[derive(Clone, Copy, Debug)]
pub struct Geo {
    /// the row of filters
    pub chips: R,
    pub lead: R,
    pub field: R,
    pub tools: [R; 3],
    pub head_line: f32,
    pub foot_line: f32,
    pub list: R,
    pub details: Option<R>,
}

/// Where everything sits in a panel of `w` x `h` DIP (zoom already applied).
pub fn geo(w: f32, h: f32) -> Geo {
    let tools = [0, 1, 2].map(|i| R::new(w - 16.0 - 34.0 * (3 - i) as f32 + 2.0, 20.0, 32.0, 32.0));
    let head_line = HEAD_H + CHIPS_H;
    let foot_line = h - FOOT_H;
    let body_top = head_line + 1.0;
    let body_h = (foot_line - body_top).max(0.0);
    let show = w >= 620.0; // a narrow window gives the list the whole width
    Geo {
        chips: R::new(16.0, HEAD_H - 6.0, (w - 32.0).max(0.0), 30.0),
        lead: R::new(22.0, 22.0, 30.0, 30.0),
        field: R::new(64.0, 22.0, (tools[0].x - 10.0 - 64.0).max(0.0), 30.0),
        tools,
        head_line,
        foot_line,
        list: R::new(8.0, body_top + 6.0, ((if show { w - DETAILS_W } else { w }) - 16.0).max(0.0), (body_h - 12.0).max(0.0)),
        details: show.then(|| R::new(w - DETAILS_W, body_top, DETAILS_W, body_h)),
    }
}

// ------------------------------------------------------------------ the panel

const FIELD: Style = Style::new(21.0, Weight::Light, Align::Left);
const TOOL: Style = Style::icons(15.0, Align::Center);

pub struct Launcher {
    win: Win,
    tb: TextBox,
    items: Vec<Item>,
    tops: Vec<f32>,
    sel: Option<usize>,
    /// Exe behind the selected item and what it offers.
    sel_path: Option<String>,
    acts: Vec<Act>,
    scroll: f32,
    target: f32,
    hover: Option<usize>,
    zoom: f32,
    icons: HashMap<(String, u32), Option<ID2D1Bitmap1>>,
    visible: bool,
    caret_on: bool,
    gliding: bool,
    last_frame: Instant,
    high: Option<u16>,
    act_rects: Vec<(R, Act)>,
    geo: Geo,
    view_h: f32,
    filter: Filter,
    /// where each filter's chip was drawn (DIP), for the clicks and the pill
    chip_rects: Vec<R>,
    /// the pill under the chosen filter slides: its left edge and width
    pill_x: Spring,
    pill_w: Spring,
    clock: Clock,
}

thread_local! {
    static INSTANCE: RefCell<Option<Rc<RefCell<Launcher>>>> = const { RefCell::new(None) };
}

fn instance() -> Option<Rc<RefCell<Launcher>>> {
    INSTANCE.with_borrow_mut(|i| {
        if i.is_none() {
            match Launcher::create() {
                Ok(l) => *i = Some(l),
                Err(e) => log::error!("search: {e}"),
            }
        }
        i.clone()
    })
}

/// Creates the window at startup (hidden), so the first Windows key press opens it at once.
pub fn warm() {
    let _ = instance();
}

pub fn toggle() {
    if let Some(rc) = instance()
        && let Ok(mut l) = rc.try_borrow_mut()
    {
        if l.visible { l.hide() } else { l.open() }
    }
}

pub fn close_all() {
    INSTANCE.with_borrow_mut(|i| {
        if let Some(rc) = i.take()
            && let Ok(l) = rc.try_borrow()
        {
            crate::pop::cut(l.win.hwnd);
            rf_glass::detach(l.win.hwnd.0 as isize);
            ui::unregister_panel(l.win.hwnd);
            unsafe {
                let _ = DestroyWindow(l.win.hwnd);
            }
        }
    });
}

impl Launcher {
    fn create() -> windows::core::Result<Rc<RefCell<Launcher>>> {
        let hwnd = ui::create_popup((0, 0, 720, 560), true)?;
        let win = Win::new(hwnd, 1.0)?;
        let l = Launcher {
            win,
            tb: TextBox::default(),
            items: Vec::new(),
            tops: vec![0.0],
            sel: None,
            sel_path: None,
            acts: Vec::new(),
            scroll: 0.0,
            target: 0.0,
            hover: None,
            zoom: 1.0,
            icons: HashMap::new(),
            visible: false,
            caret_on: true,
            gliding: false,
            last_frame: Instant::now(),
            high: None,
            act_rects: Vec::new(),
            geo: geo(720.0, 560.0),
            view_h: 0.0,
            filter: Filter::All,
            chip_rects: Vec::new(),
            pill_x: Spring::new(0.0, anim::SNAPPY),
            pill_w: Spring::new(0.0, anim::SNAPPY),
            clock: Clock::new(),
        };
        let rc = Rc::new(RefCell::new(l));
        ui::register_panel(hwnd, rc.clone());
        if !rf_glass::attach_with(hwnd.0 as isize, glass(1.0)) {
            log::warn!("search: rf-glass did not attach, the panel has no glass");
        }
        Ok(rc)
    }

    /// Centered near the top of the monitor under the mouse, with the size and zoom saved for that monitor.
    fn open(&mut self) {
        search::refresh_apps(); // in the background; new installs show up on the next open
        let Some(mon) = ui::under_mouse() else { return };
        let layout = crate::settings::with(|s| s.search_layouts.get(&mon.key).cloned()).unwrap_or_default();
        self.zoom = layout.zoom.clamp(0.7, 1.6) as f32;
        self.win.scale = mon.scale;
        let (w, h) = ((layout.width as f32 * mon.scale) as i32, (layout.height as f32 * mon.scale) as i32);
        let (ww, wh) = (mon.work.right - mon.work.left, mon.work.bottom - mon.work.top);
        self.tb.clear();
        self.filter = Filter::All;
        self.pill_w.snap(0.0); // placed under "Tudo" at once by the first paint
        self.rebuild();
        self.target = 0.0;
        self.scroll = 0.0;
        rf_glass::set_options(self.win.hwnd.0 as isize, glass(mon.scale));
        unsafe {
            let _ = SetWindowPos(self.win.hwnd, Some(HWND_TOPMOST), mon.work.left + (ww - w) / 2, mon.work.top + (wh as f32 * 0.12) as i32, w, h, SWP_NOACTIVATE);
        }
        self.win.resized(w, h);
        self.visible = true;
        HELD.store(true, std::sync::atomic::Ordering::Relaxed);
        self.caret_on = true;
        unsafe {
            let _ = ShowWindow(self.win.hwnd, SW_SHOW);
            SetTimer(Some(self.win.hwnd), T_CARET, 530, None);
        }
        crate::pop::show(self.win.hwnd, &self.win.gfx.visual, &self.win.gfx.dcomp, glass(mon.scale), crate::pop::SEARCH);
        rf_glass::shown(self.win.hwnd.0 as isize);
        ui::force_foreground(self.win.hwnd);
        self.paint();
    }

    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        HELD.store(false, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            for t in [T_CARET, T_FILES] {
                let _ = KillTimer(Some(self.win.hwnd), t);
            }
        }
        crate::pop::hide(self.win.hwnd);
        self.gliding = false;
        anim::frames_off_for(self.win.hwnd, GLIDE);
        self.save_layout();
        self.icons.clear(); // the bitmaps are rebuilt from the shared pixel cache on the next open
    }

    /// Size and zoom are remembered per monitor, for the monitor the panel ended up on (it may have been dragged).
    fn save_layout(&self) {
        let Some(mon) = ui::monitor_of(self.win.hwnd) else { return };
        let (w, h) = ((self.win.px.0 as f32 / self.win.scale) as f64, (self.win.px.1 as f32 / self.win.scale) as f64);
        if w < MIN_W as f64 {
            return;
        }
        let zoom = self.zoom as f64;
        let same = crate::settings::with(|s| s.search_layouts.get(&mon.key).is_some_and(|l| (l.width - w).abs() < 1.0 && (l.height - h).abs() < 1.0 && l.zoom == zoom));
        if !same {
            crate::settings::update(|s| {
                let l = s.layout(&mon.key);
                (l.width, l.height, l.zoom) = (w, h, zoom);
            });
        }
    }

    /// The results for the text now (no files yet) and the file search scheduled after a pause for fast typing.
    fn rebuild(&mut self) {
        let pins: Vec<PinRow> = crate::winlist::all_pins().into_iter().map(|p| PinRow { title: search::display_name(&p.exe), exe: p.exe, launch: p.launch }).collect();
        self.items = build_items_for(&self.tb.text, &search::apps(), &pins, self.filter);
        self.tops = tops(&self.items);
        self.select(first_selectable(&self.items));
        self.target = 0.0;
        self.scroll = 0.0;
        unsafe {
            let _ = KillTimer(Some(self.win.hwnd), T_FILES);
            // every kind waits for two letters; a filter of files alone starts at one
            let need = if self.filter == Filter::All { 2 } else { 1 };
            if self.filter.files().is_some() && self.tb.text.trim().chars().count() >= need {
                SetTimer(Some(self.win.hwnd), T_FILES, 120, None);
            }
        }
    }

    fn add_files(&mut self) {
        let q = self.tb.text.trim().to_string();
        let Some(keep) = self.filter.files() else { return };
        let files = search::file_results_of(&q, if self.filter == Filter::All { 12 } else { 40 }, keep);
        if files.is_empty() {
            if self.filter != Filter::All {
                self.items.push(Item::header("Nada encontrado"));
                self.tops = tops(&self.items);
                self.paint();
            }
            return;
        }
        self.items.push(Item::header(self.filter.files_header()));
        self.items.extend(files);
        self.tops = tops(&self.items);
        if self.sel.is_none() {
            self.select(first_selectable(&self.items));
        }
        self.paint();
    }

    fn select(&mut self, i: Option<usize>) {
        self.sel = i;
        let it = i.and_then(|i| self.items.get(i));
        self.sel_path = it.and_then(|r| search::exe_path(&r.target));
        self.acts = it.map(|r| search::actions_for(r, self.sel_path.as_deref())).unwrap_or_default();
    }

    fn move_by(&mut self, delta: i32) {
        let n = step(&self.items, self.sel, delta);
        self.select(n);
        if let Some(i) = n {
            let t = keep_in(self.scroll, self.view_h, self.tops[i], self.tops[i + 1] - self.tops[i]);
            self.scroll = t;
            self.target = t;
        }
    }

    /// Another filter: the results again, and the pill slides under its chip.
    fn set_filter(&mut self, f: Filter) {
        if f == self.filter {
            return;
        }
        self.filter = f;
        self.rebuild();
        self.aim_pill();
        self.paint();
    }

    fn aim_pill(&mut self) {
        let Some(r) = self.chip_rects.get(self.filter.index()).copied() else { return };
        if self.pill_w.pos == 0.0 {
            self.pill_x.snap(r.x);
            self.pill_w.snap(r.w);
            return;
        }
        self.pill_x.to(r.x);
        self.pill_w.to(r.w);
        self.clock.tick();
        anim::frames_on_for(self.win.hwnd, PILL);
    }

    /// One display frame of the pill.
    /// One vsync step of the wheel glide; the paint happens in `pill_frame`.
    fn glide_frame(&mut self) {
        if !self.gliding {
            return;
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.05);
        self.last_frame = now;
        self.scroll = ui::glide(self.scroll, self.target, dt);
        if self.scroll == self.target {
            self.gliding = false;
            anim::frames_off_for(self.win.hwnd, GLIDE);
        }
    }

    fn pill_frame(&mut self) {
        let dt = self.clock.tick();
        let moving = self.pill_x.step(dt) | self.pill_w.step(dt);
        if !moving {
            anim::frames_off_for(self.win.hwnd, PILL);
        }
        self.paint();
    }

    fn max_scroll(&self) -> f32 {
        (self.tops.last().copied().unwrap_or(0.0) - self.view_h).max(0.0)
    }

    fn set_zoom(&mut self, delta: f32) {
        self.zoom = if delta == 0.0 { 1.0 } else { ((self.zoom + delta).clamp(0.7, 1.6) * 100.0).round() / 100.0 };
    }

    /// Runs an action of the selected result (a missing action falls back to the first one) and closes.
    fn run(&mut self, act: Act, i: usize) {
        let Some(it) = self.items.get(i).cloned() else { return };
        let path = search::exe_path(&it.target);
        let acts = search::actions_for(&it, path.as_deref());
        let Some(&first) = acts.first() else { return };
        let act = if acts.contains(&act) { act } else { first };
        self.hide();
        match (act, path) {
            (Act::CopyValue, _) => ui::set_clipboard(self.win.hwnd, &it.target),
            (Act::CopyPath, Some(p)) => ui::set_clipboard(self.win.hwnd, &p),
            (Act::Location, Some(p)) => {
                // DomGlass's own file manager, the file or folder selected in the folder it is in
                let path = std::path::Path::new(&p);
                match (path.parent(), path.file_name()) {
                    (Some(dir), Some(name)) => crate::explorer::open_at(&dir.to_string_lossy(), Some(&name.to_string_lossy())),
                    _ => crate::explorer::open_at(&p, None),
                }
            }
            (Act::Admin, Some(p)) => search::run_admin(&p),
            _ => search::open(&it.target),
        }
    }

    fn power_menu(&mut self, anchor: R) {
        use crate::menu::item;
        let items = vec![
            item(1, "Bloquear", Some(Icon::Lock)),
            item(2, "Suspender", Some(Icon::Moon)),
            item(3, "Reiniciar", Some(Icon::RotateCcw)),
            item(4, "Desligar", Some(Icon::Power)),
        ];
        unsafe {
            let s = self.win.scale * self.zoom;
            let mut p = POINT { x: ((anchor.right()) * s) as i32, y: (anchor.bottom() * s) as i32 + 4 };
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(self.win.hwnd, &mut p);
            // the menu takes the focus, which would close the search: it closes only if a choice is made
            let cmd = crate::menu::pick((p.x, p.y), crate::menu::Corner::TopRight, items);
            if cmd.is_none() {
                ui::force_foreground(self.win.hwnd);
                return;
            }
            let (exe, args): (&str, &[&str]) = match cmd.unwrap_or(0) {
                1 => ("rundll32.exe", &["user32.dll,LockWorkStation"]),
                2 => ("rundll32.exe", &["powrprof.dll,SetSuspendState", "0,1,0"]),
                3 => ("shutdown.exe", &["/r", "/t", "0"]),
                4 => ("shutdown.exe", &["/s", "/t", "0"]),
                _ => return,
            };
            self.hide();
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new(exe).args(args).creation_flags(0x0800_0000).spawn(); // CREATE_NO_WINDOW
        }
    }

    // -------------------------------------------------------------- drawing

    fn paint(&mut self) {
        if !self.visible {
            return;
        }
        let zoom = self.zoom;
        let (items, tops, sel, hover, scroll, tb, acts, sel_path) = (&self.items, &self.tops, self.sel, self.hover, self.scroll, &self.tb, &self.acts, &self.sel_path);
        let (icons, act_rects, caret_on) = (&mut self.icons, &mut self.act_rects, self.caret_on);
        let (filter, pill) = (self.filter, (self.pill_x.pos, self.pill_w.pos));
        let mut chips = Vec::new();
        let mut geometry = self.geo;
        let r = self.win.draw(zoom, |c, w, h| {
            let g = geo(w, h);
            geometry = g;
            let full = R::new(0.0, 0.0, w, h);
            c.round(full, RADIUS / zoom, SMOKE);
            c.outline(full, RADIUS / zoom, white(0x40), 1.0);
            paint_head(c, &g, tb, caret_on, sel.and_then(|i| items.get(i)), icons);
            chips = paint_chips(c, g.chips, filter, pill);
            c.fill(R::new(0.0, g.head_line, w, 1.0), white(0x1E));
            paint_list(c, &g, items, tops, sel, hover, scroll, icons);
            act_rects.clear();
            if let Some(d) = g.details {
                paint_details(c, d, items, sel, sel_path.as_deref(), acts, icons, act_rects);
            }
            c.fill(R::new(0.0, g.foot_line, w, 1.0), white(0x1E));
            c.text("Pesquisa do DomGlass", Style::new(12.0, Weight::Semi, Align::Left), R::new(22.0, g.foot_line + 1.0, 300.0, FOOT_H - 1.0), white(0x80));
            c.text("Tab  Filtro      \u{21B5}  Abrir      Esc  Fechar", Style::new(12.5, Weight::Normal, Align::Right), R::new(w - 420.0, g.foot_line + 1.0, 402.0, FOOT_H - 1.0), white(0xC8));
        });
        self.geo = geometry;
        self.view_h = geometry.list.h;
        let first = self.chip_rects.is_empty() || self.pill_w.pos == 0.0;
        self.chip_rects = chips;
        if first && !self.chip_rects.is_empty() {
            self.aim_pill();
            self.paint(); // with the pill where it belongs
            return;
        }
        if let Err(e) = r {
            log::warn!("search: draw failed: {e}");
        }
    }

    fn to_dip(&self, lp: LPARAM) -> (f32, f32) {
        let s = self.win.scale * self.zoom;
        (((lp.0 & 0xFFFF) as i16) as f32 / s, (((lp.0 >> 16) & 0xFFFF) as i16) as f32 / s)
    }

    fn row_under(&self, x: f32, y: f32) -> Option<usize> {
        if !self.geo.list.contains(x, y) {
            return None;
        }
        row_at(&self.items, &self.tops, y - self.geo.list.y + self.scroll)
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
                let s = self.win.scale * self.zoom;
                let (x, y) = (p.x as f32 / s, p.y as f32 / s);
                let g = &self.geo;
                let busy = g.field.contains(x, y)
                    || self.chip_rects.iter().any(|c| c.contains(x, y))
                    || g.tools.iter().any(|t| t.contains(x, y))
                    || self.row_under(x, y).is_some()
                    || self.act_rects.iter().any(|a| a.0.contains(x, y));
                if busy { HTCLIENT } else { HTCAPTION }
            }
        };
        LRESULT(code as isize)
    }

    fn on_text_changed(&mut self) {
        self.rebuild();
        self.caret_on = true;
        self.paint();
    }

    fn key(&mut self, vk: u16) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let (ctrl, shift) = (ui::key_down(ui::VK_CONTROL), ui::key_down(ui::VK_SHIFT));
        match VIRTUAL_KEY(vk) {
            VK_TAB => self.set_filter(self.filter.step(if shift { -1 } else { 1 })),
            k if ctrl && (VK_1.0..=VK_7.0).contains(&k.0) => self.set_filter(FILTERS[(k.0 - VK_1.0) as usize]),
            VK_DOWN => self.move_by(1),
            VK_UP => self.move_by(-1),
            VK_NEXT => self.move_by(8),
            VK_PRIOR => self.move_by(-8),
            VK_ESCAPE => self.hide(),
            VK_OEM_PLUS | VK_ADD if ctrl => self.set_zoom(0.1),
            VK_OEM_MINUS | VK_SUBTRACT if ctrl => self.set_zoom(-0.1),
            VK_0 | VK_NUMPAD0 if ctrl => self.set_zoom(0.0),
            VK_RETURN | VK_E | VK_C if self.sel.is_some_and(|i| !self.items[i].is_header) => {
                let Some(act) = search::key_action(vk, ctrl, shift) else { return false };
                if act != Act::Open && !self.acts.contains(&act) {
                    return false; // e.g. Ctrl+Shift+C on an app: the text box keeps it
                }
                let Some(i) = self.sel else { return false };
                self.run(act, i);
                return true;
            }
            VK_BACK => {
                if self.tb.backspace() {
                    self.on_text_changed();
                }
            }
            VK_DELETE => {
                if self.tb.delete() {
                    self.on_text_changed();
                }
            }
            VK_LEFT => self.tb.left(),
            VK_RIGHT => self.tb.right(),
            VK_HOME => self.tb.home(),
            VK_END => self.tb.end(),
            VK_A if ctrl => self.tb.select_all(),
            VK_V if ctrl => {
                if let Some(t) = ui::get_clipboard(self.win.hwnd)
                    && self.tb.insert(t.lines().next().unwrap_or(""))
                {
                    self.on_text_changed();
                }
            }
            _ => return false,
        }
        self.paint();
        true
    }
}

fn keep_in(scroll: f32, view: f32, top: f32, h: f32) -> f32 {
    ui::keep_visible(scroll, view, top, h)
}

fn glass(scale: f32) -> GlassOptions {
    GlassOptions { radius_px: Some(RADIUS * scale), cut_corners: true, ..GlassOptions::window(true) }
}

// ------------------------------------------------------------------ painting pieces

fn paint_head(c: &Canvas, g: &Geo, tb: &TextBox, caret_on: bool, sel: Option<&Item>, icons: &mut HashMap<(String, u32), Option<ID2D1Bitmap1>>) {
    // left of the field: the selected result's icon (the lens when there is none)
    let icon = sel.filter(|i| !i.is_header && !i.is_calc).and_then(|i| ui::icon_bitmap(&c.dc, icons, i.icon_name(), crate::icons::SMALL));
    match (icon, sel.and_then(|i| i.glyph)) {
        (Some(b), _) => c.bitmap(b, g.lead, 1.0),
        (None, Some(gl)) => c.icon(gl, Style::icons(19.0, Align::Center), g.lead, white(0xE0)),
        (None, None) => c.icon(Icon::Search, Style::icons(19.0, Align::Center), g.lead, white(0xBF)),
    }
    let f = g.field;
    c.clip(f);
    if tb.text.is_empty() {
        c.text("Pesquise apps, arquivos, pastas e contas", FIELD, f, white(0x99));
    } else {
        let caret_x = ui::text_width(tb.before_caret(), FIELD);
        let shift = (caret_x - f.w + 4.0).max(0.0);
        let r = R::new(f.x - shift, f.y, f.w + shift + 400.0, f.h);
        if tb.all {
            c.round(R::new(f.x - shift, f.y + 3.0, ui::text_width(&tb.text, FIELD), f.h - 6.0), 4.0, 0x667C_5CFF);
        }
        c.text(&tb.text, FIELD, r, 0xFFFF_FFFF);
        if caret_on && !tb.all {
            c.fill(R::new(f.x - shift + caret_x, f.y + 4.0, 1.5, f.h - 8.0), 0xFFFF_FFFF);
        }
    }
    if tb.text.is_empty() && caret_on {
        c.fill(R::new(f.x, f.y + 4.0, 1.5, f.h - 8.0), 0xFFFF_FFFF);
    }
    c.unclip();
    for (r, glyph) in g.tools.iter().zip([Icon::LayoutGrid, Icon::Power, Icon::Settings]) {
        c.icon(glyph, TOOL, *r, white(0xE0));
    }
}

/// The filters, left to right, with the pill under the chosen one at `pill` (x, width; it slides). Returns where each chip is.
fn paint_chips(c: &Canvas, row: R, filter: Filter, pill: (f32, f32)) -> Vec<R> {
    let mut x = row.x;
    let mut rects = Vec::with_capacity(FILTERS.len());
    for f in FILTERS {
        let w = ui::text_width(f.label(), CHIP) + 24.0;
        rects.push(R::new(x, row.y, w, row.h));
        x += w + 4.0;
    }
    if pill.1 > 0.0 {
        let p = R::new(pill.0, row.y + 2.0, pill.1, row.h - 4.0);
        c.round(p, p.h / 2.0, white(0x30));
        c.outline(p, p.h / 2.0, white(0x26), 1.0);
    }
    for (f, r) in FILTERS.iter().zip(&rects) {
        c.text(f.label(), CHIP, *r, if *f == filter { 0xFFFF_FFFF } else { white(0x99) });
    }
    rects
}

/// A picture's thumbnail as a bitmap of this window, with its size in DIP; cached with the icons (cleared on hide).
fn thumb_bitmap(dc: &windows::Win32::Graphics::Direct2D::ID2D1DeviceContext, cache: &mut HashMap<(String, u32), Option<ID2D1Bitmap1>>, path: &str) -> Option<(ID2D1Bitmap1, f32, f32)> {
    use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
    use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    const PX: u32 = 512;
    let key = (path.to_lowercase(), u32::MAX);
    if !cache.contains_key(&key) {
        let b = crate::icons::thumbnail(path, PX).and_then(|p| {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                ..Default::default()
            };
            unsafe { dc.CreateBitmap(D2D_SIZE_U { width: p.w, height: p.h }, Some(p.bgra.as_ptr() as *const _), p.w * 4, &props).ok() }
        });
        cache.insert(key.clone(), b);
    }
    let b = cache.get(&key)?.clone()?;
    let s = unsafe { b.GetPixelSize() };
    Some((b, s.width as f32, s.height as f32))
}

fn paint_list(c: &Canvas, g: &Geo, items: &[Item], tops: &[f32], sel: Option<usize>, hover: Option<usize>, scroll: f32, icons: &mut HashMap<(String, u32), Option<ID2D1Bitmap1>>) {
    let l = g.list;
    let hidden_below = tops.last().copied().unwrap_or(0.0) - l.h - scroll;
    let layered = c.fade_clip(l, scroll.clamp(0.0, 24.0), hidden_below.clamp(0.0, 24.0));
    for (i, it) in items.iter().enumerate() {
        let y = l.y - scroll + tops[i];
        let h = tops[i + 1] - tops[i];
        if y + h < l.y || y > l.bottom() {
            continue;
        }
        let row = R::new(l.x, y, l.w, h);
        if it.is_header {
            c.text(&it.title, Style::new(12.0, Weight::Semi, Align::Left), R::new(row.x + 12.0, row.y + 6.0, row.w - 24.0, h - 6.0), white(0x99));
            continue;
        }
        let inner = row.inset(2.0);
        if sel == Some(i) {
            c.round(inner, 10.0, white(0x26));
        } else if hover == Some(i) {
            c.round(inner, 10.0, white(0x14));
        }
        let size = if it.is_top { 40.0 } else { 32.0 };
        let ir = R::new(row.x + 14.0, row.y + (h - size) / 2.0, size, size);
        if it.is_calc {
            c.icon(Icon::Calculator, Style::icons(22.0, Align::Center), ir, white(0xE0));
        } else if let Some(gl) = it.glyph {
            c.round(ir.inset(2.0), 8.0, white(0x1E));
            c.icon(gl, Style::icons(18.0, Align::Center), ir, white(0xE8));
        } else if let Some(b) = ui::icon_bitmap(&c.dc, icons, it.icon_name(), crate::icons::SMALL) {
            c.bitmap(b, ir, 1.0);
        }
        let tx = ir.right() + 12.0;
        let (title_style, sub_style) = if it.is_top { (Style::new(15.5, Weight::Semi, Align::Left), Style::new(12.0, Weight::Normal, Align::Left)) } else { (Style::new(14.0, Weight::Normal, Align::Left), Style::new(11.5, Weight::Normal, Align::Left)) };
        let tw = (row.right() - 14.0 - tx).max(0.0);
        c.text(&it.title, title_style, R::new(tx, row.y + 6.0, tw, h / 2.0 - 4.0 + if it.is_top { 2.0 } else { 0.0 }), 0xFFFF_FFFF);
        c.text(&it.subtitle, sub_style, R::new(tx, row.y + h / 2.0 - 1.0, tw, h / 2.0 - 7.0), white(0x99));
    }
    c.unfade_clip(layered);
    // a thin thumb, only a faint one
    let total = tops.last().copied().unwrap_or(0.0);
    if total > l.h && l.h > 0.0 {
        let th = (l.h * l.h / total).max(24.0);
        let ty = l.y + (l.h - th) * (scroll / (total - l.h).max(1.0));
        c.round(R::new(l.right() - 4.0, ty, 3.0, th), 1.5, white(0x40));
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_details(c: &Canvas, d: R, items: &[Item], sel: Option<usize>, path: Option<&str>, acts: &[Act], icons: &mut HashMap<(String, u32), Option<ID2D1Bitmap1>>, act_rects: &mut Vec<(R, Act)>) {
    c.fill(R::new(d.x, d.y, 1.0, d.h), white(0x1E));
    let Some(i) = sel else { return };
    let it = &items[i];
    let mut y = d.y + 18.0;
    let x = d.x + 18.0;
    let wide = d.w - 30.0;
    let thumb = (search::kind_of(&it.target, false) == search::Kind::Image).then(|| thumb_bitmap(&c.dc, icons, &it.target)).flatten();
    if let Some((b, tw, th)) = thumb {
        // the picture itself, fitted in the column (Spotlight's preview)
        let (bw, bh) = (d.w - 36.0, 170.0);
        let k = (bw / tw).min(bh / th).min(1.0);
        let (fw, fh) = (tw * k, th * k);
        let r = R::new(x + (bw - fw) / 2.0, y, fw, fh);
        c.bitmap(&b, r, 1.0);
        c.outline(r, 6.0, white(0x30), 1.0);
        y += fh + 14.0;
    } else if let Some(gl) = it.glyph {
        let r = R::new(x, y, 72.0, 72.0);
        c.round(r, 18.0, white(0x1E));
        c.icon(gl, Style::icons(38.0, Align::Center), r, white(0xF0));
        y += 72.0 + 14.0;
    } else if !it.is_calc {
        let big = ui::icon_bitmap(&c.dc, icons, it.icon_name(), crate::icons::LARGE).map(|b| b.clone());
        let b = match big {
            Some(b) => Some(b),
            None => ui::icon_bitmap(&c.dc, icons, it.icon_name(), crate::icons::SMALL).map(|b| b.clone()),
        };
        if let Some(b) = b {
            c.bitmap(&b, R::new(x, y, 72.0, 72.0), 1.0);
        }
        y += 72.0 + 14.0;
    }
    c.text(&section(items, i), Style::new(12.0, Weight::Semi, Align::Left), R::new(x, y, wide, 18.0), white(0xBF));
    y += 22.0;
    let (ts, th) = if it.is_calc { (30.0, 44.0) } else { (19.0, 52.0) };
    c.text(&it.title, Style::new(ts, Weight::Semi, Align::Left).wrapped(), R::new(x, y, wide, th), 0xFFFF_FFFF);
    y += th + 3.0;
    // files and folders show where they are; apps and pinned shortcuts keep their short subtitle
    let show_path = path.filter(|p| !it.target.to_lowercase().starts_with("shell:") && !p.to_lowercase().ends_with(".lnk"));
    let sub = if it.is_calc { it.subtitle.split(" · ").next().unwrap_or("").to_string() } else { show_path.map_or_else(|| it.subtitle.clone(), str::to_string) };
    c.text(&sub, Style::new(13.0, Weight::Normal, Align::Left).wrapped(), R::new(x, y, wide, 70.0), white(0x99));
    // the actions at the bottom, the first one is what Enter does
    let row_h = 34.0;
    let mut ay = d.bottom() - 12.0 - acts.len() as f32 * (row_h + 2.0);
    for (n, a) in acts.iter().enumerate() {
        let (label, keys) = search::describe(*a);
        let r = R::new(d.x + 10.0, ay, d.w - 20.0, row_h);
        c.round(r, 8.0, if n == 0 { white(0x1A) } else { 0 });
        c.text(label, Style::new(13.5, Weight::Normal, Align::Left), R::new(r.x + 10.0, r.y, r.w - 110.0, r.h), 0xFFFF_FFFF);
        c.text(keys, Style::new(12.5, Weight::Normal, Align::Right), R::new(r.right() - 130.0, r.y, 120.0, r.h), white(0xA6));
        act_rects.push((r, *a));
        ay += row_h + 2.0;
    }
}

// ------------------------------------------------------------------ messages

impl Panel for Launcher {
    fn msg(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_NCHITTEST => return Some(self.hit_nc(hwnd, lp)),
            WM_NCCALCSIZE if wp.0 != 0 => return Some(LRESULT(0)), // no frame: the whole window is client
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => self.hide(),
            WM_SIZE => {
                self.win.resized((lp.0 & 0xFFFF) as i32, ((lp.0 >> 16) & 0xFFFF) as i32);
                self.scroll = self.scroll.min(self.max_scroll());
                self.target = self.scroll;
                self.paint();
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
                let r = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                return Some(LRESULT(0));
            }
            WM_TIMER => match wp.0 {
                T_CARET => {
                    self.caret_on = !self.caret_on;
                    self.paint();
                }
                T_FILES => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), T_FILES);
                    }
                    self.add_files();
                }
                _ => return None,
            },
            WM_CHAR => {
                let u = wp.0 as u16;
                let ch = if (0xD800..0xDC00).contains(&u) {
                    self.high = Some(u);
                    return Some(LRESULT(0));
                } else if let Some(h) = self.high.take() {
                    String::from_utf16_lossy(&[h, u])
                } else {
                    String::from_utf16_lossy(&[u])
                };
                if !ui::key_down(ui::VK_CONTROL) && self.tb.insert(&ch) {
                    self.on_text_changed();
                }
                return Some(LRESULT(0));
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if self.key(wp.0 as u16) {
                    return Some(LRESULT(0));
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32;
                if ui::key_down(ui::VK_CONTROL) {
                    self.set_zoom(if delta > 0.0 { 0.1 } else { -0.1 });
                } else {
                    self.target = (if self.gliding { self.target } else { self.scroll } - delta * 1.2).clamp(0.0, self.max_scroll());
                    if !self.gliding {
                        self.gliding = true;
                        self.last_frame = Instant::now();
                        anim::frames_on_for(hwnd, GLIDE);
                    }
                }
                self.paint();
                return Some(LRESULT(0));
            }
            WM_MOUSEMOVE => {
                let (x, y) = self.to_dip(lp);
                let h = self.row_under(x, y);
                if h != self.hover {
                    self.hover = h;
                    self.paint();
                }
            }
            anim::WM_FRAME => {
                self.glide_frame();
                self.pill_frame();
                return Some(LRESULT(0));
            }
            WM_LBUTTONUP => {
                let (x, y) = self.to_dip(lp);
                if let Some(i) = self.row_under(x, y) {
                    let act = if ui::key_down(ui::VK_CONTROL) { Act::Location } else { Act::Open };
                    self.select(Some(i));
                    self.run(act, i);
                } else if let Some(&(_, a)) = self.act_rects.iter().find(|r| r.0.contains(x, y)) {
                    if let Some(i) = self.sel {
                        self.run(a, i);
                    }
                } else if let Some(n) = self.chip_rects.iter().position(|c| c.contains(x, y)) {
                    self.set_filter(FILTERS[n]);
                } else if self.geo.tools[0].contains(x, y) {
                    self.hide();
                    crate::launchpad::toggle();
                } else if self.geo.tools[1].contains(x, y) {
                    self.power_menu(self.geo.tools[1]);
                } else if self.geo.tools[2].contains(x, y) {
                    self.hide();
                    crate::settings_win::open();
                }
                return Some(LRESULT(0));
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(n: &str, id: &str) -> (String, String) {
        (n.into(), id.into())
    }

    fn sample() -> Vec<Item> {
        build_items("code", &[app("Visual Studio Code", "v"), app("Code Helper", "h"), app("Edge", "e"), app("Code", "c")], &[])
    }

    #[test]
    fn filters_go_round_and_show_only_their_kind() {
        assert_eq!(Filter::All.step(-1), Filter::Settings);
        assert_eq!(Filter::Settings.step(1), Filter::All);
        assert_eq!(Filter::Apps.step(2), Filter::Folders);
        let apps = [app("Visual Studio Code", "v"), app("Som do Sistema", "s")];
        // apps only: no calculator, no settings, every match listed
        let v = build_items_for("so", &apps, &[], Filter::Apps);
        assert!(v.iter().all(|i| i.is_header || i.target.starts_with(search::APPS_PREFIX)));
        assert_eq!(build_items_for("", &apps, &[], Filter::Apps).len(), 3);
        // settings only
        let v = build_items_for("som", &apps, &[], Filter::Settings);
        assert_eq!(v[1].target, "ms-settings:sound");
        assert!(v.iter().all(|i| i.is_header || i.glyph.is_some()));
        // a file kind with no text waits for it; with text the files come later
        let v = build_items_for("", &apps, &[], Filter::Images);
        assert!(v.len() == 1 && v[0].is_header);
        assert!(build_items_for("foto", &apps, &[], Filter::Images).is_empty());
        assert!(Filter::Folders.files().is_some_and(|k| k(search::Kind::Folder) && !k(search::Kind::Image)));
        assert!(Filter::Apps.files().is_none());
        // everything: the settings pages come after the apps
        let v = build_items_for("som", &apps, &[], Filter::All);
        let t: Vec<&str> = v.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(&t[..4], ["Melhor resultado", "Som do Sistema", "Configurações do Windows", "Som"]);
    }

    #[test]
    fn empty_search_lists_pins_then_every_app() {
        let pins = [PinRow { title: "Explorer".into(), exe: "C:/e.exe".into(), launch: "C:/e.lnk".into() }];
        let v = build_items("  ", &[app("A", "a"), app("B", "b")], &pins);
        let t: Vec<&str> = v.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(t, ["Fixados", "Explorer", "Todos os apps", "A", "B"]);
        assert_eq!(v[1].target, "C:/e.lnk");
        assert_eq!(v[1].icon_name(), "C:/e.exe", "a pinned .lnk shows its app's icon");
        assert_eq!(v[3].target, r"shell:AppsFolder\a");
        assert_eq!(build_items("", &[app("A", "a")], &[]).len(), 2, "no pins: no section");
    }

    #[test]
    fn typing_shows_the_best_app_then_the_others() {
        let v = sample();
        let t: Vec<&str> = v.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(t, ["Melhor resultado", "Code", "Aplicativos", "Code Helper", "Visual Studio Code"]);
        assert!(v[1].is_top && !v[3].is_top);
        assert_eq!(section(&v, 1), "Aplicativo");
        assert_eq!(section(&v, 3), "Aplicativos");
    }

    #[test]
    fn the_calculator_comes_first() {
        let v = build_items("12*3+4", &[], &[]);
        assert_eq!(v.len(), 2);
        assert!(v[0].is_header && v[1].is_calc && v[1].title == "40" && v[1].target == "40");
        assert_eq!(v[1].subtitle, "12*3+4 · Enter copia o resultado");
        assert!(build_items("zzzz", &[app("A", "a")], &[]).is_empty());
    }

    #[test]
    fn rows_stack_by_their_height() {
        let v = sample();
        let t = tops(&v);
        assert_eq!(t, [0.0, 30.0, 90.0, 120.0, 168.0, 216.0]);
        assert_eq!(row_at(&v, &t, 10.0), None, "a header is not selectable");
        assert_eq!(row_at(&v, &t, 31.0), Some(1));
        assert_eq!(row_at(&v, &t, 89.9), Some(1));
        assert_eq!(row_at(&v, &t, 130.0), Some(3));
        assert_eq!(row_at(&v, &t, 500.0), None);
    }

    #[test]
    fn keys_step_over_headers_and_stop_at_the_ends() {
        let v = sample(); // header, top, header, app, app
        assert_eq!(first_selectable(&v), Some(1));
        assert_eq!(step(&v, Some(1), 1), Some(3));
        assert_eq!(step(&v, Some(3), 1), Some(4));
        assert_eq!(step(&v, Some(4), 1), Some(4));
        assert_eq!(step(&v, Some(4), -1), Some(3));
        assert_eq!(step(&v, Some(3), -1), Some(1));
        assert_eq!(step(&v, Some(1), -1), Some(1), "the header above is not a stop");
        assert_eq!(step(&v, Some(1), 8), Some(4));
        assert_eq!(step(&v, None, 1), Some(1));
        assert_eq!(step(&[], None, 1), None);
    }

    #[test]
    fn details_hide_when_the_panel_is_narrow() {
        assert!(geo(720.0, 560.0).details.is_some());
        let n = geo(600.0, 400.0);
        assert!(n.details.is_none());
        assert_eq!(n.list.w, 600.0 - 16.0, "the list takes the whole width");
        let g = geo(720.0, 560.0);
        assert!(g.field.right() < g.tools[0].x);
        assert_eq!(g.tools[2].right(), 720.0 - 16.0);
    }
}
