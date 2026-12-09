//! Settings, kept as `key = value` lines in one small text file. Everything
//! Vela ever writes lives in the same folder, `~/Library/Application Support/Vela`.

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
}

static CONFIG: RwLock<Config> =
    RwLock::new(Config { hotkey: String::new(), theme: 0, language: String::new(), history: true, commands: true, menu_icon: true });

/// The folder for settings, launch counts and the single-instance lock.
pub fn dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Library/Application Support/Vela")
}

pub fn get() -> RwLockReadGuard<'static, Config> {
    CONFIG.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reads the settings file. Missing or unreadable entries keep their defaults.
pub fn load() {
    let mut config = get().clone();
    config.hotkey = "alt+space".into();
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
            _ => {}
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
    let text = format!(
        "hotkey = {}\ntheme = {}\nlanguage = {}\nhistory = {}\ncommands = {}\nmenu_icon = {}\n",
        config.hotkey,
        ["system", "light", "dark"][config.theme.min(2) as usize],
        config.language,
        yes_no(config.history),
        yes_no(config.commands),
        yes_no(config.menu_icon),
    );
    let _ = std::fs::create_dir_all(dir());
    let _ = std::fs::write(dir().join("settings"), text);
}
