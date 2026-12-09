//! What can be launched: installed apps plus a few system commands, ranked by
//! fuzzy score and by how often each one was launched before.

use crate::config;
use crate::fuzzy::{self, MAX_KEY};
use crate::lang::t;
use objc2_foundation::{NSFileManager, NSString};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Most results a search returns.
const LIMIT: usize = 50;

pub struct Command {
    pub name: &'static str, // in English: shown translated, matched in both languages
    pub symbol: &'static str, // SF Symbol shown as the icon
    pub action: Action,
}

pub enum Action {
    Shell(&'static [&'static str]),
    Settings,
    Quit,
}

/// Restart, shut down and log out go through loginwindow, which shows the
/// system's own confirmation dialog first.
pub static COMMANDS: &[Command] = &[
    Command { name: "Vela Settings", symbol: "gearshape", action: Action::Settings },
    Command { name: "Quit Vela", symbol: "xmark.circle", action: Action::Quit },
    Command { name: "Sleep", symbol: "moon", action: Action::Shell(&["pmset", "sleepnow"]) },
    Command { name: "Turn Display Off", symbol: "display", action: Action::Shell(&["pmset", "displaysleepnow"]) },
    Command { name: "Restart", symbol: "restart", action: Action::Shell(&["osascript", "-e", "tell app \"loginwindow\" to «event aevtrrst»"]) },
    Command { name: "Shut Down", symbol: "power", action: Action::Shell(&["osascript", "-e", "tell app \"loginwindow\" to «event aevtrsdn»"]) },
    Command {
        name: "Log Out",
        symbol: "rectangle.portrait.and.arrow.right",
        action: Action::Shell(&["osascript", "-e", "tell app \"loginwindow\" to «event aevtlogo»"]),
    },
    Command { name: "Empty Trash", symbol: "trash", action: Action::Shell(&["osascript", "-e", "tell app \"Finder\" to empty trash"]) },
    Command {
        name: "Toggle Dark Mode",
        symbol: "circle.lefthalf.filled",
        action: Action::Shell(&["osascript", "-e", "tell app \"System Events\" to tell appearance preferences to set dark mode to not dark mode"]),
    },
];

pub enum Kind {
    App(String), // bundle path
    Command(&'static Command),
}

pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub uses: u32,
    key: Box<[u8]>,
    mask: u64,
    bounds: u64,
}

impl Entry {
    /// `alias` is matched too but not shown: the on-disk name of an app whose
    /// name is localized, the English name of a translated command.
    pub fn new(name: String, alias: &str, kind: Kind) -> Entry {
        let (key, bounds) = if alias.is_empty() || alias == name { key(&name) } else { key(&format!("{name} {alias}")) };
        Entry { mask: fuzzy::mask(&key), key, bounds, name, kind, uses: 0 }
    }

    /// Stable identity in the usage file.
    fn id(&self) -> &str {
        match &self.kind {
            Kind::App(path) => path,
            Kind::Command(c) => c.name,
        }
    }
}

/// Lowercase match key for `name` and a bitmask of its word starts.
pub fn key(name: &str) -> (Box<[u8]>, u64) {
    let (mut key, mut bounds, mut prev) = (Vec::with_capacity(name.len()), 0u64, ' ');
    for c in name.chars() {
        if key.len() >= MAX_KEY {
            break;
        }
        if c.is_alphanumeric() && !prev.is_alphanumeric() || c.is_uppercase() && prev.is_lowercase() {
            bounds |= 1 << key.len();
        }
        key.extend(c.to_lowercase().collect::<String>().bytes());
        prev = c;
    }
    key.truncate(MAX_KEY);
    (key.into(), bounds)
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
    dirs: Vec<(PathBuf, Option<SystemTime>)>, // every scanned folder and its mtime
    usage: Option<PathBuf>,                   // where launch counts are kept, unless that is switched off
}

impl Index {
    pub fn with(mut entries: Vec<Entry>) -> Index {
        entries.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        Index { entries, dirs: Vec::new(), usage: None }
    }

    /// Scans the application folders and merges in the saved launch counts.
    pub fn load() -> Index {
        let config = config::get().clone();
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let (mut apps, mut dirs) = (vec![PathBuf::from("/System/Library/CoreServices/Finder.app")], Vec::new());
        for root in ["/Applications", "/System/Applications", "/System/Library/CoreServices/Applications"] {
            scan(root.into(), 2, &mut apps, &mut dirs);
        }
        scan(home.join("Applications"), 2, &mut apps, &mut dirs);

        let usage = config.history.then(usage_file);
        let saved = usage.as_ref().and_then(|usage| fs::read_to_string(usage).ok()).unwrap_or_default();
        let counts: HashMap<&str, u32> =
            saved.lines().filter_map(|l| l.split_once('\t')).filter_map(|(n, id)| Some((id, n.parse().ok()?))).collect();

        let files = NSFileManager::defaultManager();
        let offered = |command: &&Command| config.commands || !matches!(command.action, Action::Shell(_));
        let mut entries: Vec<Entry> = COMMANDS.iter().filter(offered).map(|c| Entry::new(t(c.name).into(), c.name, Kind::Command(c))).collect();
        for app in apps {
            let (Some(path), Some(stem)) = (app.to_str(), app.file_stem().and_then(|s| s.to_str())) else { continue };
            // The name Finder shows, which is localized for system apps.
            let shown = files.displayNameAtPath(&NSString::from_str(path)).to_string();
            let name = shown.strip_suffix(".app").unwrap_or(&shown).to_string();
            entries.push(Entry::new(name, stem, Kind::App(path.into())));
        }
        for e in &mut entries {
            e.uses = counts.get(e.id()).copied().unwrap_or(0);
        }
        Index { dirs, usage, ..Index::with(entries) }
    }

    /// True when an application folder changed since the scan.
    pub fn stale(&self) -> bool {
        self.dirs.iter().any(|(dir, seen)| mtime(dir) != *seen)
    }

    /// Fills `out` with `(score, entry index)`, best first. An empty query
    /// lists everything, most used first.
    pub fn search(&self, query: &str, out: &mut Vec<(i32, u32)>) {
        out.clear();
        let needle = query.trim().to_lowercase();
        let needle = needle.as_bytes();
        let want = fuzzy::mask(needle);
        for (i, e) in self.entries.iter().enumerate() {
            if needle.is_empty() {
                out.push((e.uses as i32, i as u32));
            } else if want & !e.mask == 0 {
                if let Some(score) = fuzzy::score(needle, &e.key, e.bounds) {
                    // Each doubling of past launches is worth 6 points.
                    out.push((score + 6 * (u32::BITS - e.uses.leading_zeros()) as i32, i as u32));
                }
            }
        }
        let best_first = |a: &(i32, u32), b: &(i32, u32)| b.0.cmp(&a.0).then(a.1.cmp(&b.1));
        if out.len() > LIMIT {
            out.select_nth_unstable_by(LIMIT, best_first);
            out.truncate(LIMIT);
        }
        out.sort_unstable_by(best_first);
    }

    /// Records a launch of entry `i` and saves the counts.
    pub fn bump(&mut self, i: usize) {
        let Some(usage) = &self.usage else { return };
        self.entries[i].uses += 1;
        let text: String = self.entries.iter().filter(|e| e.uses > 0).map(|e| format!("{}\t{}\n", e.uses, e.id())).collect();
        let tmp = usage.with_extension("tmp");
        let saved = usage.parent().map(fs::create_dir_all).and_then(|_| fs::write(&tmp, text).ok());
        if saved.is_some() {
            let _ = fs::rename(tmp, usage);
        }
    }
}

fn usage_file() -> PathBuf {
    config::dir().join("usage.tsv")
}

/// Deletes the launch counts.
pub fn forget() {
    let _ = fs::remove_file(usage_file());
}
