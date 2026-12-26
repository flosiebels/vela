use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSString};
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Once};
use std::task::{Poll, Waker};
use std::time::Duration;

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    static kMDItemPath: *const c_void;
    static kMDItemFSName: *const c_void;
    fn MDItemCopyAttribute(item: *const c_void, name: *const c_void) -> *mut c_void;
    fn MDQueryGetResultAtIndex(query: *mut c_void, index: isize) -> *const c_void;
    static kMDItemContentType: *const c_void;
    static kMDItemLastUsedDate: *const c_void;
    static kMDItemFSContentChangeDate: *const c_void;
    fn MDQueryCreate(allocator: *const c_void, query: *const c_void, values: *const c_void, sorting: *const c_void) -> *mut c_void;
    fn MDQuerySetMaxCount(query: *mut c_void, count: isize);
    fn MDQueryExecute(query: *mut c_void, options: usize) -> u8;
    fn MDQueryStop(query: *mut c_void);
    fn MDQueryGetResultCount(query: *mut c_void) -> isize;
    fn MDQueryGetAttributeValueOfResultAtIndex(query: *mut c_void, name: *const c_void, index: isize) -> *const c_void;
    fn CFDateGetAbsoluteTime(date: *const c_void) -> f64;
    fn CFAbsoluteTimeGetCurrent() -> f64;
    fn CFNumberGetValue(number: *const c_void, kind: isize, value: *mut f64) -> u8;
}

const SHOWN: usize = 30;
const QUICK: isize = 40;
const WEIGHED: usize = 600;
const LONGEST_NAME: usize = 255; // What a file system allows, in bytes.

// Run First and Quick together, then Recent or Full after a pause.
#[derive(Clone, Copy, PartialEq)]
pub enum Pass {
    First,
    Quick,
    Full,
    Recent,
}

// Compare the text the user entered before considering a predicted type.
// Among scattered word matches ("x pd"), prefer a real PDF to "x.pdf.zip".
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Ordinary,
    Type(u8),
    Words(u8),
    Prefix,
    Stem,
    Exact,
}

pub struct Found {
    pub name: String,
    pub path: String,
    pub folder: String,
    pub kind: String,
    rank: Rank,
    points: f32,
    used: f64,
    buried: bool,
}

impl Found {
    #[cfg(test)]
    pub fn sample(name: &str, folder: bool, points: f32) -> Found {
        let kind = if folder { "public.folder" } else { "public.data" };
        Found { name: name.into(), path: format!("/test/{name}"), folder: "/test".into(), kind: kind.into(), rank: Rank::Ordinary, points, used: 0.0, buried: false }
    }

    pub fn preferred(&self) -> bool {
        self.rank != Rank::Ordinary
    }
}

fn string(search: *mut c_void, name: *const c_void, index: isize) -> Option<String> {
    // SAFETY: the attributes asked for are strings or missing, and belong to the query, which outlives this.
    let value = unsafe { MDQueryGetAttributeValueOfResultAtIndex(search, name, index).cast::<NSString>().as_ref() }?;
    Some(value.to_string())
}

fn date(search: *mut c_void, name: *const c_void, index: isize) -> Option<f64> {
    // SAFETY: the attributes asked for are dates or missing.
    unsafe {
        let value = MDQueryGetAttributeValueOfResultAtIndex(search, name, index);
        (!value.is_null()).then(|| CFDateGetAbsoluteTime(value))
    }
}

fn number(search: *mut c_void, name: *const c_void, index: isize) -> Option<f64> {
    let mut number = 0.0;
    // SAFETY: the attribute asked for is a number or missing; 13 is the type of a double.
    unsafe {
        let value = MDQueryGetAttributeValueOfResultAtIndex(search, name, index);
        (!value.is_null() && CFNumberGetValue(value, 13, &mut number) != 0).then_some(number)
    }
}

const DOCUMENTS: &[&str] = &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "pages", "numbers", "key", "txt", "md", "rtf", "csv", "odt", "ods", "odp"];
const MEDIA: &[&str] = &["png", "jpg", "jpeg", "heic", "gif", "webp", "svg", "tiff", "psd", "ai", "fig", "sketch", "mov", "mp4", "mp3", "m4a", "wav", "zip", "dmg", "epub", "html"];

pub fn common_extension(extension: &str) -> bool {
    DOCUMENTS.contains(&extension) || MEDIA.contains(&extension) || matches!(extension, "rs" | "toml" | "js" | "ts" | "py" | "json" | "css" | "log" | "plist")
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hint {
    Folder,
    File,
    Extensions(&'static [&'static str]),
}

const HINTS: &[(&str, Hint)] = &[
    ("files.hint.folder", Hint::Folder),
    ("files.hint.file", Hint::File),
    ("files.hint.document", Hint::Extensions(DOCUMENTS)),
    ("files.hint.pdf", Hint::Extensions(&["pdf"])),
    ("files.hint.image", Hint::Extensions(&["png", "jpg", "jpeg", "heic", "heif", "gif", "webp", "svg", "tiff", "tif", "avif", "bmp", "psd"])),
    ("files.hint.video", Hint::Extensions(&["mov", "mp4", "m4v", "mkv", "avi", "webm"])),
    ("files.hint.audio", Hint::Extensions(&["mp3", "m4a", "aac", "wav", "flac", "aiff", "ogg"])),
    ("files.hint.spreadsheet", Hint::Extensions(&["xls", "xlsx", "numbers", "csv", "ods"])),
    ("files.hint.presentation", Hint::Extensions(&["ppt", "pptx", "key", "odp"])),
];

#[derive(Default)]
struct Keywords {
    phrases: HashMap<Vec<Vec<u8>>, Hint>,
    prefixes: HashMap<Vec<Vec<u8>>, Option<Hint>>,
    longest: usize,
}

impl Keywords {
    fn add(&mut self, phrase: &str, hint: Hint) {
        let tokens: Vec<_> = phrase.split_whitespace().map(crate::index::normalized).collect();
        self.longest = self.longest.max(tokens.len());
        // Only complete the last word of a phrase. Several aliases can agree
        // on a type, but a prefix like "fo" (folder, foto) is ambiguous.
        if let Some((word, leading)) = tokens.split_last() {
            let min = if leading.is_empty() { 2 } else { 1 };
            for len in min..word.len() {
                let mut prefix = leading.to_vec();
                prefix.push(word[..len].to_vec());
                let entry = self.prefixes.entry(prefix).or_insert(Some(hint));
                if *entry != Some(hint) {
                    *entry = None;
                }
            }
        }
        self.phrases.insert(tokens, hint);
    }
}

// Keep the vocabulary independent of the UI language. Only keywords are
// accent-folded here, so the remaining name still goes to Spotlight intact.
static KEYWORDS: LazyLock<Keywords> = LazyLock::new(|| {
    let mut keywords = Keywords::default();
    for at in 0..crate::lang::LANGUAGES.len() {
        for &(key, hint) in HINTS {
            for phrase in crate::lang::translate(at, key).split(',') {
                keywords.add(phrase, hint);
            }
        }
    }
    keywords
});

enum Filter {
    Complete(Hint),
    Prefix(Hint, usize),
}

impl Hint {
    fn extract(words: &mut Vec<(String, bool)>, typing: bool) -> Option<Filter> {
        if words.len() < 2 {
            return None;
        }
        // Empty tokens prevent a phrase from matching across quoted words.
        let tokens: Vec<_> = words.iter().map(|(word, quoted)| {
            if *quoted { Vec::new() } else { crate::index::normalized(word) }
        }).collect();
        let mut hints = Vec::new();
        let mut start = 0;
        while start < tokens.len() {
            // Prefer a complete phrase over a shorter alias such as "arkusz".
            let end = (start + KEYWORDS.longest).min(tokens.len());
            let found = (start + 1..=end).rev().find_map(|end| {
                KEYWORDS.phrases.get(&tokens[start..end]).map(|&hint| (start..end, hint))
            });
            if let Some((range, hint)) = found {
                start = range.end;
                hints.push((range, hint));
            } else {
                start += 1;
            }
        }

        // Never reinterpret an explicit keyword or a word the user has left.
        if hints.is_empty() && typing {
            for len in (1..=KEYWORDS.longest.min(tokens.len())).rev() {
                if let Some(&hint) = KEYWORDS.prefixes.get(&tokens[tokens.len() - len..]) {
                    return hint.map(|hint| Filter::Prefix(hint, len));
                }
            }
        }

        // A folder name can itself be a type ("Photos folder"). Leave other
        // ambiguous combinations and standalone keywords literal.
        if hints.len() > 1 {
            hints.retain(|(_, hint)| matches!(hint, Self::Folder | Self::File));
        }
        let [(range, hint)] = hints.as_slice() else { return None; };
        if range.len() == words.len() {
            return None;
        }
        words.drain(range.clone());
        Some(Filter::Complete(*hint))
    }

    fn predicate(self) -> String {
        match self {
            Self::Folder => "kMDItemContentType == \"public.folder\"".into(),
            Self::File => "kMDItemContentType != \"public.folder\"".into(),
            Self::Extensions(extensions) => {
                let names = extensions.iter().map(|ext| format!("kMDItemFSName == \"*.{ext}\"cd")).collect::<Vec<_>>();
                format!("({})", names.join(" || "))
            }
        }
    }
}

struct Prediction {
    hint: Hint,
    name_words: usize,
    name: String,
}

pub struct Query {
    words: Vec<String>,
    name: String,
    hint: Option<Hint>,
    prediction: Option<Prediction>,
}

impl Query {
    pub fn new(text: &str) -> Self {
        let mut quote = None;
        let mut words: Vec<_> = text.split_whitespace().map(|word| {
            let quoted = quote.is_some();
            let mut chars = word.chars().peekable();
            let mut at_start = true;
            while let Some(c) = chars.next() {
                match (quote, c) {
                    (_, '\\') => { chars.next(); }
                    (None, '"') => quote = Some(c),
                    (Some('"'), '"') => quote = None,
                    // Don't open a quote on the apostrophe in a name like O'Brien.
                    (None, '\'') if at_start => quote = Some(c),
                    (Some('\''), '\'') if chars.peek().is_none_or(|next| !next.is_alphanumeric()) => quote = None,
                    _ => {}
                }
                at_start = false;
            }
            // Keep internal apostrophes in literal names such as Dutch foto's.
            let literal = word.trim_matches('\'');
            (literal.to_lowercase(), quoted || literal.len() != word.len())
        }).collect();
        let filter = Hint::extract(&mut words, !text.ends_with(char::is_whitespace));
        let mut words: Vec<_> = words.into_iter().map(|(word, _)| word).collect();
        for word in &mut words {
            word.retain(|c| !matches!(c, '\\' | '"' | '*'));
        }
        words.retain(|word| !word.is_empty());
        let mut query = Self { name: words.join(" "), words, hint: None, prediction: None };
        match filter {
            Some(Filter::Complete(hint)) => query.hint = Some(hint),
            Some(Filter::Prefix(hint, len)) if query.words.len() > len => {
                let name_words = query.words.len() - len;
                query.prediction = Some(Prediction { hint, name_words, name: query.words[..name_words].join(" ") });
            }
            _ => {}
        }
        query
    }

    pub fn hinted(&self) -> bool {
        self.hint.is_some()
    }

    pub fn predicting(&self) -> bool {
        self.prediction.is_some()
    }

    pub fn exact_name(&self, name: &str) -> bool {
        let lower = name.to_lowercase();
        lower == self.name || stem(&lower) == self.name
    }

    pub fn refresh(&self, files: &mut Vec<Found>) {
        files.retain_mut(|file| {
            let lower = file.name.to_lowercase();
            file.rank = self.rank(&lower, file.kind == "public.folder");
            if self.predicting() { file.preferred() } else { self.matches(&lower) }
        });
        sort(files);
    }

    fn matches(&self, lower: &str) -> bool {
        !self.words.is_empty() && self.words.iter().all(|word| lower.contains(word))
    }

    // Keep broad one-letter searches off Spotlight, but allow a name like
    // "x" when the first pass can also constrain the type.
    fn searchable(&self, pass: Pass) -> bool {
        !self.words.is_empty() && self.name.len() <= LONGEST_NAME && (self.name.len() >= 2 || pass == Pass::First && self.hinted())
    }

    // How long to wait for another letter before the last pass. It keeps Spotlight busy
    // for seconds when the name is short, usually for a search that the next letter replaces.
    pub fn patience(&self, found: bool) -> Duration {
        Duration::from_millis(match self.name.chars().count() {
            _ if !found => 60,
            ..=2 => 400,
            3 => 250,
            _ => 150,
        })
    }

    // Only the first pass can use a prediction. Keep literal filename
    // prefixes in that batch too, and search all typed words independently
    // in the other passes so the type can't crowd them out.
    fn predicate(&self, pass: Pass) -> String {
        let prediction = self.prediction.as_ref().filter(|_| pass == Pass::First);
        let (words, hint) = match prediction {
            Some(p) => (&self.words[..p.name_words], Some(p.hint)),
            None => (&self.words[..], self.hint),
        };
        let mut query: String = if pass == Pass::First && hint.is_some() || pass == Pass::Full {
            words.iter().map(|word| format!("kMDItemDisplayName == \"*{word}*\"cd && ")).collect()
        } else {
            words.iter().map(|word| format!("kMDItemDisplayName == \"{word}*\"cdw && ")).collect()
        };
        match (pass, hint) {
            (Pass::First, Some(hint)) if prediction.is_some() => {
                query = format!("(kMDItemFSName == \"{}*\"cd || ({}{})) && ", self.name, query, hint.predicate());
            }
            (Pass::First, Some(hint)) => query.push_str(&format!("{} && ", hint.predicate())),
            (Pass::First, None) => query.push_str("kMDItemLastUsedDate >= $time.today(-365) && "),
            (Pass::Recent, _) => query.push_str("(kMDItemFSContentChangeDate >= $time.today(-30) || kMDItemLastUsedDate >= $time.today(-365)) && "),
            _ => {}
        }
        query.push_str("kMDItemSupportFileType != \"MDSystemFile\" && kMDItemContentType != \"com.apple.application-bundle\"");
        query
    }

    fn rank(&self, lower: &str, folder: bool) -> Rank {
        let priority = self.priority(lower, folder);
        if self.predicting() {
            if lower == self.name {
                return Rank::Exact;
            }
            if !folder && stem(lower) == self.name {
                return Rank::Stem;
            }
            if lower.starts_with(&self.name) {
                return Rank::Prefix;
            }
            if self.matches(lower) {
                return Rank::Words(priority);
            }
        }
        if priority == 0 { Rank::Ordinary } else { Rank::Type(priority) }
    }

    fn priority(&self, lower: &str, folder: bool) -> u8 {
        let (hint, name) = if let Some(p) = &self.prediction {
            if !self.words[..p.name_words].iter().all(|word| lower.contains(word)) {
                return 0;
            }
            (p.hint, &p.name)
        } else if let Some(hint) = self.hint {
            (hint, &self.name)
        } else {
            return 0;
        };
        let preferred = match hint {
            Hint::Folder => folder,
            Hint::File => !folder,
            Hint::Extensions(extensions) => !folder && lower.rsplit_once('.').is_some_and(|(_, ext)| extensions.contains(&ext)),
        };
        if !preferred {
            return 0;
        }
        if lower == name || !folder && stem(lower) == name { 3 } else if lower.starts_with(name) { 2 } else { 1 }
    }
}

fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

struct Facts<'a> {
    name: &'a str,
    folder: bool,
    fit: u8, // 0 prefix, 1 substring, 2 Spotlight only
    opened: Option<f64>,
    changed: f64,
    times: f64,
}

fn points(file: &Facts, taste: &HashMap<String, f32>) -> f32 {
    let kind = crate::learn::extension(file.name);
    let common = if file.folder || DOCUMENTS.contains(&kind.as_str()) { 40.0 } else if MEDIA.contains(&kind.as_str()) { 25.0 } else { 0.0 };
    let lately = |days: f64, most: f64| (most * 0.5f64.powf(days.max(0.0) / 30.0)) as f32;
    let often = (10.0 * (1.0 + file.times.max(0.0)).log2()).min(40.0) as f32;
    [50.0, 25.0, 0.0][file.fit.min(2) as usize] + common + taste.get(&kind).copied().unwrap_or(0.0) + file.opened.map_or(lately(file.changed, 15.0), |days| lately(days, 30.0)) + often
}

fn buried(path: &str, home: &str) -> bool {
    let inside = path.strip_prefix(home).unwrap_or(path);
    let system = ["/Library/", "/System/", "/usr/", "/private/", "/opt/", "/bin/", "/sbin/"].iter().any(|start| inside.starts_with(start));
    let folders = inside.rsplit_once('/').map_or("", |split| split.0);
    system || folders.split('/').any(|folder| folder.starts_with('.') || ["node_modules", "target", "DerivedData", "__pycache__", "Pods", "venv"].contains(&folder) || [".app", ".framework", ".bundle", ".photoslibrary"].iter().any(|end| folder.ends_with(end)))
}

fn home() -> String {
    crate::config::home().to_string_lossy().into_owned()
}

pub fn folder(path: &str) -> String {
    let (folder, home) = (path.rsplit_once('/').map_or("", |split| split.0), home());
    match folder.strip_prefix(&home) {
        Some(inside) if !home.is_empty() && (inside.is_empty() || inside.starts_with('/')) => format!("~{inside}"),
        _ => folder.to_string(),
    }
}

// Blocks until Spotlight answers. The flag indicates a truncated result set.
pub fn search(request: &Query, pass: Pass, taste: &HashMap<String, f32>) -> (Vec<Found>, bool) {
    gather(request, pass, taste, None)
}

struct Search(*mut c_void);

// SAFETY: any thread may stop a search. Only the one that runs it does anything else with it.
unsafe impl Send for Search {}

static ASKED: AtomicU64 = AtomicU64::new(0);
static RUNNING: Mutex<Vec<(u64, Search)>> = Mutex::new(Vec::new());

/// From now on only `asked` matters. Spotlight drops the other searches within a millisecond or two,
/// where it would otherwise go on for seconds to answer a question nobody is asking any more.
pub fn supersede(asked: u64) {
    ASKED.store(asked, Ordering::Relaxed);
    for (_, search) in crate::lock(&RUNNING).iter().filter(|running| running.0 != asked) {
        // SAFETY: a search leaves the list before it is released.
        unsafe { MDQueryStop(search.0) };
    }
}

fn gather(request: &Query, pass: Pass, taste: &HashMap<String, f32>, asked: Option<u64>) -> (Vec<Found>, bool) {
    let current = || asked.is_none_or(|asked| asked == ASKED.load(Ordering::Relaxed));
    if !request.searchable(pass) {
        return (Vec::new(), false);
    }
    let query = request.predicate(pass);
    let most = if pass == Pass::Quick { QUICK } else { 1500 };
    let home = home();
    let (mut found, mut more) = (Vec::new(), false);
    // SAFETY: Spotlight's C interface, used as documented: strings and arrays are passed as their
    // Core Foundation twins, and the query is released once, after the last look at what it found.
    unsafe {
        let count = NSString::from_str("kMDItemUseCount");
        let count: *const c_void = Retained::as_ptr(&count).cast();
        let wanted = NSArray::from_slice(&[kMDItemFSName, kMDItemContentType, kMDItemLastUsedDate, kMDItemFSContentChangeDate, count].map(|name| &*name.cast::<NSString>()));
        let (now, day) = (CFAbsoluteTimeGetCurrent(), 86400.0);
        let search = MDQueryCreate(std::ptr::null(), Retained::as_ptr(&NSString::from_str(&query)).cast(), Retained::as_ptr(&wanted).cast(), std::ptr::null());
        if search.is_null() {
            return (found, more);
        }
        MDQuerySetMaxCount(search, most);
        // List it first and look at ASKED second: supersede() does the opposite, so one of the two notices.
        if let Some(asked) = asked {
            crate::lock(&RUNNING).push((asked, Search(search)));
        }
        let answered = current() && MDQueryExecute(search, 1) != 0;
        if asked.is_some() {
            crate::lock(&RUNNING).retain(|running| running.1.0 != search);
        }
        if answered && current() {
            let gathered = MDQueryGetResultCount(search);
            more = gathered >= most;
            let mut candidates = Vec::with_capacity(gathered as usize);
            for index in 0..gathered {
                let name = string(search, kMDItemFSName, index).unwrap_or_default().to_lowercase();
                let fit = if name.starts_with(&request.name) { 0 } else if request.matches(&name) { 1 } else { 2 };
                let (opened, changed) = (date(search, kMDItemLastUsedDate, index), date(search, kMDItemFSContentChangeDate, index).unwrap_or(0.0));
                let folder = string(search, kMDItemContentType, index).is_some_and(|kind| kind == "public.folder");
                let facts = Facts { name: &name, folder, fit, opened: opened.map(|at| (now - at) / day), changed: (now - changed) / day, times: number(search, count, index).unwrap_or(0.0) };
                candidates.push((request.rank(&name, folder), points(&facts, taste), opened.unwrap_or(changed), index));
            }
            candidates.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)).then(b.2.total_cmp(&a.2)));
            // Path lookups require a separate call per file. Rank candidates first.
            for (rank, points, used, index) in candidates.into_iter().take(WEIGHED).take_while(|_| current()) {
                let Some(path) = Retained::from_raw(MDItemCopyAttribute(MDQueryGetResultAtIndex(search, index), kMDItemPath).cast::<NSString>()) else { continue };
                let path = path.to_string();
                let name = path.rsplit_once('/').map_or(path.as_str(), |split| split.1).to_string();
                let buried = buried(&path, &home);
                found.push(Found { name, folder: folder(&path), kind: string(search, kMDItemContentType, index).unwrap_or_default(), rank, points, used, buried, path });
                if found.iter().filter(|file| !file.buried).count() == SHOWN {
                    break;
                }
            }
        }
        crate::CFRelease(search);
    }
    (merge(found, Vec::new()), more)
}

pub fn warm() {
    search(&Query::new("warm up"), Pass::First, &HashMap::new());
}

// Two passes at a time, and room for two more that are still being stopped.
const ASKING: usize = 4;

type Slot = (Option<(Vec<Found>, bool)>, Option<Waker>);

struct Question {
    query: Arc<Query>,
    pass: Pass,
    taste: Arc<HashMap<String, f32>>,
    asked: u64,
    answer: Arc<Mutex<Slot>>,
}

// Blocking Spotlight queries can starve GPUI’s executor. Dedicated workers skip superseded requests.
pub fn ask(query: Arc<Query>, pass: Pass, taste: Arc<HashMap<String, f32>>, asked: u64) -> impl Future<Output = (Vec<Found>, bool)> {
    static WAITING: (Mutex<VecDeque<Question>>, Condvar) = (Mutex::new(VecDeque::new()), Condvar::new());
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        for _ in 0..ASKING {
            std::thread::spawn(|| {
                loop {
                    let question = {
                        let queue = WAITING.0.lock().unwrap();
                        WAITING.1.wait_while(queue, |q| q.is_empty()).unwrap().pop_front().unwrap()
                    };
                    let wanted = question.asked == ASKED.load(Ordering::Relaxed);
                    let found = if wanted { objc2::rc::autoreleasepool(|_| gather(&question.query, question.pass, &question.taste, Some(question.asked))) } else { (Vec::new(), false) };
                    let waker = {
                        let mut slot = question.answer.lock().unwrap();
                        slot.0 = Some(found);
                        slot.1.take()
                    };
                    if let Some(waker) = waker {
                        waker.wake();
                    }
                }
            });
        }
    });
    let answer = Arc::new(Mutex::new((None, None)));
    WAITING.0.lock().unwrap().push_back(Question { query, pass, taste, asked, answer: answer.clone() });
    WAITING.1.notify_one();
    std::future::poll_fn(move |cx| {
        let mut slot = answer.lock().unwrap();
        if let Some(found) = slot.0.take() {
            return Poll::Ready(found);
        }
        slot.1 = Some(cx.waker().clone());
        Poll::Pending
    })
}

pub fn merge(mut files: Vec<Found>, more: Vec<Found>) -> Vec<Found> {
    for file in more {
        if files.iter().all(|known| known.path != file.path) {
            files.push(file);
        }
    }
    sort(&mut files);
    files.truncate(SHOWN);
    files
}

fn sort(files: &mut [Found]) {
    files.sort_by(|a, b| b.rank.cmp(&a.rank).then(a.buried.cmp(&b.buried)).then(b.points.total_cmp(&a.points)).then(b.used.total_cmp(&a.used)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{pin::Pin, task::Context};

    #[test]
    fn unfinished_types_keep_literal_names_ahead_of_suggestions() {
        let query = Query::new("x folde");
        let mut suggestions = vec![
            Found::sample("X", true, 200.0),
            Found::sample("Archive X", true, 500.0),
            Found::sample("X.txt", false, 900.0),
            Found::sample("Unrelated", true, 900.0),
        ];
        query.refresh(&mut suggestions);
        assert_eq!(suggestions.len(), 2);
        assert_eq!(suggestions[0].name, "X");

        let mut literal = vec![
            Found::sample("X folder notes.txt", false, 10.0),
            Found::sample("X Folde", false, 0.0),
            Found::sample("X folde.md", false, 0.0),
        ];
        literal[1].buried = true;
        query.refresh(&mut literal);
        let mut files = merge(suggestions, literal);
        assert_eq!(files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["X Folde", "X folde.md", "X folder notes.txt", "X", "Archive X"]);

        // Completing the keyword promotes folders. Backspacing restores literal matches.
        Query::new("x folder").refresh(&mut files);
        assert_eq!(files[0].name, "X");
        for text in ["x folde", "x fold", "x fol"] {
            Query::new(text).refresh(&mut files);
            assert!(files[0].name.to_lowercase().starts_with(text), "{text}");
            assert_eq!(files.len(), 5);
        }
        Query::new("x folderi").refresh(&mut files);
        assert!(files.is_empty());
    }

    #[test]
    fn a_full_page_of_suggestions_cannot_displace_a_literal_result() {
        let query = Query::new("x folde");
        let mut folders: Vec<_> = (0..SHOWN).map(|i| Found::sample(&format!("X {i}"), true, 500.0)).collect();
        let mut files = vec![Found::sample("X folde", false, 0.0)];
        query.refresh(&mut folders);
        query.refresh(&mut files);
        let merged = merge(folders, files);
        assert_eq!(merged.len(), SHOWN);
        assert_eq!(merged[0].name, "X folde");
    }

    #[test]
    fn only_the_first_pass_predicts_a_type() {
        let query = Query::new("X folde");
        assert_eq!(query.name, "x folde");
        let first = query.predicate(Pass::First);
        assert!(first.contains(r#"kMDItemFSName == "x folde*"cd"#));
        assert!(first.contains(r#"kMDItemDisplayName == "*x*"cd && kMDItemContentType == "public.folder""#));
        assert!(!first.contains("LastUsedDate"));
        let complete = Query::new("x folder");
        assert!(complete.searchable(Pass::First));
        assert!(!Query::new("x").searchable(Pass::First));
        assert!(!Query::new("* folder").searchable(Pass::First));
        for pass in [Pass::Quick, Pass::Full, Pass::Recent] {
            assert!(query.searchable(pass));
            assert!(!complete.searchable(pass));
            assert_eq!(query.predicate(pass), Query::new(r#"x "folde""#).predicate(pass));
        }
    }

    #[test]
    fn spotlight_parses_predicted_types_without_executing_a_search() {
        for text in ["x folde", "Café date", "O'Brien imág", "winter trip pd", "budget hoja de cál"] {
            let query = Query::new(text);
            assert!(query.predicting(), "{text}");
            let predicate = NSString::from_str(&query.predicate(Pass::First));
            // SAFETY: the string outlives the call. The unused attribute and
            // sorting arrays are optional. Release the created query once.
            unsafe {
                let search = MDQueryCreate(std::ptr::null(), Retained::as_ptr(&predicate).cast(), std::ptr::null(), std::ptr::null());
                assert!(!search.is_null(), "{text}");
                crate::CFRelease(search);
            }
        }
    }

    #[test]
    fn predictions_use_localized_aliases_and_real_types() {
        for (prefix, name, folder) in [
            ("ORDNE", "café", true), ("dossie", "café", true), ("date", "café.rs", false),
            ("docu", "café.txt", false), ("pd", "café.pdf", false), ("imág", "café.jpg", false),
            ("vide", "café.mov", false), ("musi", "café.mp3", false), ("hoja de ca\u{301}l", "café.xlsx", false),
            ("präsenta", "café.key", false),
        ] {
            let query = Query::new(&format!("Café {prefix}"));
            assert!(query.predicting(), "{prefix}");
            assert_eq!(query.priority(name, folder), 3, "{prefix}");
            assert_eq!(query.priority(name, !folder), 0, "{prefix}");
            assert_eq!(query.priority("other", folder), 0, "{prefix}");
        }
        let pdf = Query::new("café pd");
        assert!(pdf.rank("café pd", false) > pdf.rank("café.pdf", false));
        assert!(pdf.rank("café.pdf", false) > pdf.rank("café.pdf.zip", false));
    }

    #[test]
    fn only_predict_an_unambiguous_unquoted_suffix_with_a_name() {
        for text in [
            "folde", "hoja de cál", "x f", "x fo", "x fi", "x folde ", "folde project", "x folde notes",
            "x.folde", "x folderish", "x 'folde'", r#"x "folde""#, r#""x folde"#, "x *folde", "* folde",
            "x image video", "folder file", "folder folde", "x pdf folde",
        ] {
            assert!(!Query::new(text).predicting(), "{text}");
        }
        assert_eq!(Query::new("x pdf folde").name, "x folde");
        assert!(Query::new(r#""winter trip" folde"#).predicting());
    }

    #[test]
    fn localized_queries_reorder_the_same_results_as_the_requested_type_changes() {
        // Reuse the current list while the next Spotlight pass runs. Popularity
        // breaks ties but must not outweigh an explicit type, even after edits.
        let mut files = vec![Found::sample("Workshop", true, 500.0), Found::sample("Workshop.txt", false, 400.0)];
        for ext in ["pdf", "png", "mov", "mp3", "csv", "pptx"] {
            files.push(Found::sample(&format!("Workshop.{ext}"), false, 1.0));
        }
        for (at, (code, ..)) in crate::lang::LANGUAGES.iter().enumerate() {
            for (key, first) in [
                ("files.hint.folder", "Workshop"), ("files.hint.file", "Workshop.txt"), ("files.hint.document", "Workshop.txt"),
                ("files.hint.pdf", "Workshop.pdf"), ("files.hint.image", "Workshop.png"), ("files.hint.video", "Workshop.mov"),
                ("files.hint.audio", "Workshop.mp3"), ("files.hint.spreadsheet", "Workshop.csv"), ("files.hint.presentation", "Workshop.pptx"),
            ] {
                let keyword = crate::lang::translate(at, key);
                for phrase in keyword.split(',').map(str::trim) {
                    Query::new(&format!("Workshop {phrase}")).refresh(&mut files);
                    assert_eq!(files.len(), 8, "{code} {phrase}");
                    assert_eq!(files[0].name, first, "{code} {phrase}");
                }
            }
        }
        Query::new("Workshop").refresh(&mut files);
        assert_eq!(files[0].name, "Workshop");
        assert!(files.iter().all(|file| !file.preferred()));
    }

    #[test]
    fn folder_search_uses_type_and_name_separately() {
        for text in ["palcase folder", "Folders  PALCASE", "  PalCase Ordner ", "directory PalCase"] {
            let query = Query::new(text);
            let first = query.predicate(Pass::First);
            assert!(first.contains(r#"kMDItemDisplayName == "*palcase*"cd"#));
            assert!(first.contains(r#"kMDItemContentType == "public.folder""#));
            assert!(!first.contains("LastUsedDate"));
            for pass in [Pass::Quick, Pass::Full, Pass::Recent] {
                let fallback = query.predicate(pass);
                assert!(fallback.contains("palcase"));
                assert!(!fallback.contains("folder"));
            }
        }
        let query = Query::new("palcase winter folder");
        assert!(query.matches("winter - palcase"));
        assert!(!query.matches("palcase"));
        assert_eq!(Query::new("Photos folder").name, "photos");
        assert_eq!(Query::new("Ordner Musik").hint, Some(Hint::Folder));
    }

    #[test]
    fn every_localized_keyword_selects_its_type_and_respects_quotes() {
        for (at, (code, ..)) in crate::lang::LANGUAGES.iter().enumerate() {
            for &(key, hint) in HINTS {
                let aliases = crate::lang::translate(at, key);
                assert_ne!(aliases, key, "{code} lacks {key}");
                for phrase in aliases.split(',').map(str::trim) {
                    assert!(!phrase.is_empty(), "{code} has an empty alias for {key}");
                    let query = Query::new(&format!("{phrase} Café"));
                    assert_eq!(query.hint, Some(hint), "{code} {phrase}");
                    assert_eq!(query.name, "café", "{code} {phrase}");
                    let standalone = Query::new(phrase);
                    assert!(!standalone.hinted(), "{code} {phrase}");
                    assert_eq!(standalone.name, phrase.to_lowercase(), "{code} {phrase}");
                    let quoted = Query::new(&format!(r#"Café "{phrase}""#));
                    assert!(!quoted.hinted(), "{code} {phrase}");
                    assert_eq!(quoted.name, format!("café {}", phrase.to_lowercase()), "{code} {phrase}");
                }
            }
        }
    }

    #[test]
    fn localized_hints_preserve_name_and_ranking() {
        for (text, english) in [
            ("dossier projet", "folder"), ("projet IMAGENES", "image"), ("documenti projet", "document"),
            ("arquivo projet", "file"), ("projet ficheiro", "file"), ("projet foto's", "image"),
            ("kalkylblad projet", "spreadsheet"), ("præsentationer projet", "presentation"),
            ("projet musikk", "audio"), ("elokuvat projet", "video"), ("projet zdje\u{328}cia", "image"),
            ("hoja  de calculo projet", "spreadsheet"), ("projet arkusz kalkulacyjny", "spreadsheet"),
        ] {
            let query = Query::new(text);
            let expected = Query::new(&format!("projet {english}"));
            assert_eq!(query.name, "projet", "{text}");
            assert_eq!(query.predicate(Pass::First), expected.predicate(Pass::First), "{text}");
        }
        let query = Query::new("año hoja de cálculo fiscal");
        assert_eq!(query.priority("año fiscal.xlsx", false), 3);
        assert_eq!(query.priority("año fiscal.pdf", false), 0);
        assert_eq!(Query::new("pasta música").name, "música");
        for text in ["dossier plik", "fotografie vídeos", "hoja de cálculo pdf", r#"projet "hoja de cálculo""#] {
            assert!(!Query::new(text).hinted(), "{text}");
        }
    }

    #[test]
    fn literal_searches_stay_literal() {
        for text in ["folder", "folderish", "myfolder palcase", "palcase.folder", "palcase.pdf", "palcase \"folder\"", "image video", "folder file"] {
            let query = Query::new(text);
            assert!(!query.hinted(), "{text}");
            assert!(query.predicate(Pass::First).contains("LastUsedDate"));
        }
        assert_eq!(Query::new("palcase \"folder\"").name, "palcase folder");
    }

    #[test]
    fn keywords_inside_quoted_phrases_stay_literal() {
        for (text, name, missing_keyword) in [
            (r#""my folder name""#, "my folder name", "my name"),
            (r#""my pdf archive""#, "my pdf archive", "my archive.txt"),
            ("'mein Ordner Archiv'", "mein ordner archiv", "mein archiv"),
            (r#""my folder name"#, "my folder name", "my name"),
        ] {
            let query = Query::new(text);
            assert!(!query.hinted(), "{text}");
            assert_eq!(query.name, name);
            assert!(query.matches(name));
            assert!(!query.matches(missing_keyword));
            assert!(query.predicate(Pass::First).contains("LastUsedDate"));
        }

        for text in [r#""my folder name" pdf"#, r#"pdf "my folder name""#] {
            let query = Query::new(text);
            assert_eq!(query.hint, Some(Hint::Extensions(&["pdf"])));
            assert_eq!(query.name, "my folder name");
            assert!(query.predicate(Pass::First).contains(r#"kMDItemFSName == "*.pdf"cd"#));
        }
        assert_eq!(Query::new("O'Brien pdf").hint, Some(Hint::Extensions(&["pdf"])));
        assert!(!Query::new("'O'Brien pdf archive'").hinted());
    }

    #[test]
    fn folder_priority_survives_popularity_limits_and_later_passes() {
        let query = Query::new("palcase folder");
        let mut files: Vec<_> = (0..SHOWN).map(|i| Found::sample(&format!("PalCase {i}.pdf"), false, 200.0)).collect();
        let mut folders = vec![
            Found::sample("My PalCase", true, 150.0),
            Found::sample("PalCase", true, 0.0),
            Found::sample("PalCase Designs", true, 80.0),
            Found::sample("Unrelated", true, 180.0),
        ];
        folders[1].buried = true; // Cloud storage can live under ~/Library.
        query.refresh(&mut files);
        query.refresh(&mut folders);
        let mut merged = merge(files, folders);
        assert_eq!(merged.len(), SHOWN);
        let names = |files: &[Found]| files.iter().take(3).map(|f| f.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&merged), ["PalCase", "PalCase Designs", "My PalCase"]);
        assert!(merged[3].name.ends_with(".pdf"));
        Query::new("palcase").refresh(&mut merged);
        assert!(merged[0].name.ends_with(".pdf"));
    }

    #[test]
    fn file_keywords_prefer_real_extensions() {
        for (text, name) in [
            ("palcase PDF", "palcase.pdf"), ("PalCase bilder", "palcase.png"), ("videos palcase", "palcase.mov"),
            ("palcase document", "palcase.docx"), ("music palcase", "palcase.m4a"), ("palcase spreadsheet", "palcase.xlsx"),
            ("palcase präsentation", "palcase.key"), ("datei palcase", "palcase.rs"),
        ] {
            let query = Query::new(text);
            assert_eq!(query.priority(name, false), 3, "{text}");
            assert_eq!(query.priority(name, true), 0);
        }
        let pdf = Query::new("palcase pdf");
        assert_eq!(pdf.priority("palcase pdf.txt", false), 0);
        assert_eq!(pdf.priority("palcase.pdf.zip", false), 0);
        assert!(pdf.predicate(Pass::First).contains(r#"kMDItemFSName == "*.pdf"cd"#));
    }

    #[test]
    fn overtaken() {
        ASKED.store(7, Ordering::Relaxed);
        let mut answers: Vec<_> = (0..600).map(|_| ask(Arc::new(Query::new("overtaken")), Pass::First, Arc::default(), 6)).collect();
        let (began, mut cx) = (std::time::Instant::now(), Context::from_waker(Waker::noop()));
        while !answers.is_empty() && began.elapsed().as_secs() < 10 {
            answers.retain_mut(|answer| match Pin::new(answer).poll(&mut cx) {
                Poll::Ready((found, more)) => !(found.is_empty() && !more),
                Poll::Pending => true,
            });
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(answers.is_empty());
    }

    #[test]
    fn a_superseded_search_ends_at_once() {
        // Without Spotlight, as on some build machines, the search ends by itself.
        ASKED.store(1000, Ordering::Relaxed);
        let search = std::thread::spawn(|| gather(&Query::new("no"), Pass::Recent, &HashMap::new(), Some(1000)));
        std::thread::sleep(Duration::from_millis(20));
        let began = std::time::Instant::now();
        supersede(1001);
        search.join().unwrap();
        assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
        assert!(crate::lock(&RUNNING).iter().all(|running| running.0 != 1000));
    }

    #[test]
    fn no_name_is_longer_than_a_file_system_allows() {
        assert!(Query::new(&"a".repeat(LONGEST_NAME)).searchable(Pass::First));
        for text in ["a".repeat(LONGEST_NAME + 1), "word ".repeat(60)] {
            assert!([Pass::First, Pass::Quick, Pass::Full, Pass::Recent].into_iter().all(|pass| !Query::new(&text).searchable(pass)));
        }
    }

    #[test]
    fn likely() {
        let file = |name, fit, opened, changed, times| Facts { name, folder: false, fit, opened, changed, times };
        let (plain, mut taste) = (HashMap::new(), HashMap::new());
        let points = |file: &Facts| super::points(file, &plain);
        assert!(points(&file("invoice 12.pdf", 1, None, 400.0, 0.0)) > points(&file("invoice.plist", 0, None, 400.0, 0.0)));
        assert!(points(&file("holiday.jpg", 0, None, 400.0, 0.0)) > points(&file("holiday.o", 0, None, 400.0, 0.0)));
        assert!(points(&Facts { folder: true, ..file("invoices", 0, None, 400.0, 0.0) }) > points(&file("invoices.log", 0, None, 400.0, 0.0)));
        assert!(points(&file("a.pdf", 0, Some(2.0), 300.0, 1.0)) > points(&file("a.pdf", 0, Some(200.0), 300.0, 1.0)));
        assert!(points(&file("a.pdf", 0, Some(90.0), 300.0, 12.0)) > points(&file("a.pdf", 0, Some(90.0), 300.0, 1.0)));
        assert!(points(&file("a.pdf", 0, Some(1.0), 1.0, 1.0)) > points(&file("a.pdf", 0, None, 1.0, 0.0)));
        assert!(points(&file("notes.json", 0, Some(0.5), 0.5, 30.0)) > points(&file("notes.pdf", 0, None, 400.0, 0.0)));
        taste.insert("rs".to_string(), 36.0);
        assert!(super::points(&file("main.rs", 1, None, 400.0, 0.0), &taste) > super::points(&file("main.txt", 1, None, 400.0, 0.0), &taste) - 5.0);
        assert!(super::points(&file("main.rs", 0, None, 400.0, 0.0), &taste) > super::points(&file("main.c", 0, None, 400.0, 0.0), &taste));
    }
    #[test]
    fn buried() {
        let buried = |path| super::buried(path, "/Users/me");
        assert!(!buried("/Users/me/Documents/Taxes 2025.pdf"));
        assert!(!buried("/Users/me/Library"));
        assert!(!buried("/Volumes/Stick/.hidden"));
        assert!(buried("/Users/me/Library/Caches/readme.txt"));
        assert!(buried("/Users/me/code/site/node_modules/left-pad/README.md"));
        assert!(buried("/Users/me/.config/fish/config.fish"));
        assert!(buried("/Applications/Safari.app/Contents/Info.plist"));
        assert!(buried("/usr/share/man/man1/ls.1"));
    }

    #[test]
    fn folders() {
        let home = home();
        assert_eq!(folder(&format!("{home}/Documents/a.pdf")), "~/Documents");
        assert_eq!(folder(&format!("{home}/a.pdf")), "~");
        assert_eq!(folder(&format!("{home}-old/Documents/a.pdf")), format!("{home}-old/Documents"));
        assert_eq!(folder("/Library/Fonts/a.ttf"), "/Library/Fonts");
    }
}
