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

/// The monitors that get a bar: all of them, or only the one holding `only`.
pub fn chosen(monitors: &[Rect], only: Option<(i32, i32)>) -> Vec<usize> {
    (0..monitors.len()).filter(|&i| only.is_none_or(|(x, y)| monitors[i].contains(x, y))).collect()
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
    fn only_the_monitor_with_the_point() {
        let mons = [Rect { l: 0, t: 0, r: 3440, b: 1440 }, Rect { l: 836, t: -1080, r: 2756, b: 0 }];
        assert_eq!(chosen(&mons, None), vec![0, 1]);
        assert_eq!(chosen(&mons, Some((1000, -500))), vec![1]);
        // the right/bottom edges belong to the next monitor
        assert_eq!(chosen(&mons, Some((1000, 0))), vec![0]);
        assert_eq!(chosen(&mons, Some((-5000, 0))), Vec::<usize>::new());
    }

    #[test]
    fn clock_matches_the_csharp_format() {
        assert_eq!(clock_text(4, 18, 12, 10, 40), "qui 18 de dez  10:40");
        assert_eq!(clock_text(6, 1, 1, 0, 5), "sáb 1 de jan  00:05");
        assert_eq!(clock_text(9, 1, 13, 0, 0), "? 1 de ?  00:00");
    }
}
