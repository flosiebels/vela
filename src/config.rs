use crate::hotkey::{CLIPBOARD, LAUNCHER, SLOTS, WINDOWS};
use crate::windows::CONTROLS;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock, RwLockReadGuard};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum WidgetTheme {
    Live,
    Glass,
    Minimal,
}

impl WidgetTheme {
    pub const ALL: [Self; 3] = [Self::Live, Self::Glass, Self::Minimal];

    fn key(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Glass => "glass",
            Self::Minimal => "minimal",
        }
    }
}

// Light and dark foreground colors, with a matching swatch in Appearance.
pub const ACCENTS: [(&str, u32, u32); 6] = [
    ("blue", 0x125bbb, 0x78baff),
    ("violet", 0x7042c4, 0xbf9aff),
    ("rose", 0xc12756, 0xff809e),
    ("amber", 0xa05105, 0xffb560),
    ("green", 0x027247, 0x61db91),
    ("teal", 0x027078, 0x54d3d9),
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum WidgetAccent {
    Preset(usize),
    Custom(u32),
}

impl WidgetAccent {
    fn parse(value: &str) -> Option<Self> {
        ACCENTS.iter().position(|(name, ..)| *name == value).map(Self::Preset)
            .or_else(|| crate::color::hex(value).map(Self::Custom))
    }

    fn key(self) -> String {
        match self {
            Self::Preset(i) => ACCENTS[i].0.into(),
            Self::Custom(value) => format!("#{value:06X}"),
        }
    }
}

#[derive(Clone)]
pub struct Config {
    pub hotkeys: [String; SLOTS],
    pub theme: u8,
    pub widget_theme: WidgetTheme,
    pub widget_accent: Option<WidgetAccent>,
    pub language: String,
    pub history: bool,
    pub remember_queries: bool,
    pub commands: bool,
    pub menu_icon: bool,
    pub compact: bool,
    pub files: bool,
    pub clipboard: bool,
    pub clipboard_save: bool,
    pub clipboard_paste: bool,
    pub clipboard_paused: bool,
    pub drag: bool,
    pub position: (f64, f64), // top center as fractions from the screen's bottom left
    pub windows: bool,
    pub updates: u8,
}

impl Config {
    pub fn recording(&self) -> bool {
        self.clipboard && !self.clipboard_paused
    }
}

const THEMES: [&str; 3] = ["system", "light", "dark"];
pub const PLACE: (f64, f64) = (0.5, 0.8);

const DEFAULT: Config = Config {
    hotkeys: [const { String::new() }; SLOTS],
    theme: 0,
    widget_theme: WidgetTheme::Live,
    widget_accent: None,
    language: String::new(),
    history: true,
    remember_queries: false,
    commands: true,
    menu_icon: true,
    compact: true,
    files: true,
    clipboard: false,
    clipboard_save: false,
    clipboard_paste: false,
    clipboard_paused: false,
    drag: true,
    position: PLACE,
    windows: true,
    updates: crate::update::DOWNLOAD,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Profile {
    Standard,
    Test,
    Preview,
}

impl Profile {
    fn folder(self) -> &'static str {
        match self {
            Self::Standard => "Vela",
            Self::Test => "Vela Test",
            Self::Preview => "Vela Preview",
        }
    }
}

static CONFIG: RwLock<Config> = RwLock::new(DEFAULT);
static PROFILE: OnceLock<Profile> = OnceLock::new();
static READ_FAILED: AtomicBool = AtomicBool::new(false);
static SAVE_FAILED: AtomicBool = AtomicBool::new(false);

pub fn test_instance() -> bool {
    PROFILE.get() == Some(&Profile::Test)
}

// Keep screenshot generation isolated even when the preview window is visible.
pub fn preview() -> bool {
    PROFILE.get() == Some(&Profile::Preview)
}

pub fn name() -> &'static str {
    if test_instance() { "Vela Test" } else { "Vela" }
}

pub fn dir() -> PathBuf {
    home().join("Library/Application Support").join(PROFILE.get().copied().unwrap_or(Profile::Standard).folder())
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

pub fn get() -> RwLockReadGuard<'static, Config> {
    CONFIG.read().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn load(profile: Profile) {
    PROFILE.set(profile).expect("instance already selected");
    let (config, failed) = from_settings(std::fs::read_to_string(dir().join("settings")), test_instance());
    READ_FAILED.store(failed, Ordering::Relaxed);
    adjust(|current| *current = config);
}

fn from_settings(settings: io::Result<String>, test: bool) -> (Config, bool) {
    match settings {
        Ok(text) => (parse(&text, test), false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (parse("", test), false),
        // A read error must not turn learning, Spotlight, global window
        // shortcuts or automatic network requests back on.
        Err(_) => (Config { history: false, files: false, windows: false, updates: 0, ..parse("", test) }, true),
    }
}

fn parse(settings: &str, test: bool) -> Config {
    let mut config = DEFAULT;
    let (mut legacy_history, mut remember_queries) = (false, None);
    let (mut save_clips, mut paste_clips, mut pause_clips) = (None, None, None);
    config.hotkeys[LAUNCHER] = "alt+space".into();
    if test {
        config.windows = false;
    } else {
        config.hotkeys[CLIPBOARD] = "ctrl+alt+v".into();
        for (slot, control) in config.hotkeys[WINDOWS..].iter_mut().zip(CONTROLS) {
            *slot = control.hotkey.into();
        }
    }
    for line in settings.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        let on = value == "yes";
        match key.trim() {
            "hotkey" if !test => config.hotkeys[LAUNCHER] = value.into(),
            "theme" => config.theme = THEMES.iter().position(|theme| *theme == value).unwrap_or(0) as u8,
            "widget_theme" => config.widget_theme = WidgetTheme::ALL.into_iter().find(|t| t.key() == value).unwrap_or(WidgetTheme::Live),
            "widget_accent" => config.widget_accent = WidgetAccent::parse(value),
            "language" => config.language = value.into(),
            "history" => {
                config.history = on;
                legacy_history = matches!(value, "yes" | "no");
            }
            "remember_queries" => remember_queries = Some(on),
            "commands" => config.commands = on,
            "menu_icon" => config.menu_icon = on,
            "compact" => config.compact = on,
            "files" => config.files = on,
            "clipboard" => config.clipboard = on,
            "clipboard_save" => save_clips = Some(on),
            "clipboard_paste" => paste_clips = Some(on),
            "clipboard_paused" => pause_clips = Some(on),
            "clipboard_hotkey" => config.hotkeys[CLIPBOARD] = value.into(),
            "drag" => config.drag = on,
            "position" => {
                let part = |text: &str| text.trim().parse::<f64>().ok().filter(|part| (0.0..=1.0).contains(part));
                config.position = value.split_once(',').and_then(|(across, up)| Some((part(across)?, part(up)?))).unwrap_or(PLACE);
            }
            "windows" => config.windows = on,
            "updates" => config.updates = crate::update::MODES.iter().position(|mode| *mode == value).map_or(crate::update::DOWNLOAD, |mode| mode as u8),
            key => {
                if let Some(at) = key.strip_prefix("window_").and_then(|id| CONTROLS.iter().position(|control| control.id == id)) {
                    config.hotkeys[WINDOWS + at] = value.into();
                }
            }
        }
    }
    // Older installations had one preference for both ranking and recall.
    // Preserve that choice, including when learning is temporarily paused.
    config.remember_queries = remember_queries.unwrap_or(legacy_history);
    // Older versions saved copies and pasted on Return when permitted.
    // A new installation opts in to these features separately.
    let legacy = save_clips.is_none() && paste_clips.is_none() && pause_clips.is_none();
    config.clipboard_save = config.clipboard && save_clips.unwrap_or(legacy);
    config.clipboard_paste = config.clipboard && paste_clips.unwrap_or(legacy);
    config.clipboard_paused = config.clipboard && pause_clips.unwrap_or(false);
    config
}

pub fn adjust(change: impl FnOnce(&mut Config)) {
    change(&mut CONFIG.write().unwrap_or_else(std::sync::PoisonError::into_inner));
}

pub fn update(change: impl FnOnce(&mut Config)) {
    adjust(change);
    save();
}

pub fn save() {
    // Keep an unreadable file intact even if the user moves the panel.
    if read_failed() {
        return;
    }
    let text = serialize(&get());
    let result = crate::storage::replace(&dir().join("settings"), |out| out.write_all(text.as_bytes()));
    SAVE_FAILED.store(result.is_err(), Ordering::Relaxed);
}

pub fn read_failed() -> bool {
    READ_FAILED.load(Ordering::Relaxed)
}

pub fn save_failed() -> bool {
    read_failed() || SAVE_FAILED.load(Ordering::Relaxed)
}

fn serialize(config: &Config) -> String {
    let yes_no = |on: bool| if on { "yes" } else { "no" };
    let mut text = format!(
        "hotkey = {}\ntheme = {}\nwidget_theme = {}\nwidget_accent = {}\nlanguage = {}\nhistory = {}\nremember_queries = {}\ncommands = {}\nmenu_icon = {}\ncompact = {}\nfiles = {}\nclipboard = {}\nclipboard_save = {}\nclipboard_paste = {}\nclipboard_paused = {}\nclipboard_hotkey = {}\ndrag = {}\nposition = {:.4},{:.4}\nwindows = {}\nupdates = {}\n",
        config.hotkeys[LAUNCHER],
        THEMES[config.theme.min(2) as usize],
        config.widget_theme.key(),
        config.widget_accent.map_or_else(|| "auto".into(), WidgetAccent::key),
        config.language,
        yes_no(config.history),
        yes_no(config.remember_queries),
        yes_no(config.commands),
        yes_no(config.menu_icon),
        yes_no(config.compact),
        yes_no(config.files),
        yes_no(config.clipboard),
        yes_no(config.clipboard_save),
        yes_no(config.clipboard_paste),
        yes_no(config.clipboard_paused),
        config.hotkeys[CLIPBOARD],
        yes_no(config.drag),
        config.position.0,
        config.position.1,
        yes_no(config.windows),
        crate::update::MODES[config.updates.min(crate::update::INSTALL) as usize],
    );
    for (control, hotkey) in CONTROLS.iter().zip(&config.hotkeys[WINDOWS..]) {
        text.push_str(&format!("window_{} = {hotkey}\n", control.id));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_themes_are_independent_of_the_launcher() {
        for theme in WidgetTheme::ALL {
            for accent in [None, Some(WidgetAccent::Preset(0)), Some(WidgetAccent::Preset(5)), Some(WidgetAccent::Custom(0x0000ab))] {
                let saved = serialize(&Config { widget_theme: theme, widget_accent: accent, theme: 2, ..parse("", false) });
                let config = parse(&saved, false);
                assert_eq!((config.widget_theme, config.widget_accent, config.theme), (theme, accent, 2));
            }
        }
        let unknown = parse("widget_theme = missing\nwidget_accent = missing", false);
        assert_eq!((unknown.widget_theme, unknown.widget_accent), (WidgetTheme::Live, None));
    }

    #[test]
    fn unreadable_preferences_use_a_private_session_without_changing_new_install_defaults() {
        for error in [io::ErrorKind::PermissionDenied, io::ErrorKind::InvalidData, io::ErrorKind::Other] {
            let (config, failed) = from_settings(Err(error.into()), false);
            assert!(failed);
            assert!(!config.history && !config.remember_queries && !config.files && !config.windows);
            assert!(!config.recording() && !config.clipboard_save && !config.clipboard_paste);
            assert!(config.updates < crate::update::CHECK);
        }
        let (new, failed) = from_settings(Err(io::ErrorKind::NotFound.into()), false);
        assert!(!failed);
        assert_eq!(serialize(&new), serialize(&parse("", false)));
    }

    #[test]
    fn new_profiles_rank_without_recording_text_and_existing_profiles_keep_recall() {
        for (settings, expected) in [
            ("", (true, false)),
            ("history = yes", (true, true)),
            ("history = no", (false, true)),
            ("history = no\nremember_queries = no", (false, false)),
            ("remember_queries = no\nhistory = yes", (true, false)),
            ("history = yes\nremember_queries = unknown", (true, false)),
        ] {
            let config = parse(settings, false);
            for value in [&config, &parse(&serialize(&config), false)] {
                assert_eq!((value.history, value.remember_queries), expected);
            }
        }
    }

    #[test]
    fn clipboard_is_opt_in_and_preserves_legacy_choices() {
        for (settings, expected) in [
            ("", (false, false, false)),
            ("clipboard = no\nclipboard_save = yes\nclipboard_paused = yes", (false, false, false)),
            ("clipboard = yes", (true, true, false)),
            ("clipboard = yes\nclipboard_paste = yes", (true, false, false)),
            ("clipboard = yes\nclipboard_save = no\nclipboard_paused = yes", (true, false, true)),
            ("clipboard_save = yes\nclipboard = yes", (true, true, false)),
            ("clipboard = yes\nclipboard_save = invalid", (true, false, false)),
        ] {
            let config = parse(settings, false);
            for value in [&config, &parse(&serialize(&config), false)] {
                assert_eq!((value.clipboard, value.clipboard_save, value.clipboard_paused), expected);
            }
        }
    }

    #[test]
    fn clipboard_pasting_is_independent_of_storage_and_window_access() {
        for (settings, paste) in [
            ("windows = yes", false),
            ("clipboard = yes", true),
            ("clipboard = yes\nclipboard_save = yes", false),
            ("clipboard = yes\nclipboard_save = no\nclipboard_paste = yes", true),
            ("clipboard = no\nclipboard_paste = yes", false),
            ("clipboard = yes\nclipboard_paste = no\nwindows = yes", false),
        ] {
            let config = parse(settings, false);
            assert_eq!(config.clipboard_paste, paste);
            assert_eq!(parse(&serialize(&config), false).clipboard_paste, paste);
        }
    }

    #[test]
    fn test_instance_keeps_option_space_and_leaves_other_shortcuts_free() {
        let settings = "hotkey = cmd+space\n";
        let test = parse(settings, true);
        assert_eq!(test.hotkeys[LAUNCHER], "alt+space");
        assert!(test.hotkeys[CLIPBOARD..].iter().all(String::is_empty));
        assert!(!test.clipboard && !test.windows);

        let regular = parse(settings, false);
        assert_eq!(regular.hotkeys[LAUNCHER], "cmd+space");
        assert_eq!(regular.hotkeys[CLIPBOARD], "ctrl+alt+v");
    }
}
