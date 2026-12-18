//! The control center (C#: ControlCenter.cs): network, Bluetooth, sound, brightness, quick toggles, now playing, system load and
//! power, one glass sheet under the bar. Built as an immediate-mode layout (see `ui`): `Layout` gives every row its place and the
//! same numbers size the window.
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use windows::Devices::Radios::RadioKind;
use windows::core::Result;

use crate::media::{self, Cmd};
use crate::panel::Content;
use crate::lucide::Icon;
use crate::sys;
use crate::draw::{ACCENT, Fonts, METER_TICKS, R, T, Ui, dots_lit, meter_pick, white};

const W: f32 = 430.0;
const PAD_X: f32 = 18.0;
const PAD_TOP: f32 = 14.0;
const PAD_BOTTOM: f32 = 12.0;
const HEADER_H: f32 = 32.0;
const PAIR_H: f32 = 40.0;
const SLIDER_H: f32 = 48.0;
const TOGGLES_H: f32 = 76.0;
const MEDIA_H: f32 = 40.0;
const STATS_H: f32 = 62.0;
const FOOTER_H: f32 = 32.0;
/// A divider with its 12 DIP above and below.
const LINE_H: f32 = 25.0;

/// Where each row starts (top, DIP) and the total height. The brightness row exists only when a monitor answers DDC/CI, the media
/// row only when something is playing.
#[derive(Debug, PartialEq, Clone)]
pub struct Layout {
    pub header: f32,
    pub pair: f32,
    pub sound: f32,
    pub bright: Option<f32>,
    pub toggles: f32,
    pub media: Option<f32>,
    pub stats: f32,
    pub footer: f32,
    pub height: f32,
}

impl Layout {
    pub fn new(bright: bool, media: bool) -> Layout {
        let header = PAD_TOP;
        let pair = header + HEADER_H + 12.0;
        let sound = pair + PAIR_H + LINE_H;
        let mut y = sound + SLIDER_H;
        let bright_y = bright.then(|| {
            let b = y;
            y += SLIDER_H;
            b
        });
        y += LINE_H;
        let toggles = y;
        y += TOGGLES_H;
        let media_y = media.then(|| {
            let m = y + LINE_H;
            y = m + MEDIA_H;
            m
        });
        y += LINE_H;
        let stats = y;
        y += STATS_H + LINE_H;
        let footer = y;
        Layout { header, pair, sound, bright: bright_y, toggles, media: media_y, stats, footer, height: footer + FOOTER_H + PAD_BOTTOM }
    }
}

/// "15,3 GB" (C#: $"{used:0.0} GB" in pt-BR).
pub fn gb_text(gb: f64) -> String {
    format!("{gb:.1} GB").replace('.', ",")
}

pub fn pct_text(p: f64) -> String {
    format!("{}%", p.round() as i64)
}

/// Brightness: None = not asked yet, Some(None) = no monitor answers DDC/CI.
static BRIGHT: Mutex<Option<Option<f64>>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Volume,
    Bright,
}

pub struct ControlCenter {
    drag: Drag,
    dark_on: bool,
    awake_on: bool,
    bright_val: f64,
    tick: u32,
    layout: Layout,
    seen: (u64, u64),
    net: sys::Net,
}

impl ControlCenter {
    pub fn new() -> Result<ControlCenter> {
        Ok(ControlCenter { drag: Drag::None, dark_on: false, awake_on: false, bright_val: 0.0, tick: 0, layout: Layout::new(false, false), seen: (0, 0), net: sys::Net::Offline })
    }

    fn bright_known(&self) -> Option<f64> {
        BRIGHT.lock().ok().and_then(|b| *b).flatten()
    }

    fn relayout(&mut self) {
        self.layout = Layout::new(self.bright_known().is_some(), media::snapshot().has());
    }
}

fn halves(x: f32, width: f32) -> (R, R) {
    let half = (width - 14.0) / 2.0;
    (R::new(x, 0.0, half, 0.0), R::new(x + half + 14.0, 0.0, half, 0.0))
}

impl Content for ControlCenter {
    fn radius(&self) -> f32 {
        18.0
    }

    fn size(&self) -> (f32, f32) {
        (W, self.layout.height)
    }

    fn open(&mut self, _work_h: f32, _fonts: &Fonts) {
        sys::volume_reload();
        self.dark_on = sys::dark_mode();
        self.tick = 0;
        self.net = sys::net_first(&sys::adapters());
        self.drag = Drag::None;
        // slow sources fill in after the panel is on screen
        sys::wireless_refresh(None, false);
        std::thread::spawn(|| {
            let v = sys::brightness_load();
            if let Ok(mut b) = BRIGHT.lock() {
                *b = Some(v);
            }
            sys::WIRELESS_GEN.fetch_add(1, Ordering::SeqCst);
        });
        sys::stats_start();
        self.relayout();
        if let Some(v) = self.bright_known() {
            self.bright_val = v;
        }
    }

    fn close(&mut self) {
        sys::stats_stop();
    }

    fn tick(&mut self, _fonts: &Fonts) -> bool {
        if self.tick % 4 == 0 {
            sys::volume_reload(); // the default output may have changed
            self.net = sys::net_first(&sys::adapters());
        }
        self.tick += 1;
        // every 250 ms keeps the load, the volume keys and the answers of the workers alive
        let now = (sys::WIRELESS_GEN.load(Ordering::SeqCst), media::GEN.load(Ordering::SeqCst));
        self.seen = now;
        true
    }

    fn frame(&mut self, ui: &Ui) {
        self.relayout();
        let lay = self.layout.clone();
        let lay = &lay;
        let x0 = PAD_X;
        let cw = W - 2.0 * PAD_X;
        let wl = sys::wireless();
        let snap = media::snapshot();
        let accent = Some(ACCENT);

        // ---- header ----
        let hy = lay.header;
        ui.text("Controles", R::new(x0, hy, 200.0, HEADER_H), T::ui(17.0).bold());
        if ui.glyph_button(R::new(W - PAD_X - 32.0, hy, 32.0, HEADER_H), Icon::Monitor, 15.0, None) {
            sys::launch("ms-settings:display");
            ui.close.set(true);
        }
        if ui.glyph_button(R::new(W - PAD_X - 64.0, hy, 32.0, HEADER_H), Icon::Settings, 15.0, None) {
            sys::launch("ms-settings:");
            ui.close.set(true);
        }

        // ---- network | Bluetooth ----
        let (mut na, mut nb) = halves(x0, cw);
        na.t = lay.pair;
        na.b = lay.pair + PAIR_H;
        nb.t = na.t;
        nb.b = na.b;
        let net = self.net;
        let net_sub = match net {
            sys::Net::Offline => "Sem conexão".to_string(),
            sys::Net::Wifi => wl.network_name.clone().unwrap_or_else(|| "Conectado".into()),
            sys::Net::Wired => "Conectado".to_string(),
        };
        let net_title = if net == sys::Net::Wifi { "Wi-Fi" } else { "Ethernet" };
        // a desktop on cable: the switch shows the wired link and cannot be flipped
        let wifi_on = if wl.ready && wl.wifi.is_none() { net != sys::Net::Offline } else { wl.wifi.unwrap_or(false) };
        let wifi_enabled = wl.wifi.is_some();
        self.half(ui, na, sys::net_icon(net), net_title, &net_sub, wifi_on, wifi_enabled, "ms-settings:network", Some(RadioKind::WiFi));
        let (bt_sub, bt_on) = match wl.bluetooth {
            None => ("Indisponível", false),
            Some(true) => ("Ligado", true),
            Some(false) => ("Desligado", false),
        };
        self.half(ui, nb, Icon::Bluetooth, "Bluetooth", bt_sub, bt_on, wl.bluetooth.is_some(), "ms-settings:bluetooth", Some(RadioKind::Bluetooth));
        ui.line(R::new(x0, lay.pair + PAIR_H + 12.0, cw, 1.0), 0x1E as f32 / 255.0);

        // ---- sound ----
        let muted = sys::volume_muted();
        let level = sys::volume_level();
        let shown = if muted { 0.0 } else { level };
        let device = wl.device.clone().unwrap_or_else(|| "Saída de áudio".into());
        let pct = if muted { "Mudo".to_string() } else { pct_text(level * 100.0) };
        let sy = lay.sound;
        let glyph = R::new(x0, sy, 26.0, SLIDER_H);
        ui.icon(sys::sound_icon(shown), glyph, T::icon(18.0));
        if ui.click(glyph) {
            sys::volume_set_muted(!muted);
        }
        let (meter, v) = self.slider(ui, sy, "Som", &device, &pct, shown, Drag::Volume);
        if let Some(v) = v {
            sys::volume_set(v);
            if muted {
                sys::volume_set_muted(false);
            }
        }
        let _ = meter;

        // ---- brightness ----
        if let Some(by) = lay.bright {
            let cur = if self.drag == Drag::Bright { self.bright_val } else { self.bright_known().unwrap_or(self.bright_val) };
            let (_, v) = self.slider(ui, by, "Brilho", "Monitor", &pct_text(cur * 100.0), cur, Drag::Bright);
            ui.icon(Icon::Sun, R::new(x0, by, 26.0, SLIDER_H), T::icon(18.0));
            if let Some(v) = v {
                self.bright_val = v;
                sys::brightness_set(v);
            }
        }
        let after = lay.bright.map_or(lay.sound, |b| b) + SLIDER_H;
        ui.line(R::new(x0, after + 12.0, cw, 1.0), 0x1E as f32 / 255.0);

        // ---- quick toggles, two columns ----
        let ty = lay.toggles + 2.0;
        let col = cw / 2.0;
        let any_radio = wl.wifi.is_some() || wl.bluetooth.is_some();
        let airplane_on = any_radio && wl.wifi != Some(true) && wl.bluetooth != Some(true);
        let toggles = [
            (Icon::Contrast, "Modo escuro", self.dark_on, true),
            (Icon::Coffee, "Manter acordado", self.awake_on, true),
            (Icon::Plane, "Modo avião", airplane_on, any_radio),
            (Icon::VolumeX, "Mudo", muted, true),
        ];
        for (i, (g, label, on, enabled)) in toggles.into_iter().enumerate() {
            let r = R::new(x0 + col * (i % 2) as f32, ty + 36.0 * (i / 2) as f32, col - 8.0, 36.0);
            if self.toggle(ui, r, g, label, on, enabled, accent) {
                match i {
                    0 => {
                        self.dark_on = !self.dark_on;
                        let v = self.dark_on;
                        std::thread::spawn(move || sys::set_dark_mode(v));
                    }
                    1 => {
                        self.awake_on = !self.awake_on;
                        sys::keep_awake(self.awake_on);
                    }
                    2 => sys::wireless_refresh(None, true),
                    _ => sys::volume_set_muted(!muted),
                }
            }
        }

        // ---- now playing ----
        if let Some(my) = lay.media {
            ui.line(R::new(x0, my - 13.0, cw, 1.0), 0x1E as f32 / 255.0);
            let ctl = |i: f32| R::new(W - PAD_X - 32.0 * (3.0 - i), my + 4.0, 32.0, 32.0);
            if ui.glyph_button(ctl(0.0), Icon::SkipBack, 15.0, None) {
                media::command(Cmd::Prev);
            }
            let pp = if snap.playing { Icon::Pause } else { Icon::Play };
            if ui.glyph_button(ctl(1.0), pp, 15.0, None) {
                media::command(Cmd::Toggle);
            }
            if ui.glyph_button(ctl(2.0), Icon::SkipForward, 15.0, None) {
                media::command(Cmd::Next);
            }
            let tw = cw - 100.0;
            ui.text(&snap.title, R::new(x0, my, tw, 22.0), T::ui(13.0).bold());
            ui.text(&snap.artist, R::new(x0, my + 20.0, tw, 18.0), T::ui(11.5).alpha(0.6));
        }
        let sline = lay.stats - 13.0;
        ui.line(R::new(x0, sline, cw, 1.0), 0x1E as f32 / 255.0);

        // ---- load ----
        let st = sys::stats();
        let gpu_text = st.gpu.map_or("—".to_string(), pct_text);
        let cells = [
            (if st.ready { pct_text(st.cpu) } else { "—".into() }, st.cpu / 100.0, "Processador"),
            (if st.ready { gb_text(st.mem_used_gb) } else { "—".into() }, if st.mem_total_gb > 0.0 { st.mem_used_gb / st.mem_total_gb } else { 0.0 }, "Memória"),
            (gpu_text, st.gpu.unwrap_or(0.0) / 100.0, "Gráficos"),
        ];
        let sw = (cw - 60.0) / 3.0;
        for (i, (value, frac, caption)) in cells.iter().enumerate() {
            let cx = x0 + 30.0 + sw * i as f32;
            let y = lay.stats + 2.0;
            ui.text(value, R::new(cx, y, sw, 18.0), T::ui(13.5).bold().center());
            let lit = dots_lit(*frac);
            for d in 0..6 {
                let (dx, dy) = ((d % 3) as f32, (d / 3) as f32);
                ui.dot(cx + sw / 2.0 - 10.0 + dx * 10.0 + 2.0, y + 18.0 + 5.0 + 2.0 + dy * 7.0, 2.0, white(if d < lit { 0.95 } else { 0.22 }));
            }
            ui.text(caption, R::new(cx, y + 42.0, sw, 16.0), T::ui(11.5).alpha(0.6).center());
        }
        ui.line(R::new(x0, lay.footer - 13.0, cw, 1.0), 0x1E as f32 / 255.0);

        // ---- battery + power ----
        let (no_batt, pct, _) = sys::power_status();
        let batt = if no_batt { "Na tomada".to_string() } else { format!("Bateria {pct}%") };
        ui.text(&batt, R::new(x0, lay.footer, 200.0, FOOTER_H), T::ui(11.5).alpha(0.6));
        let power: [(Icon, fn()); 4] = [(Icon::Lock, sys::power_lock), (Icon::Moon, sys::power_sleep), (Icon::RotateCcw, sys::power_restart), (Icon::Power, sys::power_off)];
        for (i, (g, f)) in power.into_iter().enumerate() {
            if ui.glyph_button(R::new(W - PAD_X - 32.0 * (4 - i) as f32, lay.footer, 32.0, FOOTER_H), g, 15.0, None) {
                ui.close.set(true);
                f();
            }
        }

        // a meter drag ends when the button is up
        if !ui.down {
            self.drag = Drag::None;
        }
    }
}

impl ControlCenter {
    /// Icon, title over subtitle, a switch on the right; the text opens the settings page.
    #[allow(clippy::too_many_arguments)]
    fn half(&mut self, ui: &Ui, r: R, glyph: Icon, title: &str, sub: &str, on: bool, enabled: bool, page: &str, radio: Option<RadioKind>) {
        ui.icon(glyph, R::new(r.l, r.t, 26.0, r.h()), T::icon(18.0));
        let sw = R::new(r.r - 38.0, r.t + (r.h() - 20.0) / 2.0, 38.0, 20.0);
        let text = R::new(r.l + 34.0, r.t, r.w() - 34.0 - 46.0, r.h());
        ui.text(title, R { b: r.t + r.h() / 2.0 + 2.0, ..text }, T::ui(13.5).bold());
        ui.text(sub, R { t: r.t + r.h() / 2.0 + 2.0, ..text }, T::ui(11.5).alpha(0.6));
        if ui.click(text) {
            sys::launch(page);
            ui.close.set(true);
        }
        if ui.switch(sw, on, enabled) {
            if let Some(kind) = radio {
                // flip at once; the worker's answer follows
                if let Ok(mut w) = sys::WIRELESS.lock() {
                    let slot = if kind == RadioKind::WiFi { &mut w.wifi } else { &mut w.bluetooth };
                    *slot = slot.map(|v| !v);
                }
                sys::wireless_refresh(Some(kind), false);
            }
        }
    }

    /// Glyph, label, a value; returns the meter's new value while the pointer sets it.
    #[allow(clippy::too_many_arguments)]
    fn slider(&mut self, ui: &Ui, y: f32, title: &str, sub: &str, pct: &str, value: f64, id: Drag) -> (R, Option<f64>) {
        let x0 = PAD_X;
        let cw = W - 2.0 * PAD_X;
        let label = R::new(x0 + 34.0, y + 4.0, 104.0, 40.0);
        ui.text(title, R { b: y + 24.0, ..label }, T::ui(13.5).bold());
        ui.text(sub, R { t: y + 24.0, ..label }, T::ui(11.5).alpha(0.6));
        ui.text(pct, R::new(x0 + cw - 40.0, y, 40.0, SLIDER_H), T::ui(12.5).alpha(0.85).right());
        let meter = R::new(x0 + 34.0 + 122.0, y + 4.0, cw - 34.0 - 122.0 - 40.0, 40.0);
        ui.meter(meter, value);
        let mut out = None;
        if ui.pressed.is_some_and(|(px, py)| meter.contains(px, py)) {
            self.drag = id;
        }
        if self.drag == id && ui.down {
            if let Some((mx, _)) = ui.mouse {
                out = Some(meter_pick(mx, meter.l, meter.r));
            }
        }
        let _ = METER_TICKS;
        (meter, out)
    }

    /// Quick toggle: icon on a disc (accent when on), label, and "Ligado/Desligado" under it.
    #[allow(clippy::too_many_arguments)]
    fn toggle(&self, ui: &Ui, r: R, glyph: Icon, label: &str, on: bool, enabled: bool, accent: Option<(f32, f32, f32)>) -> bool {
        let a = if enabled { 1.0 } else { 0.4 };
        if enabled {
            ui.hover_plate(r, 10.0, 0x14 as f32 / 255.0);
        }
        // macOS style: the state lives in the icon's disc (accent when on), the label and a small state line beside it
        let disc = R::new(r.l + 4.0, r.t + (r.h() - 28.0) / 2.0, 28.0, 28.0);
        let (rr, g, b) = accent.unwrap_or(ACCENT);
        let k = ui.ease(disc, 1, if on { 1.0 } else { 0.0 });
        ui.fill(disc, 14.0, white(0x1E as f32 / 255.0 * a * (1.0 - k)));
        if k > 0.0 {
            ui.fill(disc, 14.0, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { r: rr, g, b, a: 0.9 * a * k });
        }
        ui.icon(glyph, disc, T::icon(15.0).alpha(a));
        let tx = disc.r + 10.0;
        ui.text(label, R::new(tx, r.t + 1.0, r.r - tx - 4.0, r.h() / 2.0 + 1.0), T::ui(13.0).bold().alpha(a));
        ui.text(if on { "Ligado" } else { "Desligado" }, R::new(tx, r.t + r.h() / 2.0 - 1.0, r.r - tx - 4.0, r.h() / 2.0 - 1.0), T::ui(11.0).alpha(0.55 * a));
        enabled && ui.click(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_grows_with_the_optional_rows() {
        let base = Layout::new(false, false).height;
        assert_eq!(Layout::new(true, false).height, base + SLIDER_H);
        assert_eq!(Layout::new(false, true).height, base + LINE_H + MEDIA_H);
        assert_eq!(Layout::new(true, true).height, base + SLIDER_H + LINE_H + MEDIA_H);
    }

    #[test]
    fn rows_are_in_order_and_do_not_overlap() {
        let l = Layout::new(true, true);
        let ys = [l.header, l.pair, l.sound, l.bright.unwrap_or(0.0), l.toggles, l.media.unwrap_or(0.0), l.stats, l.footer];
        assert!(ys.windows(2).all(|w| w[0] < w[1]), "{ys:?}");
        assert!(l.footer + FOOTER_H + PAD_BOTTOM == l.height);
    }

    #[test]
    fn memory_uses_a_comma_like_pt_br() {
        assert_eq!(gb_text(15.34), "15,3 GB");
        assert_eq!(pct_text(72.6), "73%");
    }
}
