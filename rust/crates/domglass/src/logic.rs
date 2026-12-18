//! Pure logic of the shell (no window calls), so it is tested without a screen.

/// A rectangle in physical px, edges exclusive at right/bottom (Win32 RECT).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
}

/// Thickness of the top bar in DIP (C#: TopBar.ThicknessDip).
pub const BAR_DIP: f32 = 34.0;

/// The strip at the top of a monitor that the bar asks the shell for (C#: ShellWindow.Strip), in physical px.
pub fn top_strip(monitor: Rect, scale: f32) -> Rect {
    let t = (BAR_DIP * scale).round() as i32;
    Rect { l: monitor.l, t: monitor.t, r: monitor.r, b: monitor.t + t }
}

/// `--monitor x,y`: only the monitor holding that point gets a bar (tests run on the secondary monitor).
pub fn parse_point(s: &str) -> Option<(i32, i32)> {
    let (x, y) = s.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

const DAYS: [&str; 7] = ["dom", "seg", "ter", "qua", "qui", "sex", "sáb"];
const MONTHS: [&str; 12] = ["jan", "fev", "mar", "abr", "mai", "jun", "jul", "ago", "set", "out", "nov", "dez"];

/// The bar's clock, as the C# formats it with pt-BR: `ddd d 'de' MMM  HH:mm` ("qui 18 de dez  10:40").
/// `weekday` 0 = Sunday, `month` 1..=12 (SYSTEMTIME's fields).
pub fn clock_text(weekday: u16, day: u16, month: u16, hour: u16, minute: u16) -> String {
    let d = DAYS.get(weekday as usize).copied().unwrap_or("?");
    let m = MONTHS.get((month as usize).wrapping_sub(1)).copied().unwrap_or("?");
    format!("{d} {day} de {m}  {hour:02}:{minute:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_is_34_dip_at_the_top() {
        let sec = Rect { l: 836, t: -1080, r: 2756, b: 0 };
        assert_eq!(top_strip(sec, 1.0), Rect { l: 836, t: -1080, r: 2756, b: -1046 });
        assert_eq!(top_strip(sec, 1.5).b, -1080 + 51);
    }

    #[test]
    fn parse_point_reads_x_comma_y() {
        assert_eq!(parse_point("1000,-500"), Some((1000, -500)));
        assert_eq!(parse_point(" 3 , 4 "), Some((3, 4)));
        assert_eq!(parse_point("1000"), None);
        assert_eq!(parse_point("a,1"), None);
    }

    #[test]
    fn clock_matches_the_csharp_format() {
        assert_eq!(clock_text(4, 18, 12, 10, 40), "qui 18 de dez  10:40");
        assert_eq!(clock_text(6, 1, 1, 0, 5), "sáb 1 de jan  00:05");
        assert_eq!(clock_text(9, 1, 13, 0, 0), "? 1 de ?  00:00");
    }
}

// ---------------------------------------------------------------- dock (C#: Dock.cs)

/// Dock sizes in DIP (C#: DockHeight, Gap, the item's padding 7/6/7/3 around a 34 px icon).
pub const DOCK_DIP: f32 = 64.0;
pub const DOCK_GAP: f32 = 8.0;
pub const ITEM_W: f32 = 48.0;
pub const ICON: f32 = 34.0;
/// Top of the dock's icon in DIP: the icon (34), its gap (4) and its dot (4) centred in the dock's height.
pub fn dock_top() -> f32 {
    (DOCK_DIP - (ICON + 4.0 + 4.0)) / 2.0
}

/// Glass rim (1) + the row's margin (6) on each side; the separator takes 6 + 1 + 6.
pub const DOCK_PAD: f32 = 7.0;
pub const SEP_W: f32 = 13.0;

/// Width of the dock's glass in DIP for `apps` app icons plus the separator and the Launchpad.
pub fn dock_width(apps: usize) -> f32 {
    DOCK_PAD * 2.0 + ITEM_W * apps as f32 + SEP_W + ITEM_W
}

/// Pinned apps, then running apps that are not pinned, each exe once (case-insensitive), then placed by `order`: listed exes go in
/// that order, the rest keep their place after them. Never by focus, so icons do not jump when windows switch (C#: Dock.Groups).
pub fn groups(pinned: &[String], running: &[String], order: &[String]) -> Vec<(String, bool)> {
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let mut all: Vec<(String, bool)> = Vec::new();
    for p in pinned {
        if !all.iter().any(|(e, _)| same(e, p)) {
            all.push((p.clone(), true));
        }
    }
    for r in running {
        if !all.iter().any(|(e, _)| same(e, r)) {
            all.push((r.clone(), false));
        }
    }
    let rank = |e: &str| order.iter().position(|o| same(o, e)).unwrap_or(usize::MAX);
    // stable: unlisted ones keep their relative place after the listed ones
    all.sort_by_key(|(e, _)| rank(e));
    all
}

/// Adds the exes seen for the first time to the session's order (closing an app keeps its slot).
pub fn remember(order: &mut Vec<String>, seen: &[String]) {
    for e in seen {
        if !order.iter().any(|o| o.eq_ignore_ascii_case(e)) {
            order.push(e.clone());
        }
    }
}

/// What a click on an app icon does (C#: Dock.Activate).
#[derive(Debug, PartialEq, Eq)]
pub enum Click {
    Launch,
    Minimize(usize),
    Focus(usize),
}

/// `wins` windows of the app, `focused` the index of the one in front (if it is one of them).
pub fn click(wins: usize, focused: Option<usize>) -> Click {
    match (wins, focused) {
        (0, _) => Click::Launch,
        (1, Some(i)) => Click::Minimize(i),
        // not focused: the first window; focused: the next one, round
        (n, f) => Click::Focus(f.map_or(0, |i| (i + 1) % n)),
    }
}

/// Which slot a point (DIP from the glass's left edge) falls on: `Some(i)` app i, `Some(apps)` the Launchpad, `None` nothing.
pub fn slot_at(x: f32, apps: usize) -> Option<usize> {
    let x = x - DOCK_PAD;
    if x < 0.0 {
        return None;
    }
    let i = (x / ITEM_W) as usize;
    if i < apps {
        return Some(i);
    }
    let lp = x - ITEM_W * apps as f32 - SEP_W;
    (0.0..ITEM_W).contains(&lp).then_some(apps)
}

/// Where a dragged icon lands: the slot under `x` (DIP from the glass's left edge), clamped to the apps.
pub fn drop_slot(x: f32, apps: usize) -> usize {
    (((x - DOCK_PAD) / ITEM_W).floor().max(0.0) as usize).min(apps.saturating_sub(1))
}

/// `list` with the entry at `from` moved to index `to` (C#: Dock drag reorder).
pub fn reorder(list: &[String], from: usize, to: usize) -> Vec<String> {
    let mut v = list.to_vec();
    if from < v.len() {
        let it = v.remove(from);
        v.insert(to.min(v.len()), it);
    }
    v
}

/// Ease-out cubic of the slide (C#: Dock.Step), `p` in 0..=1.
pub fn ease_out(p: f32) -> f32 {
    1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(3)
}

#[cfg(test)]
mod dock_tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn groups_pins_first_then_running_once_each() {
        let g = groups(&s(&["C:/a.exe", "C:/B.exe"]), &s(&["c:/b.exe", "C:/c.exe", "C:/c.exe"]), &[]);
        assert_eq!(g, vec![("C:/a.exe".into(), true), ("C:/B.exe".into(), true), ("C:/c.exe".into(), false)]);
    }

    #[test]
    fn groups_follow_the_order_and_unlisted_keep_their_place() {
        let g = groups(&s(&["a", "b"]), &s(&["c", "d"]), &s(&["c", "A"]));
        let names: Vec<&str> = g.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(names, ["c", "a", "b", "d"]);
    }

    #[test]
    fn remember_adds_only_new_exes() {
        let mut o = s(&["a"]);
        remember(&mut o, &s(&["A", "b", "b"]));
        assert_eq!(o, s(&["a", "b"]));
    }

    #[test]
    fn click_launches_minimizes_or_cycles() {
        assert_eq!(click(0, None), Click::Launch);
        assert_eq!(click(1, Some(0)), Click::Minimize(0));
        assert_eq!(click(1, None), Click::Focus(0));
        assert_eq!(click(3, None), Click::Focus(0));
        assert_eq!(click(3, Some(2)), Click::Focus(0));
        assert_eq!(click(3, Some(0)), Click::Focus(1));
    }

    #[test]
    fn slots_cover_apps_separator_and_launchpad() {
        assert_eq!(dock_width(2), 7.0 * 2.0 + 96.0 + 13.0 + 48.0);
        assert_eq!(slot_at(3.0, 2), None);
        assert_eq!(slot_at(7.0, 2), Some(0));
        assert_eq!(slot_at(7.0 + 50.0, 2), Some(1));
        assert_eq!(slot_at(7.0 + 96.0 + 5.0, 2), None); // the separator
        assert_eq!(slot_at(7.0 + 96.0 + 13.0 + 1.0, 2), Some(2));
        assert_eq!(slot_at(7.0 + 96.0 + 13.0 + 48.0, 2), None);
    }

    #[test]
    fn drop_slot_clamps_to_the_apps() {
        assert_eq!(drop_slot(0.0, 3), 0);
        assert_eq!(drop_slot(7.0 + 48.0 * 1.5, 3), 1);
        assert_eq!(drop_slot(900.0, 3), 2);
        assert_eq!(drop_slot(10.0, 0), 0);
    }

    #[test]
    fn reorder_moves_one_entry() {
        assert_eq!(reorder(&s(&["a", "b", "c"]), 0, 2), s(&["b", "c", "a"]));
        assert_eq!(reorder(&s(&["a", "b", "c"]), 2, 0), s(&["c", "a", "b"]));
        assert_eq!(reorder(&s(&["a", "b"]), 5, 0), s(&["a", "b"]));
        assert_eq!(reorder(&s(&["a", "b"]), 0, 9), s(&["b", "a"]));
    }

    #[test]
    fn dock_content_is_centred_vertically() {
        let top = dock_top();
        let bottom = DOCK_DIP - (top + ICON + 4.0 + 4.0);
        assert_eq!(top, bottom);
        assert_eq!(top, 11.0);
    }

    #[test]
    fn ease_out_ends_where_it_should() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert_eq!(ease_out(2.0), 1.0);
        assert!(ease_out(0.5) > 0.5);
    }
}
