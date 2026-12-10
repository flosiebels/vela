//! What Vela learns from being used, so that it finds next time what was meant this
//! time: how often and how recently each thing was opened, which result was picked
//! for which typed text, which files were opened, and what was searched last. All of
//! it is in one text file that never leaves this Mac and that "Clear history" deletes.
//!
//! Each fact is one number, a heat: the count of uses, each use worth half as much
//! for every month since. It is stored as the logarithm of what the uses would add
//! up to at a fixed date. That way no use needs its date kept, nothing has to be
//! updated as time passes, and what is hotter today is still hotter next year.

use crate::config;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const HALF_LIFE: f64 = 30.0 * 86_400.0; // seconds after which a use counts half
const PICKS: usize = 2000; // typed texts with their result
const FILES: usize = 300; // files opened through Vela
const QUERIES: usize = 30; // searches that ↑ brings back
const LONGEST: usize = 40; // bytes of typed text; nobody types more twice

/// The time, in half-lives since 2026 began.
pub fn now() -> f64 {
    (SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |time| time.as_secs_f64()) - 1_767_225_600.0) / HALF_LIFE
}

/// A heat after one more use at the time `now`.
fn add(heat: f64, now: f64) -> f64 {
    let (low, high) = (heat.min(now), heat.max(now));
    high + (1.0 + 2f64.powf(low - high)).log2()
}

/// How many uses a heat still counts for at `now`: 1 for a single use just now,
/// a half for one a month ago, 0 for what was never used.
pub fn worth(heat: f64, now: f64) -> f64 {
    2f64.powf(heat - now)
}

#[derive(Default)]
pub struct Learned {
    file: Option<PathBuf>,                 // where all this is kept; nowhere while testing
    pub off: bool,                         // the user wants nothing remembered
    pub used: HashMap<String, f64>,        // app path, command name or pane id -> heat
    pub files: HashMap<String, f64>,       // path of a file opened through Vela -> heat
    pub kinds: HashMap<String, f64>,       // extension of such a file, in lowercase -> heat
    pub picks: Vec<(String, String, f64)>, // typed text (as it is matched), what was opened for it, heat
    pub queries: Vec<String>,              // what was searched for, the latest last
}

impl Learned {
    /// Reads what was learned, unless the user switched that off.
    pub fn load() -> Learned {
        if !config::get().history {
            return Learned { off: true, ..Learned::default() };
        }
        let mut learned = match fs::read_to_string(file()) {
            Ok(text) => Learned::parse(&text),
            Err(_) => {
                // Earlier versions counted launches and nothing else: each count becomes that many uses, as of now.
                let (mut learned, now) = (Learned::default(), now());
                let old = fs::read_to_string(old_file()).unwrap_or_default();
                for (count, id) in old.lines().filter_map(|line| line.split_once('\t')) {
                    if let Ok(count) = count.parse::<f64>() {
                        learned.used.insert(id.to_string(), now + count.clamp(1.0, 30.0).log2());
                    }
                }
                learned
            }
        };
        learned.file = Some(file());
        learned
    }

    fn parse(text: &str) -> Learned {
        // No heat is far above what a use just now makes it: a million uses are 20 above. A file
        // that says otherwise is damaged, and what it says would count for more than a score can hold.
        let (mut learned, most) = (Learned::default(), now() + 30.0);
        for line in text.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            let heat = fields.get(1).and_then(|heat| heat.parse::<f64>().ok()).filter(|heat| heat.is_finite()).map(|heat| heat.min(most));
            match (fields.as_slice(), heat) {
                (["use", _, id], Some(heat)) => _ = learned.used.insert(id.to_string(), heat),
                (["file", _, path], Some(heat)) => _ = learned.files.insert(path.to_string(), heat),
                (["kind", _, extension], Some(heat)) => _ = learned.kinds.insert(extension.to_string(), heat),
                (["pick", _, query, id], Some(heat)) => learned.picks.push((query.to_string(), id.to_string(), heat)),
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

    /// Notes that `id` was opened, and for which text: `typed` as the user wrote it,
    /// `query` as it is matched (lowercase, without accents).
    pub fn note(&mut self, id: &str, file: bool, typed: &str, query: &str) {
        let odd = |text: &str| text.contains(['\t', '\n', '\r']);
        if self.off || odd(id) {
            return;
        }
        let now = now();
        let heat = if file { &mut self.files } else { &mut self.used }.entry(id.to_string()).or_insert(f64::NEG_INFINITY);
        *heat = add(*heat, now);
        // What kind of file it was is learned too: more of that kind are likely to be wanted.
        if let Some(kind) = Some(extension(id)).filter(|kind| file && !kind.is_empty()) {
            let heat = self.kinds.entry(kind).or_insert(f64::NEG_INFINITY);
            *heat = add(*heat, now);
        }
        if self.files.len() > FILES {
            // The file that was opened least and longest ago makes room.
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

    /// Writes everything to its file, which only the user can read: it says what they typed.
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

/// What comes after the last dot of a file's name, in lowercase: "pdf". Nothing for a name without one.
pub fn extension(name: &str) -> String {
    let name = name.rsplit('/').next().unwrap_or(name);
    name.rsplit_once('.').map(|split| split.1.to_lowercase()).filter(|end| !end.is_empty() && end.len() <= 12 && end.chars().all(char::is_alphanumeric)).unwrap_or_default()
}

fn file() -> PathBuf {
    config::dir().join("learned")
}

/// Where launches were counted before there was more to learn.
fn old_file() -> PathBuf {
    config::dir().join("usage.tsv")
}

/// Deletes everything that was learned.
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
        assert!((worth(once, 6.0) - 0.5).abs() < 1e-9); // a month later
        assert!((worth(add(once, 5.0), 5.0) - 2.0).abs() < 1e-9);
        assert!((worth(add(once, 6.0), 6.0) - 1.5).abs() < 1e-9);
        assert_eq!(worth(f64::NEG_INFINITY, 5.0), 0.0);
        // Which of two is hotter does not change with time.
        let (old, new) = (add(add(once, 5.0), 5.0), add(f64::NEG_INFINITY, 6.5));
        assert_eq!(worth(old, 7.0) > worth(new, 7.0), worth(old, 70.0) > worth(new, 70.0));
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
