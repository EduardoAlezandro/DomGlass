//! Where the right side of the top bar puts its items (C#: TopBar's Row: tray icons, arrow, now playing, battery, sound + network,
//! bell + clock). Pure geometry, so it is tested without a screen. All numbers are DIP.

/// Padding of a "Glass" button (C#: Padding 9,5): 9 each side.
pub const BTN_PAD: f32 = 9.0;
/// One tray icon on the bar (C#: Tray.View cellW 30, cellH 28, iconSize 16; 18 here, 16 read too small).
pub const TRAY_CELL_W: f32 = 30.0;
pub const TRAY_CELL_H: f32 = 28.0;
pub const TRAY_ICON: f32 = 18.0;
/// The bar's padding (C#: surface.Padding 6,0,6,0).
pub const EDGE: f32 = 6.0;

/// Widths of what is on the right, from the content up (a button adds its padding itself).
#[derive(Clone, Copy, Debug, Default)]
pub struct Widths {
    /// Bell + 8 + clock text.
    pub notif_content: f32,
    /// Sound glyph + 10 + network glyph.
    pub status_content: f32,
    /// The battery text; 0 when there is no battery.
    pub battery: f32,
    /// The whole now-playing pill without its margins; 0 when nothing plays.
    pub media: f32,
    pub chevron_content: f32,
    pub tray_icons: usize,
}

/// Left edge and right edge of each item.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Placed {
    pub notif: (f32, f32),
    pub status: (f32, f32),
    pub battery: Option<(f32, f32)>,
    pub media: Option<(f32, f32)>,
    pub chevron: (f32, f32),
    pub tray: (f32, f32),
}

/// Right to left from the bar's right edge: notif, status, battery (margin 6 on its right), media (margins 2 and 6), arrow, tray.
pub fn place(width: f32, w: &Widths) -> Placed {
    let mut x = width - EDGE;
    let mut take = |len: f32| {
        let r = x;
        x -= len;
        (x, r)
    };
    let notif = take(w.notif_content + 2.0 * BTN_PAD);
    let status = take(w.status_content + 2.0 * BTN_PAD);
    let battery = (w.battery > 0.0).then(|| {
        take(6.0);
        take(w.battery)
    });
    let media = (w.media > 0.0).then(|| {
        take(6.0);
        let m = take(w.media);
        take(2.0);
        m
    });
    let chevron = take(w.chevron_content + 2.0 * BTN_PAD);
    // MinWidth 14: an empty strip is still a place to drop an icon
    let tray = take((w.tray_icons as f32 * TRAY_CELL_W).max(14.0));
    Placed { notif, status, battery, media, chevron, tray }
}

/// Room for the active window's title: from after the menu button to the first item on the right (C#: MaxWidth 520).
pub fn title_width(title_left: f32, right_start: f32) -> f32 {
    (right_start - title_left - 8.0).clamp(0.0, 520.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_stack_from_the_right_edge_without_overlap() {
        let p = place(
            1000.0,
            &Widths { notif_content: 100.0, status_content: 40.0, battery: 30.0, media: 150.0, chevron_content: 14.0, tray_icons: 3 },
        );
        assert_eq!(p.notif.1, 994.0);
        assert_eq!(p.notif.0, 994.0 - 118.0);
        assert_eq!(p.status.1, p.notif.0);
        let battery = p.battery.expect("battery");
        let media = p.media.expect("media");
        assert!(battery.1 == p.status.0 - 6.0);
        assert!(media.1 == battery.0 - 6.0);
        assert!(p.chevron.1 == media.0 - 2.0);
        assert_eq!(p.tray.1, p.chevron.0);
        assert_eq!(p.tray.1 - p.tray.0, 90.0);
    }

    #[test]
    fn no_battery_and_nothing_playing_leave_no_gap() {
        let p = place(500.0, &Widths { notif_content: 80.0, status_content: 40.0, chevron_content: 14.0, ..Default::default() });
        assert!(p.battery.is_none() && p.media.is_none());
        assert_eq!(p.chevron.1, p.status.0);
    }

    #[test]
    fn an_empty_tray_strip_keeps_14_to_drop_on() {
        let p = place(500.0, &Widths::default());
        assert_eq!(p.tray.1 - p.tray.0, 14.0);
    }

    #[test]
    fn the_title_never_passes_520_or_the_right_side() {
        assert_eq!(title_width(44.0, 2000.0), 520.0);
        assert_eq!(title_width(44.0, 300.0), 248.0);
        assert_eq!(title_width(44.0, 20.0), 0.0);
    }
}
