//! Heat is the log2 of usage at a fixed epoch. Counts fade with time and new selections.

use crate::config;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const HALF_LIFE: f64 = 30.0 * 86_400.0;
const HISTORY_WEIGHT: f64 = 30.0;
const PICKS: usize = 2000;
const FILES: usize = 300;
const QUERIES: usize = 30;
const LONGEST: usize = 40;

// Half-lives since the start of 2026.
pub fn now() -> f64 {
    (SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |time| time.as_secs_f64()) - 1_767_225_600.0) / HALF_LIFE
}

fn add(heat: f64, now: f64) -> f64 {
    let (low, high) = (heat.min(now), heat.max(now));
    high + (1.0 + 2f64.powf(low - high)).log2()
}

pub fn worth(heat: f64, now: f64) -> f64 {
    2f64.powf(heat - now)
}

// Older versions saved command selections under their original English names.
// Keep these historical IDs independent of the current wording in lang/en.txt.
fn history_id(id: &str) -> &str {
    match id {
        "Automatic" => "theme.automatic",
        "Bottom Half" => "command.window.bottom",
        "Center Window" => "command.window.center",
        "Check for Updates" => "command.check_updates",
        "Clipboard History" => "command.clipboard_history",
        "Close Window" => "command.window.close",
        "Compact mode" => "command.toggle.compact",
        "Dark" => "theme.dark",
        "Empty Trash" => "command.system.empty_trash",
        "Full Screen" => "command.window.fullscreen",
        "Keep clipboard history" => "command.toggle.clipboard_history",
        "Learn from what I open" => "settings.search.learn.title",
        "Left Half" => "command.window.left",
        "Light" => "theme.light",
        "Log Out" => "command.system.log_out",
        "Maximize Window" => "command.window.maximize",
        "Minimize Window" => "command.window.minimize",
        "Move by dragging" => "settings.appearance.drag.title",
        "Move to Next Display" => "command.window.next_display",
        "Move to Previous Display" => "command.window.previous_display",
        "Open at login" => "settings.general.open_at_login",
        "Previous Position" => "command.window.previous_position",
        "Quit" => "command.quit",
        "Reset position" => "settings.appearance.reset_position",
        "Restart" => "command.system.restart",
        "Right Half" => "command.window.right",
        "Search files and folders" => "command.toggle.files",
        "Settings" => "command.settings",
        "Show icon in the menu bar" => "command.toggle.menu_bar_icon",
        "Show system commands" => "command.toggle.system_commands",
        "Shut Down" => "command.system.shut_down",
        "Sleep" => "command.system.sleep",
        "Toggle Dark Mode" => "command.system.toggle_dark_mode",
        "Top Half" => "command.window.top",
        "Turn Display Off" => "command.system.display_off",
        "Window controls" => "settings.windows.controls.title",
        _ => id,
    }
}

#[derive(Default)]
pub struct Learned {
    file: Option<PathBuf>,
    pub off: bool,
    pub used: HashMap<String, f64>,
    pub files: HashMap<String, f64>,
    pub kinds: HashMap<String, f64>,
    pub picks: Vec<(String, String, f64)>, // typed text (as it is matched), what was opened for it, heat
    pub queries: Vec<String>,
}

impl Learned {
    pub fn load() -> Learned {
        if !config::get().history {
            return Learned { off: true, ..Learned::default() };
        }
        let mut learned = match fs::read_to_string(file()) {
            Ok(text) => Learned::parse(&text),
            Err(_) => {
                // Migrate legacy launch counts.
                let (mut learned, now) = (Learned::default(), now());
                let old = fs::read_to_string(old_file()).unwrap_or_default();
                for (count, id) in old.lines().filter_map(|line| line.split_once('\t')) {
                    if let Ok(count) = count.parse::<f64>() {
                        learned.used.insert(history_id(id).to_string(), now + count.clamp(1.0, 30.0).log2());
                    }
                }
                learned
            }
        };
        learned.file = Some(file());
        learned
    }

    fn parse(text: &str) -> Learned {
        // Bound corrupt heat values before converting them to usage counts.
        let (mut learned, most) = (Learned::default(), now() + 30.0);
        for line in text.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            let heat = fields.get(1).and_then(|heat| heat.parse::<f64>().ok()).filter(|heat| heat.is_finite()).map(|heat| heat.min(most));
            match (fields.as_slice(), heat) {
                (["use", _, id], Some(heat)) => _ = learned.used.insert(history_id(id).to_string(), heat),
                (["file", _, path], Some(heat)) => _ = learned.files.insert(path.to_string(), heat),
                (["kind", _, extension], Some(heat)) => _ = learned.kinds.insert(extension.to_string(), heat),
                (["pick", _, query, id], Some(heat)) => learned.picks.push((query.to_string(), history_id(id).to_string(), heat)),
                (["query", text], _) => learned.queries.push(text.to_string()),
                _ => {}
            }
        }
        learned
    }

    fn text(&self) -> String {
        let mut text = String::new();
        for (kind, heats) in [("use", &self.used), ("file", &self.files), ("kind", &self.kinds)] {
            heats.iter().for_each(|(id, heat)| text += &format!("{kind}\t{heat:.4}\t{id}\n"));
        }
        self.picks.iter().for_each(|(query, id, heat)| text += &format!("pick\t{heat:.4}\t{query}\t{id}\n"));
        self.queries.iter().for_each(|query| text += &format!("query\t{query}\n"));
        text
    }

    // Leave room for one new selection. Scaling every count equally preserves
    // the order and lets active users change habits without waiting a month.
    fn make_room(&mut self, now: f64) {
        let total: f64 = self.used.values().chain(self.files.values()).map(|heat| worth(*heat, now)).sum();
        if total > HISTORY_WEIGHT - 1.0 {
            let shift = (total / (HISTORY_WEIGHT - 1.0)).log2();
            for heat in self.used.values_mut().chain(self.files.values_mut()).chain(self.kinds.values_mut()) {
                *heat -= shift;
            }
            for (_, _, heat) in &mut self.picks {
                *heat -= shift;
            }
        }
    }

    pub fn note(&mut self, id: &str, file: bool, typed: &str, query: &str) {
        let odd = |text: &str| text.contains(['\t', '\n', '\r']);
        if self.off || odd(id) {
            return;
        }
        let now = now();
        self.make_room(now);
        let heat = if file { &mut self.files } else { &mut self.used }.entry(id.to_string()).or_insert(f64::NEG_INFINITY);
        *heat = add(*heat, now);
        if let Some(kind) = Some(extension(id)).filter(|kind| file && !kind.is_empty()) {
            let heat = self.kinds.entry(kind).or_insert(f64::NEG_INFINITY);
            *heat = add(*heat, now);
        }
        if self.files.len() > FILES {
            let coldest = self.files.iter().min_by(|a, b| a.1.total_cmp(b.1)).map(|(path, _)| path.clone());
            coldest.map(|path| self.files.remove(&path));
        }
        let typed = typed.trim();
        if !query.is_empty() && query.len() <= LONGEST && !odd(typed) {
            match self.picks.iter_mut().find(|pick| pick.0 == query && pick.1 == id) {
                Some(pick) => pick.2 = add(pick.2, now),
                None => self.picks.push((query.to_string(), id.to_string(), now)),
            }
            if self.picks.len() > PICKS {
                self.picks.sort_by(|a, b| b.2.total_cmp(&a.2));
                self.picks.truncate(PICKS * 9 / 10);
            }
            self.queries.retain(|query| query.to_lowercase() != typed.to_lowercase());
            self.queries.push(typed.to_string());
            if self.queries.len() > QUERIES {
                self.queries.remove(0);
            }
        }
        self.save();
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let tmp = file.with_extension("tmp");
        let _ = file.parent().map(fs::create_dir_all);
        let written = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).and_then(|mut tmp| tmp.write_all(self.text().as_bytes()));
        if written.is_ok() && fs::rename(tmp, file).is_ok() {
            let _ = fs::remove_file(old_file());
        }
    }
}

pub fn extension(name: &str) -> String {
    let name = name.rsplit('/').next().unwrap_or(name);
    name.rsplit_once('.').map(|split| split.1.to_lowercase()).filter(|end| !end.is_empty() && end.len() <= 12 && end.chars().all(char::is_alphanumeric)).unwrap_or_default()
}

fn file() -> PathBuf {
    config::dir().join("learned")
}

fn old_file() -> PathBuf {
    config::dir().join("usage.tsv")
}

pub fn forget() {
    let _ = (fs::remove_file(file()), fs::remove_file(old_file()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fading() {
        let once = add(f64::NEG_INFINITY, 5.0);
        assert!((worth(once, 5.0) - 1.0).abs() < 1e-9);
        assert!((worth(once, 6.0) - 0.5).abs() < 1e-9);
        assert!((worth(add(once, 5.0), 5.0) - 2.0).abs() < 1e-9);
        assert!((worth(add(once, 6.0), 6.0) - 1.5).abs() < 1e-9);
        assert_eq!(worth(f64::NEG_INFINITY, 5.0), 0.0);
        let (old, new) = (add(add(once, 5.0), 5.0), add(f64::NEG_INFINITY, 6.5));
        assert_eq!(worth(old, 7.0) > worth(new, 7.0), worth(old, 70.0) > worth(new, 70.0));
    }

    #[test]
    fn new_choices_can_overtake_a_long_history() {
        let now = now();
        let mut learned = Learned::default();
        learned.used.insert("Editor".into(), now + 90f64.log2());
        let file = "/notes.txt";
        learned.files.insert(file.into(), now + 10f64.log2());
        learned.kinds.insert("txt".into(), now + 10f64.log2());
        learned.picks.push(("notes".into(), file.into(), now + 10f64.log2()));

        learned.note(file, true, "notes", "notes");
        assert!(learned.used["Editor"] > learned.files[file]);
        for _ in 1..20 {
            learned = Learned::parse(&learned.text());
            learned.note(file, true, "notes", "notes");
        }
        assert!(learned.files[file] > learned.used["Editor"]);
        assert_eq!(learned.files[file], learned.kinds["txt"]);
        assert_eq!(learned.files[file], learned.picks[0].2);
        let total = worth(learned.used["Editor"], now) + worth(learned.files[file], now);
        assert!((total - HISTORY_WEIGHT).abs() < 0.001);
    }

    #[test]
    fn old_command_history_uses_stable_keys() {
        let history = Learned::parse("use\t1.0\tSleep\npick\t1.0\tsl\tSleep\nuse\t2.0\t/Applications/Sleep.app\n");
        let saved = Learned::parse(&history.text());
        assert_eq!(saved.used["command.system.sleep"], 1.0);
        assert_eq!(saved.picks[0].1, "command.system.sleep");
        assert_eq!(saved.used["/Applications/Sleep.app"], 2.0);
    }

    #[test]
    fn remembering() {
        let mut learned = Learned::default();
        learned.note("/Applications/Safari.app", false, " Saf ", "saf");
        learned.note("/Applications/Safari.app", false, "saf", "saf");
        learned.note("/Users/me/Notes 12.txt", true, "12", "12");
        learned.note("Sleep", false, "", "");
        learned.note("bad\tid", false, "x", "x");
        assert_eq!((learned.used.len(), learned.files.len(), learned.picks.len()), (2, 1, 2));
        assert_eq!(learned.kinds.keys().collect::<Vec<_>>(), ["txt"]);
        assert_eq!((extension("/a.b/Notes"), extension("x/Taxes 2025.PDF"), extension(".zshrc")), (String::new(), "pdf".into(), "zshrc".into()));
        assert_eq!(learned.queries, ["saf", "12"]);
        assert!(worth(learned.picks[0].2, now()) > 1.9);

        let read = Learned::parse(&learned.text());
        assert_eq!((read.used.len(), read.files.len(), read.picks.len(), read.kinds.len()), (2, 1, 2, 1));
        assert_eq!(read.queries, ["saf", "12"]);
        assert_eq!(read.picks[1].1, "/Users/me/Notes 12.txt");
        assert!(Learned::parse("use\tx\tSleep\npick\t1.0\tonly\nnonsense\n").used.is_empty());

        let mut off = Learned { off: true, ..Learned::default() };
        off.note("Sleep", false, "sl", "sl");
        assert!(off.used.is_empty() && off.picks.is_empty());
    }
}
