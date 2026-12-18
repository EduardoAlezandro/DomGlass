//! What the top bar's menu (≡) asks of the dock/search half: one place, so the bar does not know those modules.

pub fn open_search() {
    crate::launcher::toggle();
}

pub fn open_launchpad() {
    crate::launchpad::toggle();
}

pub fn open_settings() {
    crate::settings_win::open();
}
