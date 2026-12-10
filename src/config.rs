//! Settings, kept as `key = value` lines in one small text file. Everything
//! Vela ever writes lives in the same folder, `~/Library/Application Support/Vela`.

use crate::windows::CONTROLS;
use std::path::PathBuf;
use std::sync::{RwLock, RwLockReadGuard};

#[derive(Clone)]
pub struct Config {
    pub hotkey: String,   // see `hotkey::parse`
    pub theme: u8,        // 0: follow the system, 1: light, 2: dark
    pub language: String, // a code from `lang::LANGUAGES`; empty: follow the system
    pub history: bool,    // count launches and show what is used most first
    pub commands: bool,   // offer system commands such as Sleep and Restart
    pub menu_icon: bool,  // show the menu bar icon
    pub compact: bool,    // show only the search field until something is typed
    pub files: bool,      // find files and folders through Spotlight
    pub clipboard: bool,  // keep what is copied, see `clipboard`
    pub clipboard_hotkey: String, // opens the clipboard history; empty: none
    pub asked: bool,      // the user was asked for Full Disk Access, which happens once: the first time Vela starts
    pub drag: bool,       // the launcher can be moved by dragging its search field
    pub position: (f64, f64), // where its top edge's middle is, as parts of the screen's width and height from the bottom left
    pub windows: bool,    // the window controls, see `windows`
    pub window_hotkeys: [String; CONTROLS.len()], // one for each of `windows::CONTROLS`; empty: none
    pub updates: u8,      // how much of getting a newer version happens unasked, see `update::MODES`
}

/// Where the launcher is unless it was moved: in the middle, in the upper third.
pub const PLACE: (f64, f64) = (0.5, 0.8);

static CONFIG: RwLock<Config> = RwLock::new(Config {
    hotkey: String::new(),
    theme: 0,
    language: String::new(),
    history: true,
    commands: true,
    menu_icon: true,
    compact: true,
    files: true,
    clipboard: true,
    clipboard_hotkey: String::new(),
    asked: false,
    drag: true,
    position: PLACE,
    windows: true,
    window_hotkeys: [const { String::new() }; CONTROLS.len()],
    updates: crate::update::DOWNLOAD,
});

/// The folder for settings, launch counts, the clipboard history and the single-instance lock.
pub fn dir() -> PathBuf {
    home().join("Library/Application Support/Vela")
}

/// The user's folder: what HOME says, or else what macOS has on record for the user. Without
/// either there would be no telling where "Library" is, and it would be looked for wherever
/// Vela happened to be started.
pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

pub fn get() -> RwLockReadGuard<'static, Config> {
    CONFIG.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reads the settings file. Missing or unreadable entries keep their defaults.
pub fn load() {
    let mut config = get().clone();
    config.hotkey = "alt+space".into();
    config.clipboard_hotkey = "ctrl+alt+v".into();
    config.window_hotkeys = CONTROLS.map(|control| control.hotkey.into());
    for line in std::fs::read_to_string(dir().join("settings")).unwrap_or_default().lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let (value, on) = (value.trim(), value.trim() == "yes");
        match key.trim() {
            "hotkey" => config.hotkey = value.into(),
            "theme" => config.theme = ["system", "light", "dark"].iter().position(|theme| *theme == value).unwrap_or(0) as u8,
            "language" => config.language = value.into(),
            "history" => config.history = on,
            "commands" => config.commands = on,
            "menu_icon" => config.menu_icon = on,
            "compact" => config.compact = on,
            "files" => config.files = on,
            "clipboard" => config.clipboard = on,
            "clipboard_hotkey" => config.clipboard_hotkey = value.into(),
            "asked_disk" => config.asked = on, // "asked", before this, was about folders one by one
            "drag" => config.drag = on,
            "position" => {
                let part = |text: &str| text.trim().parse::<f64>().ok().filter(|part| (0.0..=1.0).contains(part));
                config.position = value.split_once(',').and_then(|(across, up)| Some((part(across)?, part(up)?))).unwrap_or(PLACE);
            }
            "windows" => config.windows = on,
            "updates" => config.updates = crate::update::MODES.iter().position(|mode| *mode == value).map_or(crate::update::DOWNLOAD, |mode| mode as u8),
            key => {
                // "window_left" and so on, a hotkey each.
                if let Some(at) = key.strip_prefix("window_").and_then(|id| CONTROLS.iter().position(|control| control.id == id)) {
                    config.window_hotkeys[at] = value.into();
                }
            }
        }
    }
    adjust(|current| *current = config);
}

/// Applies `change` for this run only.
pub fn adjust(change: impl FnOnce(&mut Config)) {
    change(&mut CONFIG.write().unwrap_or_else(|poisoned| poisoned.into_inner()));
}

/// Applies `change` and writes the settings file.
pub fn update(change: impl FnOnce(&mut Config)) {
    adjust(change);
    let config = get().clone();
    let yes_no = |on: bool| if on { "yes" } else { "no" };
    let mut text = format!(
        "hotkey = {}\ntheme = {}\nlanguage = {}\nhistory = {}\ncommands = {}\nmenu_icon = {}\ncompact = {}\nfiles = {}\nclipboard = {}\nclipboard_hotkey = {}\nasked_disk = {}\ndrag = {}\nposition = {:.4},{:.4}\nwindows = {}\nupdates = {}\n",
        config.hotkey,
        ["system", "light", "dark"][config.theme.min(2) as usize],
        config.language,
        yes_no(config.history),
        yes_no(config.commands),
        yes_no(config.menu_icon),
        yes_no(config.compact),
        yes_no(config.files),
        yes_no(config.clipboard),
        config.clipboard_hotkey,
        yes_no(config.asked),
        yes_no(config.drag),
        config.position.0,
        config.position.1,
        yes_no(config.windows),
        crate::update::MODES[config.updates.min(crate::update::INSTALL) as usize],
    );
    for (control, hotkey) in CONTROLS.iter().zip(&config.window_hotkeys) {
        text.push_str(&format!("window_{} = {hotkey}\n", control.id));
    }
    // Written beside the file and moved into its place, so that it is never half written: what
    // is missing from it would be back at its default, the clipboard history switched on again.
    let (file, tmp) = (dir().join("settings"), dir().join("settings.tmp"));
    let _ = std::fs::create_dir_all(dir());
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, file);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}
