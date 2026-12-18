//! What the search finds and what it can do with it (C#: Search.cs + the logic of Launcher.cs): the apps of shell:AppsFolder, ranking,
//! the calculator, files from the index, the actions of a result and their keys. Pure where it can be, tested without a screen.

use std::path::Path;
use std::sync::Mutex;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::{BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, SHGetKnownFolderPath, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING};
use windows::core::{GUID, HSTRING, PWSTR, w};

use crate::fileindex;

pub const APPS_PREFIX: &str = r"shell:AppsFolder\";

/// One row of the search: a section title or something to open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub title: String,
    pub subtitle: String,
    /// What opening runs: a path, a `shell:AppsFolder\id`, or the calculator's value.
    pub target: String,
    pub is_calc: bool,
    /// Section title ("Aplicativos", "Arquivos e pastas"...), not selectable.
    pub is_header: bool,
    /// The best match, drawn bigger at the top.
    pub is_top: bool,
    /// Where the icon comes from when it is not `target`: a pinned .lnk shows its app's icon, without the shortcut arrow.
    pub icon_path: Option<String>,
}

impl Item {
    pub fn header(title: &str) -> Item {
        Item { title: title.into(), is_header: true, ..Default::default() }
    }

    pub fn icon_name(&self) -> &str {
        self.icon_path.as_deref().unwrap_or(&self.target)
    }
}

// ------------------------------------------------------------------ apps

/// Every app in Start's "All apps" (desktop and Store): (name, id), sorted by name.
static APPS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn apps() -> Vec<(String, String)> {
    APPS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Reads shell:AppsFolder on a background thread (the shell wants an STA) and warms the icons, so the search and the Launchpad open
/// with every icon ready. New installs show up on the next call.
pub fn refresh_apps() {
    use std::sync::atomic::Ordering;
    if REFRESHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("DomGlass.Apps".into()).spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        if let Some(mut list) = read_apps_folder() {
            list.sort_by_key(|a| a.0.to_lowercase());
            list.dedup();
            *APPS.lock().unwrap_or_else(|p| p.into_inner()) = list.clone();
            for (_, id) in &list {
                let target = format!("{APPS_PREFIX}{id}");
                crate::icons::load(&target, crate::icons::SMALL);
                if is_app(id, "") {
                    crate::icons::load(&target, crate::icons::LARGE);
                }
            }
        }
        unsafe { CoUninitialize() };
        REFRESHING.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        REFRESHING.store(false, Ordering::Release);
    }
}

fn read_apps_folder() -> Option<Vec<(String, String)>> {
    unsafe {
        let folder: IShellItem = SHCreateItemFromParsingName(w!("shell:::{4234d49b-0245-4df3-b780-3893943456e1}"), None).ok()?;
        let en: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems).ok()?;
        let text = |it: &IShellItem, kind| -> Option<String> {
            let p: PWSTR = it.GetDisplayName(kind).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        };
        let mut out = Vec::new();
        loop {
            let mut item = [None];
            let mut fetched = 0u32;
            if en.Next(&mut item, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            if let Some(it) = item[0].take()
                && let (Some(name), Some(id)) = (text(&it, SIGDN_NORMALDISPLAY), text(&it, SIGDN_PARENTRELATIVEPARSING))
            {
                out.push((name, id));
            }
        }
        Some(out)
    }
}

const NOT_APP_EXT: [&str; 12] = [".msc", ".url", ".chm", ".pdf", ".txt", ".htm", ".html", ".hlp", ".rtf", ".doc", ".docx", ".md"];
const NOT_APP_WORDS: [&str; 14] = [
    "uninstall", "desinstal", "manual", "help", "ajuda", "readme", "leia-me", "documentation", "documentação", "release notes", "website", "site da web", "license", "licença",
];

/// The Launchpad shows real apps only: no manuals, uninstallers, web links or admin consoles (the search still finds them).
pub fn is_app(id: &str, name: &str) -> bool {
    let (id, name) = (id.to_lowercase(), name.to_lowercase());
    !(NOT_APP_EXT.iter().any(|e| id.ends_with(e)) || id.starts_with("http") || NOT_APP_WORDS.iter().any(|w| name.contains(w)))
}

/// Name starts with q > a word or the initials start with q > q anywhere; shorter names first (C#: AppIndex.Rank).
pub fn rank(items: &[(String, String)], q: &str) -> Vec<(String, String)> {
    let q = q.trim().to_lowercase();
    let score = |n: &str| -> i32 {
        let n = n.to_lowercase();
        if n.starts_with(&q) {
            return 0;
        }
        let words: Vec<&str> = n.split([' ', '-', '.', '_']).collect();
        if words.iter().any(|w| w.starts_with(&q)) {
            return 1;
        }
        let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
        if initials.starts_with(&q) {
            return 1;
        }
        if n.contains(&q) { 2 } else { -1 }
    };
    let mut v: Vec<(i32, &(String, String))> = items.iter().map(|a| (score(&a.0), a)).filter(|x| x.0 >= 0).collect();
    v.sort_by_key(|x| (x.0, x.1.0.chars().count())); // stable
    v.into_iter().map(|x| x.1.clone()).collect()
}

pub fn match_apps(q: &str) -> Vec<(String, String)> {
    rank(&apps(), q)
}

// ------------------------------------------------------------------ files

/// Files and folders from DomGlass's own index; the Windows Search fallback of the C# is not ported (see report).
// ponytail: until the index has loaded (the very first run, before the first scan ends) there are no file results; the C# asks the
// Windows Search index through ADODB meanwhile. Port with IDBInitialize/OLE DB if the first minute matters.
pub fn file_results(q: &str, max: usize) -> Vec<Item> {
    fileindex::query(q, max * 3)
        .into_iter()
        .filter(|(p, _)| Path::new(p).exists()) // anything deleted behind the watcher's back is dropped here
        .take(max)
        .map(|(p, dir)| {
            let parent = Path::new(&p).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            let name = Path::new(&p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.clone());
            Item { title: name, subtitle: format!("{}{}", if dir { "Pasta · " } else { "" }, parent), target: p, ..Default::default() }
        })
        .collect()
}

// ------------------------------------------------------------------ calculator

/// "12*3+4" -> "40", "7/2" -> "3,5". Accepts the comma as the decimal separator (C#: Calc.TryEval).
pub fn calc(q: &str) -> Option<String> {
    let q = q.trim();
    let chars: Vec<char> = q.chars().collect();
    let allowed = |c: char| c.is_ascii_digit() || c.is_whitespace() || "+-*/().,%".contains(c);
    if chars.len() < 3 || !chars.iter().all(|&c| allowed(c)) || !chars.iter().skip(1).any(|c| "+-*/%".contains(*c)) || !chars.iter().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let v = Eval { s: q.replace(',', ".").chars().filter(|c| !c.is_whitespace()).collect(), at: 0 }.run()?;
    if !v.is_finite() {
        return None;
    }
    let mut s = format!("{v:.10}");
    if s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if s == "-0" {
        s = "0".into();
    }
    Some(s.replace('.', ","))
}

/// `+ - * / %` with parentheses and unary signs; `%` is the remainder, as in the C# (DataTable.Compute).
struct Eval {
    s: Vec<char>,
    at: usize,
}

impl Eval {
    fn run(mut self) -> Option<f64> {
        let v = self.sum()?;
        (self.at == self.s.len()).then_some(v)
    }
    fn peek(&self) -> Option<char> {
        self.s.get(self.at).copied()
    }
    fn sum(&mut self) -> Option<f64> {
        let mut v = self.product()?;
        while let Some(c @ ('+' | '-')) = self.peek() {
            self.at += 1;
            let r = self.product()?;
            if c == '+' { v += r } else { v -= r }
        }
        Some(v)
    }
    fn product(&mut self) -> Option<f64> {
        let mut v = self.unary()?;
        while let Some(c @ ('*' | '/' | '%')) = self.peek() {
            self.at += 1;
            let r = self.unary()?;
            match c {
                '*' => v *= r,
                '/' => v /= r,
                _ => v %= r,
            }
        }
        Some(v)
    }
    fn unary(&mut self) -> Option<f64> {
        match self.peek()? {
            '-' => {
                self.at += 1;
                Some(-self.unary()?)
            }
            '+' => {
                self.at += 1;
                self.unary()
            }
            '(' => {
                self.at += 1;
                let v = self.sum()?;
                if self.peek()? != ')' {
                    return None;
                }
                self.at += 1;
                Some(v)
            }
            _ => {
                let from = self.at;
                while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
                    self.at += 1;
                }
                self.s[from..self.at].iter().collect::<String>().parse().ok()
            }
        }
    }
}

// ------------------------------------------------------------------ actions

/// What can be done with a result. The first one is what Enter and a click do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Open,
    Admin,
    Location,
    CopyPath,
    CopyValue,
}

const RUNNABLE: [&str; 6] = [".exe", ".bat", ".cmd", ".msi", ".lnk", ".ps1"];

/// `path`: the file, folder or desktop app's exe behind the result (None for Store apps and the calculator).
pub fn actions_for(r: &Item, path: Option<&str>) -> Vec<Act> {
    if r.is_header {
        return Vec::new();
    }
    if r.is_calc {
        return vec![Act::CopyValue];
    }
    let mut acts = vec![Act::Open];
    let Some(path) = path else { return acts };
    let app = r.target.to_lowercase().starts_with(&APPS_PREFIX.to_lowercase());
    let ext = Path::new(path).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default();
    if RUNNABLE.contains(&ext.as_str()) {
        acts.push(Act::Admin);
    }
    acts.push(Act::Location);
    if !app {
        acts.push(Act::CopyPath); // a file or folder: its path is worth copying
    }
    acts
}

pub const VK_RETURN: u16 = 0x0D;
pub const VK_E: u16 = 0x45;
pub const VK_C: u16 = 0x43;

/// Enter opens, Ctrl+Shift+Enter = admin, Ctrl+Enter or Ctrl+Shift+E = the file's location, Ctrl+Shift+C copies the path.
pub fn key_action(vk: u16, ctrl: bool, shift: bool) -> Option<Act> {
    match (vk, ctrl, shift) {
        (VK_RETURN, true, true) => Some(Act::Admin),
        (VK_RETURN, true, false) => Some(Act::Location),
        (VK_RETURN, false, _) => Some(Act::Open), // the first action of the result (the calculator copies)
        (VK_E, true, true) => Some(Act::Location),
        (VK_C, true, true) => Some(Act::CopyPath),
        _ => None,
    }
}

pub fn describe(a: Act) -> (&'static str, &'static str) {
    match a {
        Act::Open => ("Abrir", "\u{21B5}"),
        Act::Admin => ("Executar como administrador", "Ctrl Shift \u{21B5}"),
        Act::Location => ("Abrir local do arquivo", "Ctrl Shift E"),
        Act::CopyPath => ("Copiar caminho", "Ctrl Shift C"),
        Act::CopyValue => ("Copiar resultado", "\u{21B5}"),
    }
}

/// The file or folder is itself; a desktop app (`shell:AppsFolder\{KnownFolder}\...\app.exe`) is its resolved exe. Store apps: None.
pub fn exe_path(target: &str) -> Option<String> {
    if Path::new(target).exists() {
        return Some(target.to_string());
    }
    if !target.to_lowercase().starts_with(&APPS_PREFIX.to_lowercase()) {
        return None;
    }
    let id = &target[APPS_PREFIX.len()..];
    if Path::new(id).exists() {
        return Some(id.to_string());
    }
    let close = id.find('}')?;
    if !id.starts_with('{') {
        return None;
    }
    let guid = parse_guid(&id[1..close])?;
    let root = unsafe {
        let p = SHGetKnownFolderPath(&guid, Default::default(), None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s?
    };
    let full = format!("{}\\{}", root.trim_end_matches('\\'), id[close + 1..].trim_start_matches('\\'));
    Path::new(&full).exists().then_some(full)
}

fn parse_guid(s: &str) -> Option<GUID> {
    let h: String = s.chars().filter(|c| *c != '-').collect();
    if h.len() != 32 {
        return None;
    }
    let v = u128::from_str_radix(&h, 16).ok()?;
    Some(GUID::from_u128(v))
}

/// The pinned exe's friendly name (its file description), else the file name (C#: Launcher.DisplayName).
pub fn display_name(exe: &str) -> String {
    crate::icons::file_description(exe).filter(|d| !d.trim().is_empty()).unwrap_or_else(|| {
        Path::new(exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| exe.to_string())
    })
}

// ------------------------------------------------------------------ running

fn shell_execute(verb: &str, file: &str, params: Option<&str>) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let params = params.map(HSTRING::from);
    unsafe {
        ShellExecuteW(None, &HSTRING::from(verb), &HSTRING::from(file), params.as_ref().map_or(windows::core::PCWSTR::null(), |p| windows::core::PCWSTR(p.as_ptr())), None, SW_SHOWNORMAL);
    }
}

pub fn open(target: &str) {
    shell_execute("open", target, None);
}

pub fn run_admin(path: &str) {
    shell_execute("runas", path, None);
}

pub fn show_location(path: &str) {
    shell_execute("open", "explorer.exe", Some(&format!("/select,\"{path}\"")));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn it(target: &str) -> Item {
        Item { target: target.into(), ..Default::default() }
    }
    fn names(v: &[(String, String)]) -> Vec<&str> {
        v.iter().map(|a| a.1.as_str()).collect()
    }
    fn app(n: &str, id: &str) -> (String, String) {
        (n.into(), id.into())
    }

    #[test]
    fn ranks_prefix_then_word_then_initials_then_inside() {
        let items = [app("Microsoft Edge", "e"), app("Visual Studio Code", "v"), app("Code Helper", "h")];
        assert_eq!(names(&rank(&items, "code")), ["h", "v"]);
        assert_eq!(rank(&[app("Visual Studio Code", "v")], "vsc").len(), 1);
        assert_eq!(names(&rank(&[app("Notepad", "n"), app("Bloco de Notas", "b"), app("Anotações", "a")], "not")), ["n", "b", "a"]);
        assert!(rank(&items, "zzz").is_empty());
        assert_eq!(rank(&items, "  EDGE ").len(), 1);
    }

    #[test]
    fn launchpad_hides_manuals_and_web_links() {
        assert!(is_app(r"{1AC14E77}\Brave\brave.exe", "Brave"));
        assert!(!is_app("https://x.com/a", "Site"));
        assert!(!is_app(r"C:\a\leia.TXT", "Leia"));
        assert!(!is_app("x", "Brave Uninstall"));
        assert!(!is_app("x.msc", "Services"));
    }

    #[test]
    fn calculator_matches_the_csharp_cases() {
        assert_eq!(calc("12*3+4").as_deref(), Some("40"));
        assert_eq!(calc("7/2").as_deref(), Some("3,5"));
        assert_eq!(calc("1,5 * 2").as_deref(), Some("3"));
        assert_eq!(calc("2026"), None);
        assert_eq!(calc("abc"), None);
        assert_eq!(calc("-5"), None, "no operator after the first character");
        assert_eq!(calc("(2+3)*4").as_deref(), Some("20"));
        assert_eq!(calc("10%4").as_deref(), Some("2"));
        assert_eq!(calc("2+-3").as_deref(), Some("-1"));
        assert_eq!(calc("1/3").as_deref(), Some("0,3333333333"));
        assert_eq!(calc("1/0"), None);
        assert_eq!(calc("(1+2"), None);
        assert_eq!(calc("1++"), None);
    }

    #[test]
    fn actions_per_kind_of_result() {
        let l = |a: Vec<Act>| a;
        let app = it(r"shell:AppsFolder\{6D809377-6AF0-444B-8957-A3773F02200E}\Brave\brave.exe");
        let store = it(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        let calc_r = Item { target: "42".into(), is_calc: true, ..Default::default() };
        let doc = it(r"D:\notas.txt");
        let exe = it(r"D:\setup.EXE");
        assert_eq!(l(actions_for(&app, Some(r"C:\Program Files\Brave\brave.exe"))), [Act::Open, Act::Admin, Act::Location]);
        assert_eq!(actions_for(&store, None), [Act::Open]);
        assert_eq!(actions_for(&calc_r, None), [Act::CopyValue]);
        assert_eq!(actions_for(&doc, Some(&doc.target)), [Act::Open, Act::Location, Act::CopyPath]);
        assert_eq!(actions_for(&exe, Some(&exe.target)), [Act::Open, Act::Admin, Act::Location, Act::CopyPath]);
        assert!(actions_for(&Item::header("x"), None).is_empty());
    }

    #[test]
    fn keys_reach_their_actions() {
        assert_eq!(key_action(VK_RETURN, false, false), Some(Act::Open));
        assert_eq!(key_action(VK_RETURN, true, true), Some(Act::Admin));
        assert_eq!(key_action(VK_RETURN, true, false), Some(Act::Location));
        assert_eq!(key_action(VK_E, true, true), Some(Act::Location));
        assert_eq!(key_action(VK_C, true, true), Some(Act::CopyPath));
        assert_eq!(key_action(VK_C, true, false), None, "Ctrl+C stays with the text box");
        assert_eq!(key_action(VK_E, false, false), None);
    }

    #[test]
    fn known_folder_apps_resolve_to_their_exe() {
        // {F38BF404-1D43-42F2-9305-67DE0B28FC23} is the Windows folder
        let t = r"shell:AppsFolder\{F38BF404-1D43-42F2-9305-67DE0B28FC23}\explorer.exe";
        let p = exe_path(t).unwrap_or_default();
        assert!(p.to_lowercase().ends_with(r"\windows\explorer.exe"), "{p}");
        assert_eq!(exe_path(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), None);
        assert_eq!(exe_path(r"C:\nao\existe.txt"), None);
    }
}
