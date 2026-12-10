//! What can be launched: installed apps plus a few system commands, ranked by
//! fuzzy score and by how often each one was launched before.

use crate::{config, windows};
use crate::fuzzy::{self, MAX_KEY};
use crate::lang::{self, t};
use crate::learn::{self, Learned};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSArray, NSDictionary, NSFileManager, NSString};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Most results a search returns.
const LIMIT: usize = 50;

pub struct Command {
    pub name: &'static str, // in English: shown translated, matched in every language
    pub symbol: &'static str, // SF Symbol shown as the icon, in white
    pub color: u32,         // of the rounded square behind it
    pub action: Action,
}

pub enum Action {
    Shell(&'static [&'static str]),
    Settings,
    Quit,
    Clipboard,       // shows the clipboard history
    Toggle(Setting), // switches one of Vela's settings on or off
    Theme(u8),       // 0 follows the system, 1 light, 2 dark
    Center,          // puts the launcher back where it is by default
    Window(usize),   // one of `windows::CONTROLS`, done to the window in front
    Update,          // looks for a newer version of Vela
}

/// The settings that are either on or off.
#[derive(Clone, Copy, PartialEq)]
pub enum Setting {
    Compact,
    Files,
    Clipboard,
    MenuIcon,
    Login,
    Commands,
    History,
    Drag,
    Windows,
}

/// The colors macOS gives its own icons of this kind.
const GRAY: u32 = 0x8e8e93;
const GRAPHITE: u32 = 0x48484a;
const BLUE: u32 = 0x0a84ff;
const INDIGO: u32 = 0x5e5ce6;
const PURPLE: u32 = 0xaf52de;
const TEAL: u32 = 0x30b0c7;
const GREEN: u32 = 0x34c759;
const YELLOW: u32 = 0xffb30f;
const ORANGE: u32 = 0xff9500;
const RED: u32 = 0xff3b30;

const fn command(name: &'static str, symbol: &'static str, color: u32, action: Action) -> Command {
    Command { name, symbol, color, action }
}

/// The command for one of the window controls.
const fn window(at: usize) -> Command {
    let control = &windows::CONTROLS[at];
    command(control.name, control.symbol, control.color, Action::Window(at))
}

/// Restart, shut down and log out go through loginwindow, which shows the
/// system's own confirmation dialog first.
pub static COMMANDS: &[Command] = &[
    command("Settings", "gearshape.fill", GRAY, Action::Settings),
    command("Quit", "", 0, Action::Quit), // shown with Vela's own icon, which says what quits
    command("Clipboard History", "doc.on.clipboard.fill", ORANGE, Action::Clipboard),
    command("Compact mode", "rectangle.compress.vertical", INDIGO, Action::Toggle(Setting::Compact)),
    command("Search files and folders", "doc.text.magnifyingglass", BLUE, Action::Toggle(Setting::Files)),
    command("Keep clipboard history", "list.clipboard.fill", ORANGE, Action::Toggle(Setting::Clipboard)),
    command("Show icon in the menu bar", "menubar.rectangle", GRAY, Action::Toggle(Setting::MenuIcon)),
    command("Open at login", "arrow.right.to.line", GREEN, Action::Toggle(Setting::Login)),
    command("Show system commands", "command", GRAPHITE, Action::Toggle(Setting::Commands)),
    command("Learn from what I open", "sparkles", PURPLE, Action::Toggle(Setting::History)),
    command("Move by dragging", "arrow.up.and.down.and.arrow.left.and.right", TEAL, Action::Toggle(Setting::Drag)),
    command("Reset position", "scope", TEAL, Action::Center),
    command("Check for Updates", "arrow.triangle.2.circlepath", GREEN, Action::Update),
    command("Window controls", "macwindow", BLUE, Action::Toggle(Setting::Windows)),
    window(0),
    window(1),
    window(2),
    window(3),
    window(4),
    window(5),
    window(6),
    window(7),
    window(8),
    window(9),
    command("Automatic", "circle.lefthalf.filled", GRAY, Action::Theme(0)),
    command("Light", "sun.max.fill", YELLOW, Action::Theme(1)),
    command("Dark", "moon.fill", INDIGO, Action::Theme(2)),
    command("Sleep", "moon.zzz.fill", INDIGO, Action::Shell(&["pmset", "sleepnow"])),
    command("Turn Display Off", "display", BLUE, Action::Shell(&["pmset", "displaysleepnow"])),
    command("Restart", "restart", ORANGE, Action::Shell(&["osascript", "-e", "tell app \"loginwindow\" to «event aevtrrst»"])),
    command("Shut Down", "power", RED, Action::Shell(&["osascript", "-e", "tell app \"loginwindow\" to «event aevtrsdn»"])),
    command("Log Out", "rectangle.portrait.and.arrow.right.fill", GRAY, Action::Shell(&["osascript", "-e", "tell app \"loginwindow\" to «event aevtlogo»"])),
    command("Empty Trash", "trash.fill", GRAY, Action::Shell(&["osascript", "-e", "tell app \"Finder\" to empty trash"])),
    command(
        "Toggle Dark Mode",
        "circle.lefthalf.filled",
        GRAPHITE,
        Action::Shell(&["osascript", "-e", "tell app \"System Events\" to tell appearance preferences to set dark mode to not dark mode"]),
    ),
];

pub enum Kind {
    App(String), // bundle path
    Command(&'static Command),
    Pane { id: String, path: String }, // a page of System Settings: what opens it, and where its icon is
    File(String),                      // a file or folder that was opened through Vela before: its path
}

/// A spelling an entry is found by: its name in one language, or another name it goes by.
struct Key {
    text: Box<[u8]>,
    mask: u64,
    bounds: u64,
}

pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub heat: f64, // how much and how recently it was opened, see `learn`
    warm: i32,     // the points that is worth in a search
    mask: u64, // the letters of all its spellings together: most entries are ruled out by this alone
    keys: Vec<Key>,
}

impl Entry {
    /// `aliases` are matched too but not shown: the name in other languages,
    /// the name of an app's file.
    pub fn new(name: String, aliases: &[String], kind: Kind) -> Entry {
        let mut keys: Vec<Key> = Vec::new();
        for (text, bounds) in std::iter::once(&name).chain(aliases).map(|name| key(name)) {
            if !text.is_empty() && keys.iter().all(|known| known.text != text) {
                keys.push(Key { mask: fuzzy::mask(&text), text, bounds });
            }
        }
        Entry { mask: keys.iter().fold(0, |all, key| all | key.mask), keys, name, kind, heat: f64::NEG_INFINITY, warm: 0 }
    }

    /// Stable identity in the usage file.
    fn id(&self) -> &str {
        match &self.kind {
            Kind::App(path) => path,
            Kind::Command(c) => c.name,
            Kind::Pane { id, .. } => id,
            Kind::File(path) => path,
        }
    }

    /// How well `needle` matches the best of the entry's spellings. Letters found in one piece
    /// count for more than the same letters picked from several words: "einst" means
    /// "Systemeinstellungen" rather than "Dienstprogramm für Erweiterungssteckplätze".
    fn score(&self, needle: &[u8], want: u64) -> Option<i32> {
        if want & !self.mask != 0 {
            return None;
        }
        let whole = |key: &Key| if key.text.windows(needle.len()).any(|part| part == needle) { 8 * needle.len() as i32 } else { 0 };
        self.keys.iter().filter(|key| want & !key.mask == 0).filter_map(|key| Some(fuzzy::score(needle, &key.text, key.bounds)? + whole(key))).max()
    }

    /// As `score`, but only for a spelling that has `needle` nearly in one piece from the start
    /// of a word, with at most one letter in between: what is left of a mistyped name, not
    /// letters that merely occur in that order ("rchnung" in "Erscheinungsbild").
    fn close(&self, needle: &[u8], want: u64) -> Option<i32> {
        let enough = 32 * needle.len() as i32 - 15; // see the points in `fuzzy`
        let near = |key: &&Key| fuzzy::score(needle, &key.text, key.bounds).is_some_and(|score| score + key.text.len() as i32 >= enough);
        self.keys.iter().filter(|key| want & !key.mask == 0).filter(near).count().gt(&0).then(|| self.score(needle, want)).flatten()
    }
}

/// A letter as it is matched: lowercase and without its accent, so that "uber" finds
/// "Über" and "cafe" finds "Café". Marks that only guide line breaks are dropped.
fn fold(c: char, out: &mut Vec<u8>) {
    for c in c.to_lowercase() {
        let plain = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ą' => "a",
            'ç' | 'ć' | 'č' => "c",
            'è' | 'é' | 'ê' | 'ë' | 'ę' => "e",
            'ì' | 'í' | 'î' | 'ï' => "i",
            'ñ' | 'ń' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => "o",
            'ù' | 'ú' | 'û' | 'ü' => "u",
            'ý' | 'ÿ' => "y",
            'ś' | 'š' => "s",
            'ź' | 'ż' | 'ž' => "z",
            'ł' => "l",
            'ß' => "ss",
            'æ' => "ae",
            'œ' => "oe",
            '\u{ad}' => "",
            '\u{300}'..='\u{36f}' => "", // an accent that is a letter of its own: "é" written as "e" and "´"
            '\u{2010}' | '\u{2011}' => "-",
            '\u{a0}' => " ",
            _ => {
                out.extend(c.encode_utf8(&mut [0; 4]).bytes());
                continue;
            }
        };
        out.extend(plain.bytes());
    }
}

/// Match key for `name` and a bitmask of its word starts.
pub fn key(name: &str) -> (Box<[u8]>, u64) {
    let (mut key, mut bounds, mut prev) = (Vec::with_capacity(name.len()), 0u64, ' ');
    for c in name.chars() {
        if key.len() >= MAX_KEY {
            break;
        }
        if c.is_alphanumeric() && !prev.is_alphanumeric() || c.is_uppercase() && prev.is_lowercase() {
            bounds |= 1 << key.len();
        }
        fold(c, &mut key);
        if !('\u{300}'..='\u{36f}').contains(&c) {
            prev = c; // an accent on its own belongs to the letter before it
        }
    }
    key.truncate(MAX_KEY);
    (key.into(), bounds)
}

/// A name as it is shown: without the marks that only say where a line may break.
fn clean(name: &str) -> String {
    name.chars().filter(|c| *c != '\u{ad}').map(|c| if c == '\u{a0}' { ' ' } else { c }).collect()
}

/// An app or a page of System Settings on disk, asked for its names.
struct Bundle(Retained<AnyObject>);

impl Bundle {
    fn open(path: &str) -> Option<Bundle> {
        // SAFETY: NSBundle's constructor, which returns nil for what is no bundle.
        let bundle: Option<Retained<AnyObject>> = unsafe { msg_send![class!(NSBundle), bundleWithPath: &*NSString::from_str(path)] };
        bundle.map(Bundle)
    }

    /// The bundle's name in `language` ("de", "pt-BR"), if it has one in just that language.
    /// macOS 15.4 and later can tell; before that, nothing is returned.
    fn name(&self, language: &str) -> Option<String> {
        let (missing, table, languages) = (NSString::from_str("\u{1}"), NSString::from_str("InfoPlist"), NSArray::from_retained_slice(&[NSString::from_str(language)]));
        // SAFETY: the method is only called where it exists, with the argument types of its declaration.
        unsafe {
            let known: bool = msg_send![&self.0, respondsToSelector: sel!(localizedStringForKey:value:table:localizations:)];
            ["CFBundleDisplayName", "CFBundleName"].iter().filter(|_| known).find_map(|key| {
                let name: Retained<NSString> = msg_send![&self.0, localizedStringForKey: &*NSString::from_str(key), value: &*missing, table: &*table, localizations: &*languages];
                Some(clean(&name.to_string())).filter(|name| !name.is_empty() && name != "\u{1}")
            })
        }
    }

    /// A text from the bundle's Info.plist, or from the dictionary under `inside` there.
    fn info(&self, inside: Option<&str>, key: &str) -> Option<String> {
        // SAFETY: both calls return an object or nil; what is no dictionary or no string is not used.
        unsafe {
            let key = NSString::from_str(key);
            let value: Option<Retained<AnyObject>> = match inside {
                None => msg_send![&self.0, objectForInfoDictionaryKey: &*key],
                Some(inside) => {
                    let inside: Option<Retained<AnyObject>> = msg_send![&self.0, objectForInfoDictionaryKey: &*NSString::from_str(inside)];
                    let inside = inside?.downcast::<NSDictionary>().ok()?;
                    msg_send![&inside, objectForKey: &*key]
                }
            };
            Some(value?.downcast::<NSString>().ok()?.to_string())
        }
    }
}

/// Pages of System Settings that exist as files but not for the user, or only on other hardware.
const NO_PANES: [&str; 11] = ["ClassKit", "Classroom", "Coverage", "FollowUp", "Headphone", "Home.Privacy", "CD-DVD", "Touch-Settings", "SecurityImprovements", "Profiles", "Family"];

/// A page of System Settings: its name, the other names it is found by, what opens it and its file.
type Pane = (String, Vec<String>, String, String);

/// The pages of System Settings, named in the languages `spoken`. They are read from
/// disk once per language: there are a few hundred extensions to look through.
fn panes(spoken: &[String]) -> Vec<Pane> {
    static KNOWN: Mutex<Option<(String, Vec<Pane>)>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, panes)) = known.as_ref().filter(|known| known.0 == spoken.join(",")) {
        return panes.clone();
    }
    let mut panes = Vec::new();
    for file in fs::read_dir("/System/Library/ExtensionKit/Extensions").into_iter().flatten().flatten() {
        let path = file.path();
        let Some(bundle) = path.to_str().filter(|path| path.ends_with(".appex")).and_then(Bundle::open) else { continue };
        let page = bundle.info(Some("EXAppExtensionAttributes"), "EXExtensionPointIdentifier").is_some_and(|point| point == "com.apple.Settings.extension.ui");
        let Some(id) = bundle.info(None, "CFBundleIdentifier").filter(|id| page && !NO_PANES.iter().any(|no| id.contains(no))) else { continue };
        let mut names: Vec<String> = if id.contains("Battery") {
            // The one page whose file does not carry its name.
            vec![t("Battery").to_string(), "Battery".to_string()]
        } else {
            spoken.iter().filter_map(|language| bundle.name(language)).collect()
        };
        // In English the name is often only in the Info.plist, next to names that were never meant to be read.
        let plain = bundle.info(None, "CFBundleDisplayName").filter(|name| !["Extension", "Settings", "Preferences", "_"].iter().any(|odd| name.contains(odd)));
        names.extend(plain.map(|name| clean(&name)));
        if !names.is_empty() {
            panes.push((names.remove(0), names, id, path.to_string_lossy().into_owned()));
        }
    }
    *known = Some((spoken.join(","), panes.clone()));
    panes
}

/// A command's name in every language Vela speaks, in the order of `lang::LANGUAGES`.
fn titles(command: &Command) -> Vec<String> {
    let names = lang::every(command.name);
    match command.action {
        Action::Theme(_) => lang::every("Theme").iter().zip(names).map(|(theme, name)| format!("{theme}: {name}")).collect(),
        _ => names.into_iter().map(String::from).collect(),
    }
}

fn mtime(dir: &Path) -> Option<SystemTime> {
    fs::metadata(dir).ok()?.modified().ok()
}

fn scan(dir: PathBuf, depth: u8, apps: &mut Vec<PathBuf>, dirs: &mut Vec<(PathBuf, Option<SystemTime>)>) {
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "app") {
            apps.push(path);
        } else if depth > 0 && entry.file_type().is_ok_and(|t| t.is_dir()) && !entry.file_name().as_encoded_bytes().starts_with(b".") {
            scan(path, depth - 1, apps, dirs);
        }
    }
    dirs.push((dir.clone(), mtime(&dir)));
}

pub struct Index {
    pub entries: Vec<Entry>,
    pub system: String, // what System Settings is called here
    dirs: Vec<(PathBuf, Option<SystemTime>)>, // every scanned folder and its mtime
    learned: Learned,                         // what past use taught
    pub taste: Arc<HashMap<String, f32>>,     // kinds of files the user opens, by extension: points for more of the kind
    picks: Vec<(Box<[u8]>, u32, f32)>,        // typed text, the entry opened for it, how many times that still counts for
}

impl Index {
    pub fn with(mut entries: Vec<Entry>) -> Index {
        entries.sort_by(|a, b| a.keys.first().map(|key| &key.text).cmp(&b.keys.first().map(|key| &key.text)));
        Index { entries, system: String::new(), dirs: Vec::new(), learned: Learned::default(), taste: Arc::default(), picks: Vec::new() }
    }

    /// Scans the application folders and merges in what was learned.
    pub fn load() -> Index {
        // Whatever the system hands out for a moment on the way is given back at the end.
        objc2::rc::autoreleasepool(|_| Index::read())
    }

    fn read() -> Index {
        let config = config::get().clone();
        // The pages of System Settings take as long to read as all the apps: both at once.
        let spoken = lang::spoken();
        let pages = {
            let spoken = spoken.clone();
            std::thread::spawn(move || objc2::rc::autoreleasepool(|_| panes(&spoken)))
        };
        let home = config::home();
        let (mut apps, mut dirs) = (vec![PathBuf::from("/System/Library/CoreServices/Finder.app")], Vec::new());
        for root in ["/Applications", "/System/Applications", "/System/Library/CoreServices/Applications"] {
            scan(root.into(), 2, &mut apps, &mut dirs);
        }
        scan(home.join("Applications"), 2, &mut apps, &mut dirs);

        let files = NSFileManager::defaultManager();
        let offered = |command: &&Command| match command.action {
            Action::Shell(_) => config.commands,
            Action::Clipboard => config.clipboard,
            Action::Window(_) => config.windows,
            Action::Update => crate::update::ENABLED,
            _ => true,
        };
        let mut entries = Vec::new();
        for command in COMMANDS.iter().filter(offered) {
            // A command is found by its name in each language the user may type, not in all thirteen:
            // every further spelling also matches letters that were meant for something else.
            let all = titles(command);
            let mut names: Vec<String> = spoken.iter().filter_map(|language| lang::position(language)).map(|at| all[at].clone()).collect();
            // Vela's own commands do not carry its name, but are found by it; nor does every
            // window control say that it is one.
            match command.action {
                Action::Shell(_) => {}
                Action::Window(_) => names.extend(spoken.iter().filter_map(|language| lang::position(language)).map(|at| format!("{} {}", lang::every("Windows")[at], all[at]))),
                _ => names.push(format!("Vela {}", all[0])),
            }
            entries.push(Entry::new(names[0].clone(), &names, Kind::Command(command)));
        }
        for app in apps {
            let (Some(path), Some(stem)) = (app.to_str(), app.file_stem().and_then(|s| s.to_str())) else { continue };
            // The app's name in each language the user may type it in, the one in use first. An app
            // that has none in that language goes by what Finder shows, or in English by its file's name.
            let bundle = Bundle::open(path);
            let mut names: Vec<Option<String>> = spoken.iter().map(|language| bundle.as_ref()?.name(language)).collect();
            let name = names.remove(0).unwrap_or_else(|| {
                let shown = files.displayNameAtPath(&NSString::from_str(path)).to_string();
                if spoken[0] == "en" { stem.to_string() } else { clean(shown.strip_suffix(".app").unwrap_or(&shown)) }
            });
            let aliases: Vec<String> = names.into_iter().flatten().chain([stem.to_string()]).collect();
            entries.push(Entry::new(name, &aliases, Kind::App(path.into())));
        }
        let system = Bundle::open("/System/Applications/System Settings.app").and_then(|bundle| bundle.name(&spoken[0])).unwrap_or_else(|| "System Settings".into());
        for (name, aliases, id, path) in pages.join().unwrap_or_default() {
            entries.push(Entry::new(name, &aliases, Kind::Pane { id, path }));
        }
        // A file opened through Vela before is found like an app from then on: at once, by a
        // few of its letters, and first for what was typed to find it.
        let learned = Learned::load();
        // Files that are gone are left out; of those Vela may not look at, that cannot be known.
        crate::access::look_for_disk();
        for path in learned.files.keys().filter(|path| crate::access::guarded(path) || Path::new(path).exists()) {
            if let Some(name) = Path::new(path).file_name().and_then(|name| name.to_str()) {
                entries.push(Entry::new(name.to_string(), &[], Kind::File(path.clone())));
            }
        }
        let mut index = Index { dirs, system, learned, ..Index::with(entries) };
        index.tune();
        index
    }

    /// Works out what the learned numbers are worth today. They fade over weeks, so
    /// doing this at launch and after each use is often enough.
    fn tune(&mut self) {
        let now = learn::now();
        for entry in &mut self.entries {
            let heats = if matches!(entry.kind, Kind::File(_)) { &self.learned.files } else { &self.learned.used };
            entry.heat = heats.get(entry.id()).copied().unwrap_or(f64::NEG_INFINITY);
            // 8 points for the first use, 8 more for each doubling.
            entry.warm = (8.0 * (1.0 + learn::worth(entry.heat, now)).log2()) as i32;
        }
        // 12 points for a kind of file opened once, 12 more for each doubling, up to 40.
        self.taste = Arc::new(self.learned.kinds.iter().map(|(kind, heat)| (kind.clone(), (12.0 * (1.0 + learn::worth(*heat, now)).log2()).min(40.0) as f32)).collect());
        let at: HashMap<&str, u32> = self.entries.iter().enumerate().map(|(i, entry)| (entry.id(), i as u32)).collect();
        self.picks = self.learned.picks.iter().filter_map(|(query, id, heat)| Some((query.as_bytes().into(), *at.get(id.as_str())?, learn::worth(*heat, now) as f32))).collect();
    }

    /// What was searched for lately, the latest last.
    pub fn searched(&self) -> &[String] {
        &self.learned.queries
    }

    /// True when an application folder changed since the scan.
    pub fn stale(&self) -> bool {
        self.dirs.iter().any(|(dir, seen)| mtime(dir) != *seen)
    }

    /// Fills `out` with `(score, entry index)`, best first. An empty query lists
    /// everything, what is used most and most recently first.
    ///
    /// A score is how well the letters match, plus a little for how much the entry is
    /// used, plus a lot if it was opened for this same text before. That last part is
    /// what makes typing "s" mean the one thing the user means by it.
    pub fn search(&self, query: &str, out: &mut Vec<(i32, u32)>) {
        out.clear();
        let mut needle = Vec::new();
        query.trim().chars().for_each(|c| fold(c, &mut needle));
        if needle.is_empty() {
            let now = learn::now();
            out.extend(self.entries.iter().enumerate().map(|(i, e)| ((learn::worth(e.heat, now) * 1e4).min(1e9) as i32, i as u32)));
        } else {
            let want = fuzzy::mask(&needle);
            out.extend(self.entries.iter().enumerate().filter_map(|(i, e)| Some((e.score(&needle, want)? + e.warm, i as u32))));
        }
        // No name is longer than `MAX_KEY`, so no text much longer than that is one with a letter wrong.
        if out.is_empty() && (4..=MAX_KEY + 1).contains(&needle.len()) {
            // Nothing matches: perhaps a letter is wrong, doubled or swapped with its neighbor.
            // Leaving out each letter in turn finds what was meant in all three cases.
            let without: Vec<Vec<u8>> = (0..needle.len()).map(|at| [&needle[..at], &needle[at + 1..]].concat()).collect();
            let without: Vec<(&[u8], u64)> = without.iter().map(|needle| (needle.as_slice(), fuzzy::mask(needle))).collect();
            for (i, e) in self.entries.iter().enumerate() {
                if let Some(score) = without.iter().filter_map(|(needle, want)| e.close(needle, *want)).max() {
                    out.push((score - 30 + e.warm, i as u32));
                }
            }
        }
        // What was opened before for this text, or for one that begins like it or that it begins
        // like: "saf" teaches "s", "sa" and "safa" too, the less the more they differ in length.
        let mut picked: Vec<(u32, f32, bool)> = Vec::new();
        for (query, entry, worth) in self.picks.iter().filter(|_| !needle.is_empty()) {
            let (short, long) = if query.len() <= needle.len() { (&query[..], &needle[..]) } else { (&needle[..], &query[..]) };
            if long.starts_with(short) {
                let (worth, typed_before) = (worth * short.len() as f32 / long.len() as f32, needle.len() <= query.len());
                match picked.iter_mut().find(|pick| pick.0 == *entry) {
                    Some(pick) => (pick.1, pick.2) = (pick.1 + worth, pick.2 || typed_before),
                    None => picked.push((*entry, worth, typed_before)),
                }
            }
        }
        for (entry, worth, typed_before) in picked {
            // One pick outweighs any difference in how well the letters match; further picks add less and less.
            let points = (120.0 * (1.0 + 3.0 * worth).log2()) as i32;
            match out.iter_mut().find(|hit| hit.1 == entry) {
                Some(hit) => hit.0 += points,
                // Opened for just these letters before, it is offered even if its name does not have
                // them: that is how a habitual typo, or a word of the user's own, comes to work.
                None if typed_before => out.push((points + self.entries[entry as usize].warm, entry)),
                None => {}
            }
        }
        let best_first = |a: &(i32, u32), b: &(i32, u32)| b.0.cmp(&a.0).then(a.1.cmp(&b.1));
        if out.len() > LIMIT {
            out.select_nth_unstable_by(LIMIT, best_first);
            out.truncate(LIMIT);
        }
        out.sort_unstable_by(best_first);
    }

    /// Notes that entry `i` was opened for the typed `query`, and learns from it.
    pub fn used(&mut self, i: usize, query: &str) {
        let (entry, mut needle) = (&self.entries[i], Vec::new());
        query.trim().chars().for_each(|c| fold(c, &mut needle));
        self.learned.note(entry.id(), matches!(entry.kind, Kind::File(_)), query, &String::from_utf8_lossy(&needle));
        self.tune();
    }

    /// The same for a file that Spotlight found. True if it became a new entry, the last one.
    pub fn opened(&mut self, path: &str, query: &str) -> bool {
        let known = self.entries.iter().position(|entry| matches!(&entry.kind, Kind::File(known) if known == path));
        let name = Path::new(path).file_name().and_then(|name| name.to_str()).filter(|_| known.is_none() && !self.learned.off);
        if let Some(name) = name {
            self.entries.push(Entry::new(name.to_string(), &[], Kind::File(path.to_string())));
        }
        if let Some(i) = known.or(name.map(|_| self.entries.len() - 1)) {
            self.used(i, query);
        }
        name.is_some()
    }
}

/// Deletes everything that was learned.
pub fn forget() {
    learn::forget();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Index {
        let app = |name: &str| Entry::new(name.to_string(), &[], Kind::App(format!("/Applications/{name}.app")));
        Index::with(["Safari", "Slack", "Spotify", "System Settings", "Mail", "Notes"].map(app).into())
    }

    fn first(index: &Index, query: &str) -> Option<String> {
        let mut hits = Vec::new();
        index.search(query, &mut hits);
        hits.first().map(|hit| index.entries[hit.1 as usize].name.clone())
    }

    fn named(index: &Index, name: &str) -> usize {
        index.entries.iter().position(|entry| entry.name == name).unwrap()
    }

    #[test]
    fn accents() {
        let app = |name: &str| Entry::new(name.to_string(), &[], Kind::App(format!("/Applications/{name}.app")));
        // "é" is one letter or an "e" with an accent after it: found the same, by either and by neither.
        let index = Index::with(["Cafe\u{301} Latte", "Über", "Notes"].map(app).into());
        for query in ["cafe", "café", "cafe\u{301}", "CAFÉ L"] {
            assert_eq!(first(&index, query).as_deref(), Some("Cafe\u{301} Latte"), "{query}");
        }
        assert_eq!(first(&index, "uber").as_deref(), Some("Über"));
        assert_eq!(first(&index, "u\u{308}ber").as_deref(), Some("Über"));
        assert_eq!(key("Cafe\u{301}s"), (b"cafes"[..].into(), 1)); // and the accent starts no word
    }

    #[test]
    fn learning() {
        let mut index = index();
        assert_eq!(first(&index, "s").as_deref(), Some("Slack")); // the shortest name, nothing else to go by
        // Picked once for "sp": first for that, for what leads up to it and for what follows.
        index.used(named(&index, "Spotify"), "Sp");
        assert_eq!(first(&index, "sp").as_deref(), Some("Spotify"));
        assert_eq!(first(&index, "s").as_deref(), Some("Spotify"));
        assert_eq!(first(&index, "spo").as_deref(), Some("Spotify"));
        // Picked for "s" itself, twice: that says more about "s" than a pick for "sp" does.
        index.used(named(&index, "Safari"), "s");
        index.used(named(&index, "Safari"), "s");
        assert_eq!(first(&index, "s").as_deref(), Some("Safari"));
        assert_eq!(first(&index, "sp").as_deref(), Some("Spotify"));
        // Other texts are not touched.
        assert_eq!(first(&index, "sy").as_deref(), Some("System Settings"));
        assert_eq!(first(&index, "no").as_deref(), Some("Notes"));
    }

    #[test]
    fn own_words() {
        let mut index = index();
        assert_eq!(first(&index, "brief"), None);
        assert_eq!(first(&index, "post"), None); // "pot" is in Spotify, but nobody mistypes Spotify that way
        assert_eq!(first(&index, "sytem").as_deref(), Some("System Settings"));
        assert_eq!(first(&index, "nottes").as_deref(), Some("Notes"));
        assert_eq!(first(&index, "salck").as_deref(), Some("Slack"));
        // Reached by a slip of the finger and opened: from then on the slip is a name for it.
        assert_eq!(first(&index, "mial").as_deref(), Some("Mail"));
        index.used(named(&index, "Mail"), "mial");
        index.used(named(&index, "Mail"), "brief");
        assert_eq!(first(&index, "brief").as_deref(), Some("Mail"));
        assert_eq!(first(&index, "br").as_deref(), Some("Mail"));
        assert_eq!(first(&index, "briefe"), None); // typed further than ever before, and no match
        // Use alone, without a text, counts a little: enough to win a tie.
        index.used(named(&index, "Spotify"), "");
        assert_eq!(first(&index, "s").as_deref(), Some("Spotify"));
        assert_eq!(first(&index, "").as_deref(), Some("Mail"));
    }

    #[test]
    fn opened_files() {
        let mut index = index();
        assert!(index.opened("/Users/me/Documents/Steuer 2026.pdf", "steu"));
        assert!(!index.opened("/Users/me/Documents/Steuer 2026.pdf", "steu"));
        assert_eq!(index.entries.len(), 7);
        assert_eq!(first(&index, "st").as_deref(), Some("Steuer 2026.pdf"));
        assert_eq!(first(&index, "2026").as_deref(), Some("Steuer 2026.pdf"));
        assert_eq!(index.searched(), ["Sp", "steu"].get(1..).unwrap());
    }

    #[test]
    fn mistyped() {
        let index = index();
        assert_eq!(first(&index, "safarii").as_deref(), Some("Safari")); // a letter doubled
        assert_eq!(first(&index, "sfaari").as_deref(), Some("Safari")); // two swapped
        // A text no name is as long as is not tried without each of its letters in turn: there
        // is nothing to find that way, and for a pasted file it would take all the memory there is.
        let began = std::time::Instant::now();
        assert_eq!(first(&index, &"lorem ipsum ".repeat(20_000)), None);
        assert!(began.elapsed().as_secs() < 5);
    }
}
