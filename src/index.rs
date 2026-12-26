use crate::{config, windows};
use crate::fuzzy::{self, MAX_KEY};
use crate::lang::{self, t};
use crate::learn::{self, Learned};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSArray, NSDictionary, NSFileManager, NSString, NSURL};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFBundleCopyInfoDictionaryForURL(bundle: &NSURL) -> *mut NSDictionary;
}

const LIMIT: usize = 50;

pub struct Command {
    pub key: &'static str,
    pub symbol: &'static str,
    pub color: u32,
    pub action: Action,
}

pub enum Action {
    Shell(&'static [&'static str]),
    Settings,
    Quit,
    Clipboard,
    Toggle(Setting),
    Theme(u8),
    Center,
    Window(usize),
    Update,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Setting {
    Compact,
    Files,
    Clipboard,
    ClipboardSave,
    ClipboardPaste,
    MenuIcon,
    Login,
    Commands,
    History,
    RememberQueries,
    Drag,
    Windows,
}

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

const fn command(key: &'static str, symbol: &'static str, color: u32, action: Action) -> Command {
    Command { key, symbol, color, action }
}

const fn window(at: usize) -> Command {
    let control = &windows::CONTROLS[at];
    command(control.key, control.symbol, control.color, Action::Window(at))
}

pub static COMMANDS: &[Command] = &[
    command("command.settings", "", 0, Action::Settings),
    command("command.quit", "", 0, Action::Quit),
    command("command.clipboard_history", "doc.on.clipboard.fill", ORANGE, Action::Clipboard),
    command("command.toggle.compact", "rectangle.compress.vertical", INDIGO, Action::Toggle(Setting::Compact)),
    command("command.toggle.files", "doc.text.magnifyingglass", BLUE, Action::Toggle(Setting::Files)),
    command("command.toggle.clipboard_history", "list.clipboard.fill", ORANGE, Action::Toggle(Setting::Clipboard)),
    command("command.toggle.menu_bar_icon", "menubar.rectangle", GRAY, Action::Toggle(Setting::MenuIcon)),
    command("settings.general.open_at_login", "arrow.right.to.line", GREEN, Action::Toggle(Setting::Login)),
    command("command.toggle.system_commands", "command", GRAPHITE, Action::Toggle(Setting::Commands)),
    command("settings.search.learn.title", "sparkles", PURPLE, Action::Toggle(Setting::History)),
    command("settings.appearance.drag.title", "arrow.up.and.down.and.arrow.left.and.right", TEAL, Action::Toggle(Setting::Drag)),
    command("settings.appearance.reset_position", "scope", TEAL, Action::Center),
    command("command.check_updates", "arrow.triangle.2.circlepath", GREEN, Action::Update),
    command("settings.windows.controls.title", "macwindow", BLUE, Action::Toggle(Setting::Windows)),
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
    window(10),
    window(11),
    command("theme.automatic", "circle.lefthalf.filled", GRAY, Action::Theme(0)),
    command("theme.light", "sun.max.fill", YELLOW, Action::Theme(1)),
    command("theme.dark", "moon.fill", INDIGO, Action::Theme(2)),
    command("command.system.sleep", "moon.zzz.fill", INDIGO, Action::Shell(&["pmset", "sleepnow"])),
    command("command.system.display_off", "display", BLUE, Action::Shell(&["pmset", "displaysleepnow"])),
    command("command.system.restart", "restart", ORANGE, Action::Shell(&["osascript", "-e", "tell app \"loginwindow\" to «event aevtrrst»"])),
    command("command.system.shut_down", "power", RED, Action::Shell(&["osascript", "-e", "tell app \"loginwindow\" to «event aevtrsdn»"])),
    command("command.system.log_out", "rectangle.portrait.and.arrow.right.fill", GRAY, Action::Shell(&["osascript", "-e", "tell app \"loginwindow\" to «event aevtlogo»"])),
    command("command.system.empty_trash", "trash.fill", GRAY, Action::Shell(&["osascript", "-e", "tell app \"Finder\" to empty trash"])),
    command(
        "command.system.toggle_dark_mode",
        "circle.lefthalf.filled",
        GRAPHITE,
        Action::Shell(&["osascript", "-e", "tell app \"System Events\" to tell appearance preferences to set dark mode to not dark mode"]),
    ),
];

pub enum Kind {
    App(String),
    Command(&'static Command),
    Pane { id: String, path: String },
    File(String),
}

struct Key {
    text: Box<[u8]>,
    mask: u64,
    bounds: u64,
    separators: u64,
    complete: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    Fuzzy,
    Substring,
    Prefix,
    Word,
    Name,
}

impl Key {
    fn literal(&self, needle: &[u8]) -> Match {
        if self.complete && self.text.as_ref() == needle {
            return Match::Name;
        }
        let mut best = Match::Fuzzy;
        // An earlier occurrence can be inside a word, as in "Decode - Code Editor".
        for (start, part) in self.text.windows(needle.len()).enumerate() {
            if part != needle {
                continue;
            }
            if start != 0 && self.bounds >> start & 1 == 0 {
                best = best.max(Match::Substring);
                continue;
            }
            let end = start + needle.len();
            let word_end = if end == self.text.len() { self.complete } else { self.separators >> end & 1 != 0 };
            if word_end {
                return Match::Word;
            }
            best = Match::Prefix;
        }
        best
    }
}

pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub usage: f64,
    mask: u64, // union across all aliases
    keys: Vec<Key>,
}

impl Entry {
    pub fn new(name: String, aliases: &[String], kind: Kind) -> Entry {
        let mut keys: Vec<Key> = Vec::new();
        for alias in std::iter::once(&name).chain(aliases) {
            let (text, bounds, separators) = key(alias);
            if text.is_empty() {
                continue;
            }
            // Fuzzy matching caps its keys. A clipped alias must not count as exact.
            let complete = text.len() < MAX_KEY || normalized(alias).as_slice() == text.as_ref();
            if let Some(known) = keys.iter_mut().find(|known| known.text == text) {
                known.complete |= complete;
                known.bounds |= bounds;
            } else {
                keys.push(Key { mask: fuzzy::mask(&text), text, bounds, separators, complete });
            }
        }
        // A shared first word can be joined in another language, e.g.
        // "System Settings" and "Systemeinstellungen".
        for i in 0..keys.len() {
            let mut starts = 0;
            for alias in &keys {
                let end = alias.separators.trailing_zeros() as usize;
                if end < keys[i].text.len() && keys[i].text.starts_with(&alias.text[..end]) {
                    starts |= 1 << end;
                }
            }
            keys[i].bounds |= starts & !keys[i].separators;
        }
        Entry { mask: keys.iter().fold(0, |all, key| all | key.mask), keys, name, kind, usage: 0.0 }
    }

    pub fn id(&self) -> &str {
        match &self.kind {
            Kind::App(path) | Kind::File(path) => path,
            Kind::Command(c) => c.key,
            Kind::Pane { id, .. } => id,
        }
    }

    #[inline]
    fn score(&self, needle: &[u8], want: u64, typo: bool) -> Option<(Match, i32)> {
        if want & !self.mask != 0 {
            return None;
        }
        // Any close alias qualifies a typo. All aliases compete for the best score.
        let mut eligible = !typo;
        let best = self.keys.iter().filter(|key| want & !key.mask == 0).filter_map(|key| {
            if !typo && let [letter] = needle {
                let (score, boundary) = fuzzy::single(*letter, &key.text, key.bounds)?;
                // One letter is still ambiguous. Let learned shortcuts compete
                // with initials, but don't reward unrelated uses of an interior letter.
                return Some((if boundary { Match::Substring } else { Match::Fuzzy }, score + 8));
            }
            let score = fuzzy::score(needle, &key.text, key.bounds)?;
            eligible |= score + key.text.len() as i32 >= 32 * needle.len() as i32 - 15;
            let quality = key.literal(needle);
            let bonus = if quality == Match::Fuzzy { 0 } else { 8 * needle.len() as i32 };
            Some((if typo { Match::Fuzzy } else { quality }, score + bonus))
        }).max()?;
        eligible.then_some(best)
    }
}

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
            '\u{ad}' | '\u{300}'..='\u{36f}' => "",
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

pub(crate) fn normalized(query: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(query.len());
    query.trim().chars().for_each(|c| fold(c, &mut bytes));
    bytes
}

// Word starts and separators are bit positions in the normalized bytes.
pub fn key(name: &str) -> (Box<[u8]>, u64, u64) {
    let (mut key, mut bounds, mut separators, mut prev) = (Vec::with_capacity(name.len()), 0u64, 0u64, ' ');
    for c in name.chars() {
        let at = key.len();
        if at >= MAX_KEY {
            break;
        }
        fold(c, &mut key);
        if key.len() == at {
            continue;
        }
        if !c.is_alphanumeric() {
            separators |= 1 << at;
        } else if !prev.is_alphanumeric() || c.is_uppercase() && (prev.is_lowercase() || prev.is_numeric()) {
            bounds |= 1 << at;
        }
        prev = c;
    }
    key.truncate(MAX_KEY);
    (key.into(), bounds, separators)
}

fn clean(name: &str) -> String {
    name.chars().filter(|c| *c != '\u{ad}').map(|c| if c == '\u{a0}' { ' ' } else { c }).collect()
}

struct Bundle(Retained<AnyObject>);

impl Bundle {
    fn open(path: &str) -> Option<Bundle> {
        // SAFETY: NSBundle's constructor, which returns nil for what is no bundle.
        let bundle: Option<Retained<AnyObject>> = unsafe { msg_send![class!(NSBundle), bundleWithPath: &*NSString::from_str(path)] };
        bundle.map(Bundle)
    }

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

    fn info(&self, key: &str) -> Option<String> {
        // SAFETY: the call returns an object or nil; what is no string is not used.
        let value: Option<Retained<AnyObject>> = unsafe { msg_send![&self.0, objectForInfoDictionaryKey: &*NSString::from_str(key)] };
        Some(value?.downcast::<NSString>().ok()?.to_string())
    }
}

// macOS keeps every bundle in memory that was ever opened. Most extensions are no settings panes, so find that out without opening them.
fn is_pane(path: &str) -> bool {
    let folder = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), true);
    // SAFETY: an NSURL is a CFURL. The function returns null or a dictionary to release.
    let facts: Option<Retained<NSDictionary>> = unsafe { Retained::from_raw(CFBundleCopyInfoDictionaryForURL(&folder)) };
    let point = facts.and_then(|facts| facts.objectForKey(&NSString::from_str("EXAppExtensionAttributes"))?.downcast::<NSDictionary>().ok()?.objectForKey(&NSString::from_str("EXExtensionPointIdentifier"))?.downcast::<NSString>().ok());
    point.is_some_and(|point| point.to_string() == "com.apple.Settings.extension.ui")
}

// Exclude settings panes hidden on this hardware or reserved for the system.
const NO_PANES: [&str; 11] = ["ClassKit", "Classroom", "Coverage", "FollowUp", "Headphone", "Home.Privacy", "CD-DVD", "Touch-Settings", "SecurityImprovements", "Profiles", "Family"];

type Pane = (String, Vec<String>, String, String);

fn panes(spoken: &[String]) -> Vec<Pane> {
    static KNOWN: Mutex<Option<(String, Vec<Pane>)>> = Mutex::new(None);
    let mut known = crate::lock(&KNOWN);
    if let Some((_, panes)) = known.as_ref().filter(|known| known.0 == spoken.join(",")) {
        return panes.clone();
    }
    let mut panes = Vec::new();
    for file in fs::read_dir("/System/Library/ExtensionKit/Extensions").into_iter().flatten().flatten() {
        let path = file.path();
        let Some(bundle) = path.to_str().filter(|path| path.ends_with(".appex") && is_pane(path)).and_then(Bundle::open) else { continue };
        let Some(id) = bundle.info("CFBundleIdentifier").filter(|id| !NO_PANES.iter().any(|no| id.contains(no))) else { continue };
        let mut names: Vec<String> = if id.contains("Battery") {
            vec![t("system_settings.battery").to_string(), lang::english("system_settings.battery").to_string()]
        } else {
            spoken.iter().filter_map(|language| bundle.name(language)).collect()
        };
        let plain = bundle.info("CFBundleDisplayName").filter(|name| !["Extension", "Settings", "Preferences", "_"].iter().any(|odd| name.contains(odd)));
        names.extend(plain.map(|name| clean(&name)));
        if !names.is_empty() {
            panes.push((names.remove(0), names, id, path.to_string_lossy().into_owned()));
        }
    }
    *known = Some((spoken.join(","), panes.clone()));
    panes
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

pub struct Hit {
    pub entry: u32,
    pub score: i32,
    pub usage: f64,
    quality: Match,
}

impl Hit {
    fn best_first(a: &Self, b: &Self) -> std::cmp::Ordering {
        // Keep substrings, initials and shortcuts below word starts. At the
        // top, a full name gets a one-launch lead over another complete word.
        let tier = |hit: &Hit| hit.quality.clamp(Match::Substring, Match::Word);
        let preference = |hit: &Hit| hit.usage + f64::from(hit.quality == Match::Name);
        tier(b).cmp(&tier(a))
            .then_with(|| preference(b).total_cmp(&preference(a)))
            .then(b.score.cmp(&a.score))
            .then(a.entry.cmp(&b.entry))
    }

    pub fn above_files(&self, length: usize) -> bool {
        self.quality >= Match::Prefix || self.usage > 0.0 || self.score >= 24 * length as i32
    }
}

#[derive(Default)]
pub struct Index {
    pub entries: Vec<Entry>,
    pub system: String,
    dirs: Vec<(PathBuf, Option<SystemTime>)>,
    spoken: Vec<String>,
    learned: Learned,
    pub taste: Arc<HashMap<String, f32>>,
    picks: Vec<(Box<[u8]>, u32, f64)>,
}

impl Index {
    pub fn with(mut entries: Vec<Entry>) -> Index {
        Self::sort(&mut entries);
        Index { entries, ..Default::default() }
    }

    fn sort(entries: &mut [Entry]) {
        entries.sort_by(|a, b| a.keys.first().map(|key| &key.text).cmp(&b.keys.first().map(|key| &key.text)));
    }

    pub fn load() -> Index {
        objc2::rc::autoreleasepool(|_| Index::read())
    }

    fn commands(config: &config::Config, spoken: &[String]) -> Vec<Entry> {
        let offered = |command: &&Command| match command.action {
            Action::Shell(_) => config.commands,
            Action::Clipboard => config.clipboard,
            Action::Window(_) => config.windows,
            Action::Update => crate::update::enabled(),
            _ => true,
        };
        let mut entries = Vec::new();
        // Restrict aliases to spoken languages to avoid unrelated matches.
        let languages: Vec<_> = spoken.iter().filter_map(|language| lang::find(language)).collect();
        for command in COMMANDS.iter().filter(offered) {
            let title = |at: usize| {
                let name = lang::translate(at, command.key);
                match command.action {
                    Action::Theme(_) => format!("{}: {name}", lang::translate(at, "theme.title")),
                    _ => name.to_string(),
                }
            };
            let mut names: Vec<_> = languages.iter().copied().map(title).collect();
            match command.action {
                Action::Shell(_) => {}
                Action::Window(_) => names.extend(languages.iter().map(|&at| format!("{} {}", lang::translate(at, "windows.title"), lang::translate(at, command.key)))),
                _ => names.push(format!("Vela {}", title(0))),
            }
            entries.push(Entry::new(names[0].clone(), &names[1..], Kind::Command(command)));
        }
        entries
    }

    fn read() -> Index {
        let config = config::get().clone();
        let spoken = lang::spoken();
        let pages = {
            let spoken = spoken.clone();
            std::thread::spawn(move || objc2::rc::autoreleasepool(|_| panes(&spoken)))
        };
        let (mut apps, mut dirs) = (vec![PathBuf::from("/System/Library/CoreServices/Finder.app")], Vec::new());
        // Shareable screenshots should only list apps shipped with macOS.
        if !config::preview() {
            scan("/Applications".into(), 2, &mut apps, &mut dirs);
        }
        for root in ["/System/Applications", "/System/Library/CoreServices/Applications"] {
            scan(root.into(), 2, &mut apps, &mut dirs);
        }
        if !config::preview() {
            scan(config::home().join("Applications"), 2, &mut apps, &mut dirs);
        }

        let files = NSFileManager::defaultManager();
        let mut entries = Self::commands(&config, &spoken);
        for app in apps {
            let (Some(path), Some(stem)) = (app.to_str(), app.file_stem().and_then(|s| s.to_str())) else { continue };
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
        let mut index = Index { dirs, spoken, system, learned: Learned::load(), ..Index::with(entries) };
        index.tune();
        index
    }

    // Keep scanned apps, localized aliases and panes intact when preferences change.
    pub fn reconfigure(&mut self, setting: Setting) {
        match setting {
            Setting::Commands | Setting::Clipboard | Setting::Windows => {
                let mut commands = Self::commands(&config::get(), &lang::spoken());
                commands.extend(self.entries.drain(..).filter(|entry| !matches!(entry.kind, Kind::Command(_))));
                self.entries = commands;
            }
            Setting::History | Setting::Files => {
                if setting == Setting::History {
                    self.learned = Learned::load();
                }
                self.entries.retain(|entry| !matches!(entry.kind, Kind::File(_)));
            }
            _ => return,
        }
        Self::sort(&mut self.entries);
        self.tune();
    }

    // The local index can surface a learned file even without a Spotlight query.
    // One on a server that is gone takes minutes to answer, so nothing may wait for this.
    pub fn learned_files(&self) -> impl FnOnce() -> Vec<Entry> + Send + use<> {
        Self::files(&self.learned, config::get().files)
    }

    // Leave the ranking data intact, but don't even stat those paths when disabled.
    fn files(learned: &Learned, enabled: bool) -> impl FnOnce() -> Vec<Entry> + Send + use<> {
        let paths: Vec<_> = learned.files.keys().filter(|_| enabled && !config::preview()).cloned().collect();
        move || paths.into_iter().filter(|path| crate::access::guarded(path) || Path::new(path).exists()).filter_map(|path| {
            let name = Path::new(&path).file_name()?.to_str()?.to_string();
            Some(Entry::new(name, &[], Kind::File(path)))
        }).collect()
    }

    pub fn add(&mut self, files: Vec<Entry>) {
        let known: HashSet<String> = self.entries.iter().filter(|entry| matches!(entry.kind, Kind::File(_))).map(|entry| entry.id().to_owned()).collect();
        self.entries.extend(files.into_iter().filter(|file| !known.contains(file.id())));
        Self::sort(&mut self.entries);
        self.tune();
    }

    fn tune(&mut self) {
        let now = learn::now();
        for entry in &mut self.entries {
            let heats = if matches!(entry.kind, Kind::File(_)) { &self.learned.files } else { &self.learned.used };
            entry.usage = heats.get(entry.id()).map_or(0.0, |&heat| learn::worth(heat, now));
        }
        self.taste = Arc::new(self.learned.kinds.iter().map(|(kind, heat)| (kind.clone(), (12.0 * (1.0 + learn::worth(*heat, now)).log2()).min(40.0) as f32)).collect());
        if self.learned.picks.is_empty() {
            self.picks.clear();
            return;
        }
        let at: HashMap<&str, u32> = self.entries.iter().enumerate().map(|(i, entry)| (entry.id(), i as u32)).collect();
        self.picks = self.learned.picks.iter().filter_map(|(query, id, heat)| Some((query.as_bytes().into(), *at.get(id.as_str())?, learn::worth(*heat, now)))).collect();
    }

    pub fn searched(&self) -> &[String] {
        &self.learned.queries
    }

    pub fn remember_queries(&mut self, on: bool) {
        self.learned.remember(on);
        if !on {
            self.picks.clear();
        }
    }

    // Only a snapshot crosses threads. Search can keep using this index.
    pub fn check_for_changes(&self) -> impl FnOnce() -> Option<Index> + Send + use<> {
        let (dirs, spoken) = (self.dirs.clone(), self.spoken.clone());
        move || (spoken != lang::spoken() || dirs.iter().any(|(dir, seen)| mtime(dir) != *seen)).then(Index::load)
    }

    // Return the normalized key length for the launcher's file insertion threshold.
    pub fn search(&self, query: &str, out: &mut Vec<Hit>) -> usize {
        out.clear();
        let needle = normalized(query);
        if needle.is_empty() {
            out.extend(self.entries.iter().enumerate().map(|(i, e)| Hit { entry: i as u32, score: 0, usage: e.usage, quality: Match::Fuzzy }));
        } else {
            let want = fuzzy::mask(&needle);
            out.extend(self.entries.iter().enumerate().filter_map(|(i, e)| {
                let (quality, score) = e.score(&needle, want, false)?;
                Some(Hit { entry: i as u32, score, usage: if quality == Match::Fuzzy { 0.0 } else { e.usage }, quality })
            }));
        }
        if out.is_empty() && (4..=MAX_KEY + 1).contains(&needle.len()) {
            // Dropping each byte in turn recovers substitutions, duplicates and transpositions.
            let without: Vec<_> = (0..needle.len()).map(|at| {
                let part = [&needle[..at], &needle[at + 1..]].concat();
                (fuzzy::mask(&part), part)
            }).collect();
            for (i, e) in self.entries.iter().enumerate() {
                if let Some((quality, score)) = without.iter().filter_map(|(want, needle)| e.score(needle, *want, true)).max() {
                    out.push(Hit { entry: i as u32, score: score - 30, usage: 0.0, quality });
                }
            }
        }
        // Learned shortcuts count only the choices made for this prefix.
        // Direct matches already have the full count, including those choices.
        if !needle.is_empty() {
            for (query, entry, worth) in &self.picks {
                if query.starts_with(&needle) {
                    let usage = worth * needle.len() as f64 / query.len() as f64;
                    let total = self.entries[*entry as usize].usage;
                    match out.iter_mut().find(|hit| hit.entry == *entry) {
                        Some(hit) => hit.usage = (hit.usage + usage).min(total),
                        None => out.push(Hit { entry: *entry, score: 0, usage: usage.min(total), quality: Match::Fuzzy }),
                    }
                }
            }
        }
        if out.len() > LIMIT {
            out.select_nth_unstable_by(LIMIT, Hit::best_first);
            out.truncate(LIMIT);
        }
        out.sort_unstable_by(Hit::best_first);
        needle.len().min(MAX_KEY)
    }

    // Put exact app names and aliases ahead of hinted files. Preserve the rank
    // within each group so learned matches still break ties.
    pub fn prioritize_exact_nonfiles(&self, query: &str, hits: &mut [Hit]) -> usize {
        let query = query.trim();
        let needle = normalized(query);
        if needle.is_empty() {
            return 0;
        }
        let indirect = |hit: &Hit| {
            let entry = &self.entries[hit.entry as usize];
            matches!(entry.kind, Kind::File(_)) || !(entry.name.eq_ignore_ascii_case(query)
                || entry.keys.iter().any(|key| key.complete && key.text.as_ref() == needle.as_slice()))
        };
        hits.sort_by_key(&indirect);
        hits.iter().take_while(|hit| !indirect(hit)).count()
    }

    pub fn used(&mut self, i: usize, query: &str) {
        if self.learned.off {
            return;
        }
        let entry = &self.entries[i];
        let typed = if self.learned.remember_queries { query } else { "" };
        let needle = normalized(typed);
        self.learned.note(entry.id(), matches!(entry.kind, Kind::File(_)), typed, &String::from_utf8_lossy(&needle));
        self.tune();
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> Entry {
        Entry::new(name.into(), &[], Kind::App(format!("/Applications/{name}.app")))
    }

    fn index() -> Index {
        let mut index = Index::with(["Safari", "Slack", "Spotify", "System Settings", "Mail", "Notes"].map(app).into());
        index.learned.remember(true);
        index
    }

    fn first<'a>(index: &'a Index, query: &str) -> Option<&'a str> {
        let mut hits = Vec::new();
        index.search(query, &mut hits);
        hits.first().map(|hit| index.entries[hit.entry as usize].name.as_str())
    }

    fn named(index: &Index, name: &str) -> usize {
        index.entries.iter().position(|entry| entry.name == name).unwrap()
    }

    #[test]
    fn ranking_and_recall_are_separate() {
        let mut index = Index::with(vec![app("Mail"), app("Notes")]);
        let notes = named(&index, "Notes");
        index.used(notes, "journal");
        assert_eq!(first(&index, ""), Some("Notes"));
        assert!(index.searched().is_empty());
        assert_eq!(first(&index, "journal"), None);

        index.remember_queries(true);
        index.used(notes, "journal");
        assert_eq!(first(&index, "journal"), Some("Notes"));
        assert_eq!(index.searched(), ["journal"]);
        index.remember_queries(false);
        index.remember_queries(true);
        assert_eq!(first(&index, "journal"), None);
        assert!(index.searched().is_empty());
        assert_eq!(first(&index, ""), Some("Notes"));
    }

    #[test]
    fn changing_commands_keeps_apps_and_rebinds_shortcuts() {
        let mut index = index();
        let before = named(&index, "Spotify");
        let name = index.entries[before].name.as_ptr();
        index.used(before, "playlists");
        index.reconfigure(Setting::Commands);
        let after = named(&index, "Spotify");
        assert_ne!(before, after);
        assert_eq!(name, index.entries[after].name.as_ptr());
        assert_eq!(first(&index, "playlists"), Some("Spotify"));
        let count = index.entries.len();
        index.reconfigure(Setting::Windows);
        assert_eq!(index.entries.len(), count);
        assert_eq!(first(&index, "playlists"), Some("Spotify"));

        index.learned.picks.clear();
        index.reconfigure(Setting::Clipboard);
        assert_eq!(first(&index, "playlists"), None);
        assert_eq!(first(&index, ""), Some("Spotify"));
    }

    #[test]
    fn command_visibility_respects_preferences() {
        let mut config = config::get().clone();
        for enabled in [false, true] {
            (config.commands, config.clipboard, config.windows) = (enabled, enabled, enabled);
            let commands = Index::commands(&config, &["en".to_string()]);
            let actions: Vec<_> = commands.iter().filter_map(|entry| match entry.kind {
                Kind::Command(command) => Some(&command.action),
                _ => None,
            }).collect();
            assert!(actions.iter().any(|action| matches!(action, Action::Settings)));
            assert_eq!(actions.iter().any(|action| matches!(action, Action::Clipboard)), enabled);
            assert_eq!(actions.iter().any(|action| matches!(action, Action::Shell(_))), enabled);
            assert_eq!(actions.iter().any(|action| matches!(action, Action::Window(_))), enabled);
        }
    }

    #[test]
    fn disabled_file_search_excludes_learned_files_and_shortcuts() {
        let mut learned = Learned::default();
        learned.remember(true);
        learned.note("Cargo.toml", true, "shortcut", "shortcut");
        let mut index = Index { learned, ..Index::with(vec![app("Mail")]) };
        index.add(Index::files(&index.learned, false)());
        assert_eq!(first(&index, ""), Some("Mail"));
        assert_eq!(first(&index, "cargo"), None);
        assert_eq!(first(&index, "shortcut"), None);
        index.add(Index::files(&index.learned, true)());
        assert_eq!(first(&index, "shortcut"), Some("Cargo.toml"));
    }

    #[test]
    fn learned_files_arrive_once_and_only_if_they_exist() {
        let mut learned = Learned::default();
        for path in ["Cargo.toml", "README.md", "gone.txt"] {
            learned.note(path, true, "", "");
        }
        let mut index = Index { learned, ..Index::with(vec![app("Mail")]) };
        let find = Index::files(&index.learned, true);
        // Opened again before the search for it came back.
        assert!(index.opened("Cargo.toml", ""));
        index.add(find());
        index.add(Index::files(&index.learned, true)());
        let mut names: Vec<_> = index.entries.iter().map(|entry| entry.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["Cargo.toml", "Mail", "README.md"]);
        assert!(index.entries[named(&index, "README.md")].usage > 0.0);
    }

    #[test]
    fn accents() {
        let index = Index::with(["Cafe\u{301} Latte", "Über", "Notes"].map(app).into());
        for query in ["cafe", "café", "cafe\u{301}", "CAFÉ L"] {
            assert_eq!(first(&index, query), Some("Cafe\u{301} Latte"), "{query}");
        }
        assert_eq!(first(&index, "uber"), Some("Über"));
        assert_eq!(first(&index, "u\u{308}ber"), Some("Über"));
        assert_eq!(key("Cafe\u{301}s"), (b"cafes"[..].into(), 1, 0));
    }

    #[test]
    fn shared_names_follow_usage_in_either_direction() {
        let settings = COMMANDS.iter().find(|c| matches!(c.action, Action::Settings)).unwrap();
        let mut index = Index::with(vec![
            Entry::new("Settings".into(), &["Vela Settings".into(), "Einstellungen".into()], Kind::Command(settings)),
            Entry::new("System Settings".into(), &["Systemeinstellungen".into()], Kind::App("/System/Applications/System Settings.app".into())),
        ]);
        let (command, app) = (named(&index, "Settings"), named(&index, "System Settings"));
        let queries = ["", "s", "se", "set", "settings", "einst", "Einstellungen"];
        assert_eq!(first(&index, "settings"), Some("Settings"));
        index.used(command, "settings");
        for query in ["sys", "", "system"] {
            index.used(app, query);
        }
        for query in queries {
            assert_eq!(first(&index, query), Some("System Settings"), "{query:?}");
        }
        assert_eq!(first(&index, "vela settings"), Some("Settings"));

        index.used(app, "set");
        for _ in 0..5 {
            index.used(command, "vela");
        }
        for query in queries {
            assert_eq!(first(&index, query), Some("Settings"), "{query:?}");
        }
        assert_eq!(first(&index, "system"), Some("System Settings"));
    }

    #[test]
    fn a_capped_alias_is_not_exact_until_a_full_alias_matches() {
        let prefix = format!("Image {}", "a".repeat(MAX_KEY - "Image ".len()));
        let longer = format!("{prefix} Studio");
        let entry = |aliases: &[String]| Entry::new("Digitale Bilder".into(), aliases, Kind::App("/test/Image Capture.app".into()));
        let mut hits = vec![];
        let index = Index::with(vec![entry(std::slice::from_ref(&longer))]);
        index.search(&prefix, &mut hits);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].quality == Match::Prefix);
        assert_eq!(index.prioritize_exact_nonfiles(&prefix, &mut hits), 0);

        let index = Index::with(vec![entry(&[longer, prefix.clone()])]);
        index.search(&prefix, &mut hits);
        assert!(hits[0].quality == Match::Name);
        assert_eq!(index.prioritize_exact_nonfiles(&prefix, &mut hits), 1);
    }

    #[test]
    fn incidental_matches_do_not_displace_direct_matches() {
        let mut index = Index::with(["Settings", "Sunset Terrace"].map(app).into());
        for _ in 0..50 {
            index.used(named(&index, "Sunset Terrace"), "s");
        }
        assert_eq!(first(&index, "sett"), Some("Settings"));
    }

    #[test]
    fn word_matches_beat_popular_substrings_in_names_and_aliases() {
        let mut index = Index::with(vec![
            app("Microsoft Word"),
            app("1Password"),
            app("1Password for Safari"),
            Entry::new("Passwörter".into(), &["Passwords".into()], Kind::App("Passwords.app".into())),
        ]);
        for (name, query, count) in [("1Password for Safari", "1p", 1), ("Passwörter", "pass", 9), ("1Password", "1", 25)] {
            for _ in 0..count {
                index.used(named(&index, name), query);
            }
        }
        for query in ["wo", "wor", "word", " WORD "] {
            assert_eq!(first(&index, query), Some("Microsoft Word"), "{query:?}");
        }
        assert_eq!(first(&index, ""), Some("1Password"));
        assert_eq!(first(&index, "1p"), Some("1Password"));
        assert_eq!(first(&index, "pass"), Some("1Password"));
        assert_eq!(first(&index, "wörter"), Some("Passwörter"));
    }

    #[test]
    fn one_open_does_not_override_an_exact_name_or_localized_alias() {
        let mut index = Index::with(vec![
            app("Safari"), app("1Password for Safari"),
            Entry::new("Notizen".into(), &["Notes".into()], Kind::App("Notes.app".into())),
            app("Study Notes"),
        ]);
        for (query, expected, other) in [("safari", "Safari", "1Password for Safari"), ("notes", "Notizen", "Study Notes")] {
            index.used(named(&index, other), "");
            assert_eq!(first(&index, query), Some(expected));
            index.used(named(&index, other), "");
            assert_eq!(first(&index, query), Some(other));
        }
    }

    #[test]
    fn complete_words_beat_prefixes_even_when_a_substring_comes_first() {
        let mut index = Index::with(["Codebase", "Xcode", "Decode - Code Editor"].map(app).into());
        index.remember_queries(true);
        index.used(named(&index, "Xcode"), "code");
        index.used(named(&index, "Codebase"), "codebase");
        assert_eq!(first(&index, "code"), Some("Decode - Code Editor"));
        assert_eq!(first(&index, "cod"), Some("Codebase"));
    }

    #[test]
    fn word_matches_survive_the_limit_and_use_folded_alias_boundaries() {
        let mut entries: Vec<_> = (0..=LIMIT).map(|i| {
            let mut popular = app(&format!("Cafeteria {i}"));
            popular.usage = 10.0;
            popular
        }).collect();
        entries.push(Entry::new("Kaffee".into(), &["Le Cafe\u{301}–Bar".into()], Kind::App("Coffee.app".into())));
        let index = Index::with(entries);
        assert_eq!(first(&index, "CAFE"), Some("Kaffee"));
        assert_eq!(first(&index, "café"), Some("Kaffee"));
    }

    #[test]
    fn single_letter_shortcuts_still_compete_with_initials() {
        let mut index = index();
        index.used(named(&index, "Notes"), "s");
        assert_eq!(first(&index, "s"), Some("Notes"));
        assert_eq!(first(&index, "sa"), Some("Safari"));
    }

    #[test]
    fn usage_applies_before_the_result_limit() {
        let mut index = Index::with((0..=LIMIT).map(|i| app(&format!("Tool {i:03}"))).collect());
        let last = index.entries.last().unwrap().name.clone();
        index.used(named(&index, &last), "");
        assert_eq!(first(&index, "tool"), Some(last.as_str()));
        assert_eq!(first(&index, ""), Some(last.as_str()));
    }

    #[test]
    fn learning() {
        let mut index = index();
        assert_eq!(first(&index, "s"), Some("Slack"));
        index.used(named(&index, "Spotify"), "Sp");
        assert_eq!(first(&index, "sp"), Some("Spotify"));
        assert_eq!(first(&index, "s"), Some("Spotify"));
        assert_eq!(first(&index, "spo"), Some("Spotify"));
        index.used(named(&index, "Safari"), "s");
        index.used(named(&index, "Safari"), "s");
        assert_eq!(first(&index, "s"), Some("Safari"));
        assert_eq!(first(&index, "sp"), Some("Spotify"));
        assert_eq!(first(&index, "sy"), Some("System Settings"));
        assert_eq!(first(&index, "no"), Some("Notes"));
    }

    #[test]
    fn own_words() {
        let mut index = index();
        assert_eq!(first(&index, "brief"), None);
        assert_eq!(first(&index, "post"), None);
        assert_eq!(first(&index, "sytem"), Some("System Settings"));
        assert_eq!(first(&index, "nottes"), Some("Notes"));
        assert_eq!(first(&index, "salck"), Some("Slack"));
        assert_eq!(first(&index, "mial"), Some("Mail"));
        index.used(named(&index, "Mail"), "mial");
        index.used(named(&index, "Mail"), "brief");
        assert_eq!(first(&index, "brief"), Some("Mail"));
        assert_eq!(first(&index, "br"), Some("Mail"));
        assert_eq!(first(&index, "briefe"), None);
        index.used(named(&index, "Spotify"), "");
        assert_eq!(first(&index, "s"), Some("Spotify"));
        assert_eq!(first(&index, ""), Some("Mail"));
    }

    #[test]
    fn opened_files() {
        let mut index = index();
        assert!(index.opened("/Users/me/Documents/Steuer 2026.pdf", "steu"));
        assert!(!index.opened("/Users/me/Documents/Steuer 2026.pdf", "steu"));
        assert_eq!(index.entries.len(), 7);
        assert_eq!(first(&index, "st"), Some("Steuer 2026.pdf"));
        assert_eq!(first(&index, "2026"), Some("Steuer 2026.pdf"));
        assert_eq!(index.searched(), ["Sp", "steu"].get(1..).unwrap());
    }

    #[test]
    fn mistyped() {
        let index = index();
        assert_eq!(first(&index, "safarii"), Some("Safari"));
        assert_eq!(first(&index, "sfaari"), Some("Safari"));
        let began = std::time::Instant::now();
        assert_eq!(first(&index, &"lorem ipsum ".repeat(20_000)), None);
        assert!(began.elapsed().as_secs() < 5);
    }
}
