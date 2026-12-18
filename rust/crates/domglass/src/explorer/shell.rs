//! Where the file manager meets the Windows shell: the shell's own context menu ("Mais opções do Windows", with "Abrir com",
//! "Enviar para", the apps' entries and "Propriedades"), drag and drop in both directions (out to any app through `SHDoDragDrop`,
//! in from any app through an `IDropTarget`), and being the default for opening folders (the registry, per user, no admin).

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, POINTL, WPARAM};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_EXPLORE, CMF_NORMAL, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, DragQueryFileW, HDROP, IContextMenu, IContextMenu3, IShellFolder, ILFree, SHBindToParent,
    SHCreateDataObject, SHDoDragDrop, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx};
use windows::core::{HSTRING, Interface, PCSTR, PCWSTR, implement};

// ------------------------------------------------------------------ items as the shell sees them

/// Absolute PIDLs for `paths`, freed on drop.
struct Pidls(Vec<*mut ITEMIDLIST>);

impl Pidls {
    fn of(paths: &[String]) -> Option<Pidls> {
        let mut v = Pidls(Vec::new());
        for p in paths {
            let mut pidl = std::ptr::null_mut();
            unsafe { SHParseDisplayName(&HSTRING::from(p.as_str()), None, &mut pidl, 0, None) }.ok()?;
            v.0.push(pidl);
        }
        (!v.0.is_empty()).then_some(v)
    }
}

impl Drop for Pidls {
    fn drop(&mut self) {
        for &p in &self.0 {
            unsafe { ILFree(Some(p)) };
        }
    }
}

/// The parent folder of the items (they share one: a selection in one folder) and each item's PIDL relative to it (pointing
/// into the absolute PIDLs, so `p` must outlive them).
fn parent_and_children(p: &Pidls) -> Option<(IShellFolder, Vec<*const ITEMIDLIST>)> {
    let mut parent: Option<IShellFolder> = None;
    let mut children = Vec::new();
    for &abs in &p.0 {
        let mut last = std::ptr::null_mut();
        let f: IShellFolder = unsafe { SHBindToParent(abs, Some(&mut last)) }.ok()?;
        parent.get_or_insert(f);
        children.push(last as *const ITEMIDLIST);
    }
    Some((parent?, children))
}

// ------------------------------------------------------------------ the shell's context menu

thread_local! {
    /// The menu being shown: owner-drawn submenus ("Abrir com", "Enviar para") fill and draw themselves through it.
    static OPEN_MENU: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

/// For the window's procedure while the shell menu is up: hands it the menu messages it needs. Some(result) = it took it.
pub fn menu_msg(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    use windows::Win32::UI::WindowsAndMessaging::{WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR};
    if !matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    OPEN_MENU.with_borrow(|m| {
        let cm = m.as_ref()?;
        let mut r = LRESULT(0);
        unsafe { cm.HandleMenuMsg2(msg, wp, lp, Some(&mut r)) }.ok()?;
        Some(r)
    })
}

/// Shows the shell's own menu for `paths` at `at` (screen px) and runs what is picked.
pub fn context_menu(hwnd: HWND, paths: &[String], at: (i32, i32)) {
    let Some(pidls) = Pidls::of(paths) else { return };
    let Some((parent, children)) = parent_and_children(&pidls) else { return };
    unsafe {
        let Ok(cm) = parent.GetUIObjectOf::<IContextMenu>(hwnd, &children, None) else { return };
        let Ok(menu) = CreatePopupMenu() else { return };
        const FIRST: u32 = 1;
        if cm.QueryContextMenu(menu, 0, FIRST, 0x7FFF, CMF_NORMAL | CMF_EXPLORE).is_err() {
            let _ = DestroyMenu(menu);
            return;
        }
        OPEN_MENU.with_borrow_mut(|m| *m = cm.cast::<IContextMenu3>().ok());
        let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, at.0, at.1, hwnd, None).0 as u32;
        OPEN_MENU.with_borrow_mut(|m| *m = None);
        if cmd >= FIRST {
            // the verb by its offset (MAKEINTRESOURCE), Unicode, and where the menu was
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: 0x4000 | 0x2000_0000, // CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE
                hwnd,
                lpVerb: PCSTR((cmd - FIRST) as usize as *const u8),
                lpVerbW: PCWSTR((cmd - FIRST) as usize as *const u16),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: POINT { x: at.0, y: at.1 },
                ..Default::default()
            };
            if let Err(e) = cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO) {
                log::info!("explorer: shell verb {}: {e}", cmd - FIRST);
            }
        }
        let _ = DestroyMenu(menu);
    }
}

/// The Windows Explorer itself on `path` (it reads the folder from its command line: no detour through the "open" verb, which may
/// be ours).
pub fn open_in_windows_explorer(path: &str) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/e,\"{path}\"")).spawn();
}

// ------------------------------------------------------------------ drag out

/// Drags `paths` out of `hwnd` (to any app, or back into a pane of ours). Blocks in the shell's drag loop until the drop.
pub fn start_drag(hwnd: HWND, paths: &[String]) -> DROPEFFECT {
    let Some(pidls) = Pidls::of(paths) else { return DROPEFFECT_NONE };
    let Some((parent, children)) = parent_and_children(&pidls) else { return DROPEFFECT_NONE };
    unsafe {
        let data: IDataObject = match parent.GetUIObjectOf(hwnd, &children, None) {
            Ok(d) => d,
            Err(_) => match SHCreateDataObject(None, Some(&children), None) {
                Ok(d) => d,
                Err(_) => return DROPEFFECT_NONE,
            },
        };
        SHDoDragDrop(Some(hwnd), &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK).unwrap_or(DROPEFFECT_NONE)
    }
}

// ------------------------------------------------------------------ drop in

/// What the explorer answers while something is dragged over it: the effect at a screen point with these keys.
pub type Over = fn(HWND, &[String], POINT, MODIFIERKEYS_FLAGS) -> DROPEFFECT;
/// The drop itself: the files, where, with which effect.
pub type Dropped = fn(HWND, Vec<String>, POINT, DROPEFFECT);
/// The drag left without a drop.
pub type Left = fn(HWND);

#[implement(IDropTarget)]
struct Target {
    hwnd: HWND,
    files: RefCell<Vec<String>>,
    over: Over,
    dropped: Dropped,
    left: Left,
}

fn files_of(data: Option<&IDataObject>) -> Vec<String> {
    let Some(data) = data else { return Vec::new() };
    let fmt = FORMATETC { cfFormat: 15, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }; // CF_HDROP
    unsafe {
        let Ok(mut m) = data.GetData(&fmt) else { return Vec::new() };
        let d = HDROP(m.u.hGlobal.0);
        let out = (0..DragQueryFileW(d, u32::MAX, None))
            .map(|i| {
                let n = DragQueryFileW(d, i, None) as usize;
                let mut b = vec![0u16; n + 1];
                DragQueryFileW(d, i, Some(&mut b));
                String::from_utf16_lossy(&b[..n])
            })
            .collect();
        ReleaseStgMedium(&mut m);
        out
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: windows_core::Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        *self.files.borrow_mut() = files_of(data.as_ref());
        self.DragOver(keys, pt, effect)
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let files = self.files.borrow();
        let e = if files.is_empty() { DROPEFFECT_NONE } else { (self.over)(self.hwnd, &files, POINT { x: pt.x, y: pt.y }, keys) };
        if !effect.is_null() {
            // what the source allows, narrowed to ours
            unsafe { *effect = if (*effect).0 & e.0 != 0 { e } else { DROPEFFECT_NONE } };
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows_core::Result<()> {
        self.files.borrow_mut().clear();
        (self.left)(self.hwnd);
        Ok(())
    }

    fn Drop(&self, data: windows_core::Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        let files = files_of(data.as_ref());
        let p = POINT { x: pt.x, y: pt.y };
        let e = if files.is_empty() { DROPEFFECT_NONE } else { (self.over)(self.hwnd, &files, p, keys) };
        let allowed = if effect.is_null() { e } else { unsafe { DROPEFFECT((*effect).0 & e.0) } };
        if !effect.is_null() {
            // a move is done by our own job (an optimized move): telling the source MOVE would let it delete the originals
            // while that job is still queued or copying, and a failed copy would then leave nothing
            unsafe { *effect = if allowed.0 & 2 != 0 { DROPEFFECT_NONE } else { allowed } };
        }
        (self.left)(self.hwnd);
        if allowed != DROPEFFECT_NONE {
            (self.dropped)(self.hwnd, files, p, allowed);
        }
        self.files.borrow_mut().clear();
        Ok(())
    }
}

/// Makes `hwnd` take drops (OLE must be up on this thread: done here, once).
pub fn register_drop(hwnd: HWND, over: Over, dropped: Dropped, left: Left) {
    unsafe {
        let _ = OleInitialize(None);
        let t: IDropTarget = Target { hwnd, files: RefCell::new(Vec::new()), over, dropped, left }.into();
        if let Err(e) = RegisterDragDrop(hwnd, &t) {
            log::warn!("explorer: no drop target: {e}");
        }
    }
}

pub fn revoke_drop(hwnd: HWND) {
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}

/// The effect of dropping `files` into folder `dest` with these keys, as the Windows Explorer decides: Ctrl copies, Shift moves,
/// otherwise the same volume moves and another one copies. Nothing when it would go nowhere (into its own folder, or into itself).
pub fn effect_for(files: &[String], dest: &str, ctrl: bool, shift: bool) -> DROPEFFECT {
    if files.is_empty() || files.iter().any(|f| super::ops::into_itself(f, dest)) {
        return DROPEFFECT_NONE;
    }
    let moving = if ctrl {
        false
    } else if shift {
        true
    } else {
        files.iter().all(|f| super::ops::same_volume(f, dest))
    };
    if moving && files.iter().all(|f| super::parent_of(f).is_some_and(|p| p.eq_ignore_ascii_case(dest))) {
        return DROPEFFECT_NONE; // a move into the folder it is already in
    }
    if moving { DROPEFFECT_MOVE } else { DROPEFFECT_COPY }
}

// ------------------------------------------------------------------ the default for folders

/// The classes a folder opens through: double-clicking one on the desktop, "Abrir pasta" in an app's download bar, `start .` in a
/// terminal. Per user (HKCU), so no admin and nothing for other accounts; `DelegateExecute` empty makes Windows run our command
/// instead of its built-in handler.
const CLASSES: [&str; 2] = ["Directory", "Drive"];

fn key_path(class: &str) -> String {
    format!("Software\\Classes\\{class}\\shell\\open\\command")
}

/// The command written for `exe`.
pub fn open_command(exe: &str) -> String {
    format!("\"{exe}\" --open-folder \"%1\"")
}

fn set_value(key: HKEY, name: Option<&str>, value: &str) -> bool {
    let w: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2) };
    let name = name.map(HSTRING::from);
    unsafe { RegSetValueExW(key, name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())), None, REG_SZ, Some(bytes)) }.is_ok()
}

/// Folders open in DomGlass (on) or in the Windows Explorer again (off). True when every key was written or removed. An open
/// verb of the user's own (one that is not ours) is never overwritten nor deleted.
pub fn set_default(on: bool) -> bool {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    if on && exe.is_empty() {
        return false; // a command with no program would break every folder opening
    }
    let mut ok = true;
    for class in CLASSES {
        let current = command_of(class);
        let ours = current.as_deref().is_some_and(|c| c.contains("--open-folder"));
        if on {
            if current.is_some() && !ours {
                log::warn!("explorer: {class} already opens with {current:?}: left alone");
                ok = false;
                continue;
            }
            let mut key = HKEY::default();
            let r = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(key_path(class)), None, None, REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None) };
            if r.is_err() {
                ok = false;
                continue;
            }
            ok &= set_value(key, None, &open_command(&exe)) && set_value(key, Some("DelegateExecute"), "");
            unsafe {
                let _ = RegCloseKey(key);
            }
        } else if ours {
            // only the open verb we wrote under the user's classes (the machine's own stays untouched)
            let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(format!("Software\\Classes\\{class}\\shell\\open"))) };
            ok &= r.is_ok() || r.0 == 2; // ERROR_FILE_NOT_FOUND: already gone
        }
    }
    ok
}

/// The user's own open command for `class` (HKCU), if there is one.
fn command_of(class: &str) -> Option<String> {
    use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key_path(class)), None, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)) };
    r.is_ok().then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
}

/// Do folders open in DomGlass now?
pub fn is_default() -> bool {
    command_of("Directory").is_some_and(|c| c.contains("--open-folder"))
}

/// `--open-folder` gets the path as Windows fills `%1`: maybe quoted, or a bare drive "C:".
pub fn folder_arg(raw: &str) -> String {
    let s = raw.trim().trim_matches('"');
    if s.len() == 2 && s.ends_with(':') { format!("{s}\\") } else { s.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_follow_the_explorer_rules() {
        let f = vec![r"C:\a\x.txt".to_string()];
        assert_eq!(effect_for(&f, r"C:\b", false, false), DROPEFFECT_MOVE, "same volume moves");
        assert_eq!(effect_for(&f, r"D:\b", false, false), DROPEFFECT_COPY, "another volume copies");
        assert_eq!(effect_for(&f, r"C:\b", true, false), DROPEFFECT_COPY, "Ctrl copies");
        assert_eq!(effect_for(&f, r"D:\b", false, true), DROPEFFECT_MOVE, "Shift moves");
        assert_eq!(effect_for(&f, r"C:\a", false, false), DROPEFFECT_NONE, "into its own folder: nothing");
        assert_eq!(effect_for(&f, r"C:\a", true, false), DROPEFFECT_COPY, "but a copy there makes a (2)");
        assert_eq!(effect_for(&[r"C:\a".to_string()], r"C:\a\b", true, false), DROPEFFECT_NONE, "never into itself");
        assert_eq!(effect_for(&[], r"C:\a", false, false), DROPEFFECT_NONE);
    }

    #[test]
    fn the_registry_command_and_the_argument() {
        assert_eq!(open_command(r"C:\x\domglass.exe"), r#""C:\x\domglass.exe" --open-folder "%1""#);
        assert_eq!(folder_arg("\"C:\\Users\\Edu\""), r"C:\Users\Edu");
        assert_eq!(folder_arg("D:"), r"D:\");
        assert_eq!(folder_arg(r"C:\a b\c"), r"C:\a b\c");
    }
}
