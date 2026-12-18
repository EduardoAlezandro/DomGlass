//! Windows notifications (C#: Notifications.cs): the same toasts as the Action Center, read through UserNotificationListener, and the
//! panel on the right under the bar with the big clock, dismiss and clear all. A worker reads the list (every 5 s, every 2 s while the
//! panel is open) and leaves it in `ITEMS`; the bar's badge and the panel read that.
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use windows::ApplicationModel::AppInfo;
use windows::Foundation::Size;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat};
use windows::Storage::Streams::{Buffer, DataReader};
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime};

use crate::lucide::Icon;
use crate::panel::Content;
use crate::draw::{Fonts, Img, R, T, Ui, white};

#[derive(Clone, PartialEq)]
pub struct Item {
    pub id: u32,
    pub app: String,
    pub title: String,
    pub body: String,
    /// Local time of the toast: (year, month, day, hour, minute) and seconds since 1601 in local time.
    pub at: (u16, u16, u16, u16, u16),
    pub secs: i64,
    /// 32x32 BGRA, premultiplied.
    pub logo: Option<Img>,
}

pub static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
/// Bumped when the set of notifications changed.
pub static GEN: AtomicU64 = AtomicU64::new(0);
static OPEN: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);

pub fn count() -> usize {
    ITEMS.lock().map(|i| i.len()).unwrap_or(0)
}

fn items() -> Vec<Item> {
    ITEMS.lock().map(|i| i.clone()).unwrap_or_default()
}

// ---------- reading ----------

fn listener() -> Option<UserNotificationListener> {
    let l = UserNotificationListener::Current().ok()?;
    if l.GetAccessStatus().ok()? != UserNotificationListenerAccessStatus::Allowed && l.RequestAccessAsync().ok()?.join().ok()? != UserNotificationListenerAccessStatus::Allowed {
        return None;
    }
    Some(l)
}

fn local_secs(universal_100ns: i64) -> Option<((u16, u16, u16, u16, u16), i64)> {
    // universal time -> local, through the FILETIME API (no time zone tables here)
    let ft = FILETIME { dwLowDateTime: universal_100ns as u32, dwHighDateTime: (universal_100ns >> 32) as u32 };
    let mut local = FILETIME::default();
    unsafe {
        windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime(&ft, &mut local).ok()?;
        let mut st = Default::default();
        FileTimeToSystemTime(&local, &mut st).ok()?;
        let secs = ((local.dwHighDateTime as i64) << 32 | local.dwLowDateTime as i64) / 10_000_000;
        Some(((st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute), secs))
    }
}

fn now_local() -> ((u16, u16, u16), i64) {
    unsafe {
        let st = GetLocalTime();
        let mut ft = FILETIME::default();
        let _ = SystemTimeToFileTime(&st, &mut ft);
        (((st.wYear), st.wMonth, st.wDay), ((ft.dwHighDateTime as i64) << 32 | ft.dwLowDateTime as i64) / 10_000_000)
    }
}

fn logo_of(n: &UserNotification) -> Option<Img> {
    let info: AppInfo = n.AppInfo().ok()?;
    let stream = info.DisplayInfo().ok()?.GetLogo(Size { Width: 32.0, Height: 32.0 }).ok()?.OpenReadAsync().ok()?.join().ok()?;
    let decoder = BitmapDecoder::CreateAsync(&stream).ok()?.join().ok()?;
    let bmp = decoder.GetSoftwareBitmapConvertedAsync(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Premultiplied).ok()?.join().ok()?;
    let (w, h) = (bmp.PixelWidth().ok()? as u32, bmp.PixelHeight().ok()? as u32);
    if w == 0 || h == 0 || w > 256 || h > 256 {
        return None;
    }
    let buf = Buffer::Create(w * h * 4).ok()?;
    buf.SetLength(w * h * 4).ok()?;
    bmp.CopyToBuffer(&buf).ok()?;
    let mut raw = vec![0u8; (w * h * 4) as usize];
    DataReader::FromBuffer(&buf).ok()?.ReadBytes(&mut raw).ok()?;
    Some(Img { w, h, px: raw })
}

fn read(logos: &mut HashMap<String, Option<Img>>) -> Vec<Item> {
    let Some(l) = listener() else { return Vec::new() };
    let Some(list) = l.GetNotificationsAsync(NotificationKinds::Toast).ok().and_then(|a| a.join().ok()) else { return Vec::new() };
    let mut out: Vec<Item> = Vec::new();
    for n in list {
        let Ok(id) = n.Id() else { continue };
        let lines: Vec<String> = (|| {
            let b = n.Notification().ok()?.Visual().ok()?.GetBinding(&KnownNotificationBindings::ToastGeneric().ok()?).ok()?;
            Some(b.GetTextElements().ok()?.into_iter().filter_map(|t| t.Text().ok()).map(|t| t.to_string()).filter(|t| !t.trim().is_empty()).collect())
        })()
        .unwrap_or_default();
        let app = n.AppInfo().ok().and_then(|a| a.DisplayInfo().ok()).and_then(|d| d.DisplayName().ok()).map(|s| s.to_string()).unwrap_or_else(|| "Notificação".into());
        let (at, secs) = n.CreationTime().ok().and_then(|t| local_secs(t.UniversalTime)).unwrap_or(((0, 0, 0, 0, 0), 0));
        // logos only while the panel is open, once per app
        let logo = if OPEN.load(Ordering::SeqCst) || logos.contains_key(&app) { logos.entry(app.clone()).or_insert_with(|| logo_of(&n)).clone() } else { None };
        out.push(Item { id, app, title: lines.first().cloned().unwrap_or_default(), body: lines.iter().skip(1).cloned().collect::<Vec<_>>().join("\n"), at, secs, logo });
    }
    out.sort_by(|a, b| b.secs.cmp(&a.secs));
    out
}

fn refresh(logos: &mut HashMap<String, Option<Img>>) {
    let now = read(logos);
    if let Ok(mut cur) = ITEMS.lock() {
        let same_ids = cur.iter().map(|i| i.id).eq(now.iter().map(|i| i.id));
        let same_logos = cur.iter().zip(now.iter()).all(|(a, b)| a.logo.is_some() == b.logo.is_some());
        if !(same_ids && same_logos) {
            *cur = now;
            GEN.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// The worker that keeps `ITEMS` fresh.
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut logos = HashMap::new();
        loop {
            refresh(&mut logos);
            std::thread::sleep(Duration::from_secs(if OPEN.load(Ordering::SeqCst) { 2 } else { 5 }));
        }
    });
}

pub fn remove(id: u32) {
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        if let Some(l) = listener() {
            let _ = l.RemoveNotification(id);
        }
        if let Ok(mut cur) = ITEMS.lock() {
            cur.retain(|i| i.id != id);
            GEN.fetch_add(1, Ordering::SeqCst);
        }
    });
}

/// ClearNotifications() is a no-op for an unpackaged app; removing each one by id works (C#: Notifications.Clear).
pub fn clear() {
    let ids: Vec<u32> = items().iter().map(|i| i.id).collect();
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        if let Some(l) = listener() {
            for id in ids {
                let _ = l.RemoveNotification(id);
            }
        }
        if let Ok(mut cur) = ITEMS.lock() {
            cur.clear();
            GEN.fetch_add(1, Ordering::SeqCst);
        }
    });
}

// ---------- text ----------

const DAYS: [&str; 7] = ["domingo", "segunda-feira", "terça-feira", "quarta-feira", "quinta-feira", "sexta-feira", "sábado"];
const MONTHS: [&str; 12] = ["janeiro", "fevereiro", "março", "abril", "maio", "junho", "julho", "agosto", "setembro", "outubro", "novembro", "dezembro"];

/// "Sexta-feira, 18 de dezembro" (C#: dddd, d 'de' MMMM in pt-BR, first letter up).
pub fn date_text(weekday: u16, day: u16, month: u16) -> String {
    let d = format!("{}, {day} de {}", DAYS[weekday as usize % 7], MONTHS[(month as usize).clamp(1, 12) - 1]);
    let mut c = d.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// "agora", "5 min", "14:03" (today) or "17/12 14:03" (C#: NotificationCenter.When).
pub fn when(ago_secs: i64, at: (u16, u16, u16, u16, u16), today: (u16, u16, u16)) -> String {
    let (_, mo, d, h, mi) = at;
    if ago_secs < 60 {
        "agora".into()
    } else if ago_secs < 3600 {
        format!("{} min", ago_secs / 60)
    } else if (at.0, mo, d) == today {
        format!("{h:02}:{mi:02}")
    } else {
        format!("{d:02}/{mo:02} {h:02}:{mi:02}")
    }
}

// ---------- the panel ----------

const W: f32 = 380.0;
const PAD: f32 = 10.0;
const CARD_PAD: (f32, f32, f32, f32) = (12.0, 10.0, 10.0, 12.0); // left, top, right, bottom
const CARD_GAP: f32 = 8.0;
const BODY_MAX: f32 = 58.0;
const HEAD_H: f32 = 34.0;
const CLOCK_H: f32 = 56.0;
const DATE_H: f32 = 20.0;

/// Height of one card: padding, the app row, the title and the body (wrapped, at most 58 DIP).
pub fn card_height(has_title: bool, body_h: f32) -> f32 {
    let mut h = CARD_PAD.1 + 22.0 + 6.0 + CARD_PAD.3;
    if has_title {
        h += 18.0;
    }
    if body_h > 0.0 {
        h += 2.0 + body_h.min(BODY_MAX);
    }
    h
}

// ponytail: no slide-out of the cards when one is dismissed or all are cleared (C#: 180 ms per card); they just go.
pub struct NotificationCenter {
    heights: Vec<f32>,
    max_list: f32,
    scroll: f32,
    seen: u64,
    cache: Vec<Item>,
}

impl NotificationCenter {
    pub fn new() -> NotificationCenter {
        NotificationCenter { heights: Vec::new(), max_list: 600.0, scroll: 0.0, seen: u64::MAX, cache: Vec::new() }
    }

    fn reload(&mut self, fonts: &Fonts) {
        self.cache = items();
        self.seen = GEN.load(Ordering::SeqCst);
        let body = T::ui(13.0).wrapped();
        self.heights = self
            .cache
            .iter()
            .map(|i| {
                let bh = if i.body.is_empty() { 0.0 } else { fonts.measure(&i.body, &body, W - 2.0 * PAD - CARD_PAD.0 - CARD_PAD.2).1 };
                card_height(!i.title.is_empty(), bh)
            })
            .collect();
        let total = self.total_cards();
        self.scroll = self.scroll.clamp(0.0, (total - self.list_h()).max(0.0));
    }

    fn total_cards(&self) -> f32 {
        self.heights.iter().map(|h| h + CARD_GAP).sum()
    }

    fn list_h(&self) -> f32 {
        if self.cache.is_empty() { 76.0 } else { self.total_cards().min(self.max_list) }
    }
}

impl Content for NotificationCenter {
    fn radius(&self) -> f32 {
        8.0
    }

    fn size(&self) -> (f32, f32) {
        (W, PAD + 6.0 + CLOCK_H + DATE_H + 16.0 + HEAD_H + self.list_h() + PAD)
    }

    fn open(&mut self, work_h: f32, fonts: &Fonts) {
        // C#: scroll.MaxHeight = work height - 120
        self.max_list = (work_h - 120.0).max(120.0);
        self.scroll = 0.0;
        OPEN.store(true, Ordering::SeqCst);
        self.reload(fonts);
    }

    fn close(&mut self) {
        OPEN.store(false, Ordering::SeqCst);
    }

    fn tick(&mut self, fonts: &Fonts) -> bool {
        if GEN.load(Ordering::SeqCst) != self.seen {
            self.reload(fonts);
        }
        true // the clock
    }

    fn frame(&mut self, ui: &Ui) {
        if GEN.load(Ordering::SeqCst) != self.seen {
            self.reload(ui.fonts);
        }
        let now = unsafe { GetLocalTime() };
        let x0 = PAD;
        let cw = W - 2.0 * PAD;
        let mut y = PAD + 6.0;
        ui.text(&format!("{:02}:{:02}", now.wHour, now.wMinute), R::new(x0, y, cw, CLOCK_H), T::ui(46.0).light().center());
        y += CLOCK_H;
        ui.text(&date_text(now.wDayOfWeek, now.wDay, now.wMonth), R::new(x0, y, cw, DATE_H), T::ui(14.0).alpha(0.8).center());
        y += DATE_H + 16.0;

        // header: "Notificações" and "Limpar tudo" (only with something to clear)
        ui.text("Notificações", R::new(x0 + 6.0, y, 200.0, HEAD_H - 6.0), T::ui(15.0).bold());
        if !self.cache.is_empty() {
            let btn = R::new(W - PAD - 2.0 - 82.0, y + 2.0, 82.0, 26.0);
            if ui.hover(btn) {
                ui.fill(btn, 8.0, white(0x26 as f32 / 255.0));
            }
            ui.text("Limpar tudo", btn, T::ui(12.0).center());
            if ui.click(btn) {
                clear();
                self.cache.clear();
                self.heights.clear();
            }
        }
        y += HEAD_H;

        if self.cache.is_empty() {
            ui.text("Nenhuma notificação", R::new(x0, y, cw, 76.0), T::ui(13.0).alpha(0.55).center());
            return;
        }

        // the list, scrolled and clipped
        let view = R::new(x0, y, cw, self.list_h());
        if ui.wheel != 0.0 && ui.hover(view) {
            // ponytail: a step per notch (C# eased it with SmoothScroll); ease it per frame if it ever feels abrupt
            self.scroll = (self.scroll - ui.wheel * 60.0).clamp(0.0, (self.total_cards() - view.h()).max(0.0));
        }
        ui.clip(view);
        let mut top = y - self.scroll;
        let mut gone = None;
        for (i, item) in self.cache.iter().enumerate() {
            let h = self.heights[i];
            let card = R::new(x0, top, cw, h);
            top += h + CARD_GAP;
            if card.b < view.t || card.t > view.b {
                continue;
            }
            let hover = ui.hover(card) && ui.hover(view);
            let k = ui.ease(card, 0, if hover { 1.0 } else { 0.0 });
            ui.fill(card, 14.0, white((0x12 as f32 + (0x20 - 0x12) as f32 * k) / 255.0));
            ui.stroke(card.inset(0.5), 14.0, white(0x1C as f32 / 255.0));
            let ix = card.l + CARD_PAD.0;
            let row_y = card.t + CARD_PAD.1;
            let logo = R::new(ix, row_y + 1.0, 20.0, 20.0);
            if let Some(img) = &item.logo {
                ui.bitmap(logo, img);
            } else {
                // no logo from the app (unpackaged ones have none): a quiet tile, not a hole
                ui.fill(logo, 5.0, white(0x24 as f32 / 255.0));
                ui.icon(Icon::Bell, logo, T::icon(12.0).alpha(0.75));
            }
            let close = R::new(card.r - CARD_PAD.2 - 22.0, row_y, 22.0, 22.0);
            let time = when(now_local().1 - item.secs, item.at, (now.wYear, now.wMonth, now.wDay));
            let tw = ui.fonts.measure(&time, &T::ui(11.0), 200.0).0.ceil() + 6.0;
            let time_r = R::new(close.l - tw - 4.0, row_y, tw, 22.0);
            ui.text(&item.app, R::new(logo.r + 8.0, row_y, (time_r.l - logo.r - 12.0).max(10.0), 22.0), T::ui(12.0).alpha(0.7));
            ui.text(&time, time_r, T::ui(11.0).alpha(0.55).right());
            if hover {
                if ui.hover(close) {
                    ui.fill(close, 8.0, white(0x26 as f32 / 255.0));
                }
                ui.icon(Icon::X, close, T::icon(10.0));
                if ui.click(close) {
                    gone = Some(item.id);
                }
            }
            let mut ty = row_y + 22.0 + 6.0;
            let inner_w = card.w() - CARD_PAD.0 - CARD_PAD.2;
            if !item.title.is_empty() {
                ui.text(&item.title, R::new(ix, ty, inner_w, 18.0), T::ui(13.0).bold());
                ty += 18.0;
            }
            if !item.body.is_empty() {
                ui.text(&item.body, R::new(ix, ty + 2.0, inner_w, BODY_MAX.min(h)), T::ui(13.0).alpha(0.85).wrapped());
            }
        }
        ui.unclip();
        if let Some(id) = gone {
            remove(id);
            self.cache.retain(|i| i.id != id);
            self.heights = Vec::new();
            self.seen = u64::MAX; // measured again on the next frame
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_is_capitalised_with_the_month_name() {
        assert_eq!(date_text(5, 18, 12), "Sexta-feira, 18 de dezembro");
        assert_eq!(date_text(0, 1, 1), "Domingo, 1 de janeiro");
    }

    #[test]
    fn when_follows_the_panel_rules() {
        let today = (2026, 12, 18);
        assert_eq!(when(30, (2026, 12, 18, 9, 5), today), "agora");
        assert_eq!(when(5 * 60 + 10, (2026, 12, 18, 9, 5), today), "5 min");
        assert_eq!(when(3 * 3600, (2026, 12, 18, 9, 5), today), "09:05");
        assert_eq!(when(30 * 3600, (2026, 12, 17, 14, 3), today), "17/12 14:03");
    }

    #[test]
    fn a_card_grows_with_title_and_body_but_the_body_stops_at_58() {
        let bare = card_height(false, 0.0);
        assert_eq!(card_height(true, 0.0), bare + 18.0);
        assert_eq!(card_height(true, 100.0), bare + 18.0 + 2.0 + BODY_MAX);
        assert!(card_height(true, 20.0) < card_height(true, 40.0));
    }
}
