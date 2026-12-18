//! The "now playing" session (C#: Media.Current + TopBar.RefreshMedia). A worker asks the system media session manager once a second
//! and leaves the answer in a snapshot; the bar and the control center read it and send play/pause/skip through `command`.
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use windows::Media::Control::{GlobalSystemMediaTransportControlsSessionManager, GlobalSystemMediaTransportControlsSessionPlaybackStatus};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Snap {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub prev: bool,
    pub next: bool,
}

impl Snap {
    /// Something with a title is playing or paused (C#: !IsNullOrWhiteSpace(props.Title)).
    pub fn has(&self) -> bool {
        !self.title.trim().is_empty()
    }
}

#[derive(Clone, Copy)]
pub enum Cmd {
    Toggle,
    Prev,
    Next,
}

static SNAP: Mutex<Snap> = Mutex::new(Snap { title: String::new(), artist: String::new(), playing: false, prev: false, next: false });
/// Bumped when the snapshot changed, so the bar and the panel redraw.
pub static GEN: AtomicU64 = AtomicU64::new(0);

pub fn snapshot() -> Snap {
    SNAP.lock().map(|s| s.clone()).unwrap_or_default()
}

fn read() -> Option<Snap> {
    let mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().ok()?.join().ok()?;
    let session = mgr.GetCurrentSession().ok()?;
    let props = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let info = session.GetPlaybackInfo().ok()?;
    let controls = info.Controls().ok();
    Some(Snap {
        title: props.Title().ok()?.to_string(),
        artist: props.Artist().map(|a| a.to_string()).unwrap_or_default(),
        playing: info.PlaybackStatus().ok() == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing),
        prev: controls.as_ref().and_then(|c| c.IsPreviousEnabled().ok()).unwrap_or(false),
        next: controls.as_ref().and_then(|c| c.IsNextEnabled().ok()).unwrap_or(false),
    })
}

fn refresh() {
    let now = read().unwrap_or_default();
    if let Ok(mut s) = SNAP.lock() {
        if *s != now {
            *s = now;
            GEN.fetch_add(1, Ordering::SeqCst);
        }
    }
}

pub fn start() {
    std::thread::spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        loop {
            refresh();
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

/// Play/pause or skip, then re-read after a moment (C#: Control + Task.Delay + RefreshMedia).
pub fn command(c: Cmd) {
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let run = || -> Option<()> {
            let mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().ok()?.join().ok()?;
            let s = mgr.GetCurrentSession().ok()?;
            match c {
                Cmd::Toggle => s.TryTogglePlayPauseAsync().ok()?.join().ok()?,
                Cmd::Prev => s.TrySkipPreviousAsync().ok()?.join().ok()?,
                Cmd::Next => s.TrySkipNextAsync().ok()?.join().ok()?,
            };
            Some(())
        };
        let _ = run();
        std::thread::sleep(Duration::from_millis(300));
        refresh();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_title_is_nothing_playing() {
        assert!(!Snap::default().has());
        assert!(!Snap { title: "  ".into(), ..Default::default() }.has());
        assert!(Snap { title: "Song".into(), ..Default::default() }.has());
    }

}
