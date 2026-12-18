//! What the top's menu asks of the parts another port owns (search, Launchpad, the settings window). The port of those modules replaces
//! the bodies; until then they only log, so the ≡ menu is complete and nothing else has to change.

/// "Pesquisar" (C#: Launcher.Toggle).
pub fn open_search() {
    // wired by the dock/search port
    log::info!("actions: open search (not wired yet)");
}

/// "Launchpad" (C#: Launchpad.Toggle).
pub fn open_launchpad() {
    // wired by the dock/search port
    log::info!("actions: open launchpad (not wired yet)");
}

/// "Configurações do DomGlass" (C#: SettingsWindow.Open).
pub fn open_settings() {
    // wired by the dock/search port
    log::info!("actions: open DomGlass settings (not wired yet)");
}
