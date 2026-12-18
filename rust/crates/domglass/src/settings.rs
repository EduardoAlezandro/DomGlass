//! `%APPDATA%\DomGlass\settings.json` (C#: Settings). The SAME file and property names as the C# app (System.Text.Json, PascalCase),
//! so one file serves both while they live side by side. `DOMGLASS_CONFIG_DIR` points everything (settings and the file index) at
//! another folder: tests never touch the real one.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct SearchLayout {
    pub width: f64,
    pub height: f64,
    pub zoom: f64,
}

impl Default for SearchLayout {
    fn default() -> Self {
        SearchLayout { width: 720.0, height: 560.0, zoom: 1.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    /// Monitor keys that get a top bar / dock. `None` = only the primary monitor.
    pub bar_monitors: Option<Vec<String>>,
    pub dock_monitors: Option<Vec<String>>,
    pub pinned: Vec<String>,
    pub accent: String,
    pub hide_taskbar: bool,
    /// Tapping the Windows key opens DomGlass's search instead of Start (Ctrl+Esc still opens Start).
    pub win_key_opens_search: bool,
    /// Dark tint over the blur, 0 to 90 %.
    pub glass_opacity: i32,
    /// Search size (DIP) and zoom per monitor (`key`), remembered when it closes.
    pub search_layouts: HashMap<String, SearchLayout>,
    /// Dock icon order (exe paths) as the user dragged them.
    pub dock_order: Vec<String>,
    /// Tray order and hidden icons: written by the other half of the port; kept here so saving never drops them.
    pub tray_order: Vec<String>,
    pub tray_hidden: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        Settings {
            bar_monitors: None,
            dock_monitors: None,
            pinned: vec![format!(r"{win}\explorer.exe")],
            accent: "#7C5CFF".into(),
            hide_taskbar: true,
            win_key_opens_search: true,
            glass_opacity: 10,
            search_layouts: HashMap::new(),
            dock_order: Vec::new(),
            tray_order: Vec::new(),
            tray_hidden: Vec::new(),
        }
    }
}

/// A monitor's key: resolution and position (C#: Settings.Key). `DISPLAYn` numbers change between boots, these do not.
// ponytail: rearranging the monitors falls back to the primary default, as the C# does.
pub fn key(l: i32, t: i32, r: i32, b: i32) -> String {
    format!("{}x{}@{},{}", r - l, b - t, l, t)
}

/// Does a piece (bar or dock) show on this monitor? No choice saved: the primary only (C#: Settings.Shows).
pub fn shows(chosen: &Option<Vec<String>>, key: &str, primary: bool) -> bool {
    chosen.as_ref().map_or(primary, |c| c.iter().any(|k| k == key))
}

/// Position of `key` in a saved order (case-insensitive); not listed = after everything listed (C#: Settings.Rank).
pub fn rank(order: &[String], key: &str) -> usize {
    order.iter().position(|o| o.eq_ignore_ascii_case(key)).unwrap_or(usize::MAX)
}

/// Items placed by a saved order; the ones not in it keep their relative place after (C#: Settings.SortBy).
pub fn sort_by<T>(items: Vec<T>, key: impl Fn(&T) -> String, order: &[String]) -> Vec<T> {
    let mut v: Vec<(usize, T)> = items.into_iter().map(|x| (rank(order, &key(&x)), x)).collect();
    v.sort_by_key(|p| p.0); // stable
    v.into_iter().map(|p| p.1).collect()
}

/// `#RRGGBB` or `#AARRGGBB` as opaque RGB (r, g, b); anything else is the C# fallback, MediumPurple.
pub fn parse_accent(s: &str) -> (u8, u8, u8) {
    let h = s.trim().trim_start_matches('#');
    let v = match h.len() {
        6 | 8 => u32::from_str_radix(h, 16).ok(),
        _ => None,
    };
    match v {
        Some(v) => ((v >> 16) as u8, (v >> 8) as u8, v as u8),
        None => (0x93, 0x70, 0xDB),
    }
}

impl Settings {
    pub fn parse(json: &str) -> Settings {
        serde_json::from_str(json).unwrap_or_default()
    }

    pub fn accent_rgb(&self) -> (u8, u8, u8) {
        parse_accent(&self.accent)
    }

    /// The search layout saved for a monitor (default when none).
    pub fn layout(&mut self, monitor: &str) -> &mut SearchLayout {
        self.search_layouts.entry(monitor.to_string()).or_default()
    }
}

/// True when `DOMGLASS_CONFIG_DIR` is set: a test run, which must not touch the real registry, taskbar or files.
pub fn overridden() -> bool {
    std::env::var_os("DOMGLASS_CONFIG_DIR").is_some()
}

fn special(var: &str) -> PathBuf {
    std::env::var_os("DOMGLASS_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os(var).unwrap_or_default()).join("DomGlass"))
}

/// Where settings.json lives (C#: %APPDATA%\DomGlass).
pub fn config_dir() -> PathBuf {
    special("APPDATA")
}

/// Where files.idx and the logs live (C#: %LOCALAPPDATA%\DomGlass).
pub fn local_dir() -> PathBuf {
    special("LOCALAPPDATA")
}

fn file() -> PathBuf {
    config_dir().join("settings.json")
}

static WIN_KEY: AtomicBool = AtomicBool::new(true);

/// The Windows key hook runs on its own thread and cannot read the thread-local settings.
pub fn win_key_opens_search() -> bool {
    WIN_KEY.load(Ordering::Relaxed)
}

thread_local! {
    static CONFIG: RefCell<Settings> = RefCell::new(Settings::default());
}

pub fn load() {
    let s = std::fs::read_to_string(file()).map(|t| Settings::parse(&t)).unwrap_or_default();
    replace(s, false);
}

/// A copy of the current settings.
pub fn get() -> Settings {
    CONFIG.with_borrow(Settings::clone)
}

pub fn with<R>(f: impl FnOnce(&Settings) -> R) -> R {
    CONFIG.with_borrow(f)
}

/// Changes the settings and writes them (C#: App.Config.X = ...; Save()).
pub fn update(f: impl FnOnce(&mut Settings)) {
    let s = CONFIG.with_borrow_mut(|c| {
        f(c);
        c.clone()
    });
    replace(s, true);
}

pub fn replace(s: Settings, save: bool) {
    WIN_KEY.store(s.win_key_opens_search, Ordering::Relaxed);
    if save {
        let dir = config_dir();
        let json = serde_json::to_string_pretty(&s).unwrap_or_default();
        if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(file(), json)) {
            log::warn!("settings: could not save: {e}");
        }
    }
    CONFIG.with_borrow_mut(|c| *c = s);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn reads_the_csharp_file() {
        // what System.Text.Json writes for the C# class
        let json = r##"{
  "BarMonitors": ["1920x1080@836,-1080"],
  "DockMonitors": null,
  "Pinned": ["C:\\Windows\\explorer.exe"],
  "Accent": "#112233",
  "HideTaskbar": false,
  "WinKeyOpensSearch": true,
  "GlassOpacity": 35,
  "SearchLayouts": { "1920x1080@836,-1080": { "Width": 800, "Height": 600, "Zoom": 1.2 } },
  "DockOrder": ["a.exe", "b.exe"],
  "TrayOrder": ["x"],
  "TrayHidden": [],
  "Unknown": 1
}"##;
        let c = Settings::parse(json);
        assert_eq!(c.bar_monitors, Some(s(&["1920x1080@836,-1080"])));
        assert_eq!(c.dock_monitors, None);
        assert_eq!(c.pinned, s(&[r"C:\Windows\explorer.exe"]));
        assert!(!c.hide_taskbar);
        assert_eq!(c.glass_opacity, 35);
        assert_eq!(c.search_layouts["1920x1080@836,-1080"], SearchLayout { width: 800.0, height: 600.0, zoom: 1.2 });
        assert_eq!(c.dock_order, s(&["a.exe", "b.exe"]));
        assert_eq!(c.accent_rgb(), (0x11, 0x22, 0x33));
    }

    #[test]
    fn missing_fields_and_bad_files_give_defaults() {
        assert_eq!(Settings::parse("{}"), Settings::default());
        assert_eq!(Settings::parse("not json"), Settings::default());
        assert_eq!(Settings::parse(r#"{"GlassOpacity": 50}"#).glass_opacity, 50);
    }

    #[test]
    fn writes_the_property_names_the_csharp_reads() {
        let json = serde_json::to_string(&Settings::default()).unwrap_or_default();
        for name in ["BarMonitors", "DockMonitors", "Pinned", "Accent", "HideTaskbar", "WinKeyOpensSearch", "GlassOpacity", "SearchLayouts", "DockOrder", "TrayOrder", "TrayHidden"] {
            assert!(json.contains(&format!("\"{name}\"")), "{name}");
        }
        assert_eq!(Settings::parse(&json), Settings::default());
    }

    #[test]
    fn monitors_default_to_the_primary_only() {
        assert!(shows(&None, "k", true) && !shows(&None, "k", false));
        assert!(shows(&Some(s(&["k"])), "k", false) && !shows(&Some(vec![]), "k", true));
        assert_eq!(key(836, -1080, 2756, 0), "1920x1080@836,-1080");
    }

    #[test]
    fn saved_order_wins_and_the_rest_keeps_its_place() {
        let sorted = sort_by(s(&["b", "x", "a", "y"]), |k| k.clone(), &s(&["A", "b"]));
        assert_eq!(sorted, s(&["a", "b", "x", "y"]));
        assert_eq!(rank(&s(&["a"]), "A"), 0);
        assert_eq!(rank(&s(&["a"]), "z"), usize::MAX);
    }

    #[test]
    fn accent_falls_back_to_medium_purple() {
        assert_eq!(parse_accent("#7C5CFF"), (0x7C, 0x5C, 0xFF));
        assert_eq!(parse_accent("#807C5CFF"), (0x7C, 0x5C, 0xFF));
        assert_eq!(parse_accent("purple"), (0x93, 0x70, 0xDB));
        assert_eq!(parse_accent("#12"), (0x93, 0x70, 0xDB));
    }
}
