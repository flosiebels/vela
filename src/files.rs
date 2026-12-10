//! Files and folders, found through Spotlight: the index macOS keeps of this
//! Mac. Nothing is read from disk here and no file is opened, so no permission
//! is needed; what Spotlight is told not to index is not found.
//!
//! What is found is put in order by how likely it is wanted (see `points`): by how well
//! the name fits, what kind of file it is, and how much and how lately it was used.

use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSString};
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::task::{Context, Poll, Waker};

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
    fn MDQueryGetResultCount(query: *mut c_void) -> isize;
    fn MDQueryGetAttributeValueOfResultAtIndex(query: *mut c_void, name: *const c_void, index: isize) -> *const c_void;
    fn CFDateGetAbsoluteTime(date: *const c_void) -> f64;
    fn CFAbsoluteTimeGetCurrent() -> f64;
    fn CFNumberGetValue(number: *const c_void, kind: isize, value: *mut f64) -> u8;
    fn CFRelease(object: *mut c_void);
}

/// How many files are shown, and how many of the best candidates are asked where they are.
const SHOWN: usize = 30;
const QUICK: isize = 40;
const WEIGHED: usize = 600;

/// How Spotlight is asked. Its answers come the sooner the fewer names it has to look at, so
/// it is asked up to three times for one text, and each answer is shown as it comes:
/// `Used` and `Quick` at every key, then `Full` or `Recent` once the typing pauses.
#[derive(Clone, Copy, PartialEq)]
pub enum Pass {
    Used,   // a word of the name starts like this, and it was opened in the last year: 9 ms, whatever the letters
    Quick,  // a word of the name starts like this, a screenful of them: 5 ms for letters asked about lately, 25 to 800 ms otherwise
    Full,   // the name has it anywhere: 25 ms and more
    Recent, // as `Used`, or changed in the last month: for letters that more names start with than `Quick` looked at
}

pub struct Found {
    pub name: String,   // the file's name
    pub path: String,
    pub folder: String, // where it is, with the home folder as `~`
    pub kind: String,   // its content type, such as "com.adobe.pdf": picks the icon
    points: f32,        // how likely it is the one that is wanted, see `points`
    used: f64,          // when it was last opened, or else changed
    buried: bool,       // in a folder that programs keep for themselves
}

/// A string the query gathered for its result number `index`.
fn string(search: *mut c_void, name: *const c_void, index: isize) -> Option<String> {
    // SAFETY: the attributes asked for are strings or missing, and belong to the query, which outlives this.
    let value = unsafe { MDQueryGetAttributeValueOfResultAtIndex(search, name, index).cast::<NSString>().as_ref() }?;
    Some(value.to_string())
}

/// A date the query gathered for its result number `index`, in seconds.
fn date(search: *mut c_void, name: *const c_void, index: isize) -> Option<f64> {
    // SAFETY: the attributes asked for are dates or missing.
    unsafe {
        let value = MDQueryGetAttributeValueOfResultAtIndex(search, name, index);
        (!value.is_null()).then(|| CFDateGetAbsoluteTime(value))
    }
}

/// A number the query gathered for its result number `index`.
fn number(search: *mut c_void, name: *const c_void, index: isize) -> Option<f64> {
    let mut number = 0.0;
    // SAFETY: the attribute asked for is a number or missing; 13 is the type of a double.
    unsafe {
        let value = MDQueryGetAttributeValueOfResultAtIndex(search, name, index);
        (!value.is_null() && CFNumberGetValue(value, 13, &mut number) != 0).then_some(number)
    }
}

/// What people keep, and look for by its name.
const DOCUMENTS: &[&str] = &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "pages", "numbers", "key", "txt", "md", "rtf", "csv", "odt", "ods", "odp"];
/// What they look at, listen to and pass on.
const MEDIA: &[&str] = &["png", "jpg", "jpeg", "heic", "gif", "webp", "svg", "tiff", "psd", "ai", "fig", "sketch", "mov", "mp4", "mp3", "m4a", "wav", "zip", "dmg", "epub", "html"];

/// What is known about a file before it is asked where it is.
struct Facts<'a> {
    name: &'a str,       // in lowercase
    folder: bool,
    fit: u8,             // 0: the name starts with what was typed, 1: has it as typed, 2: has it Spotlight's way
    opened: Option<f64>, // days since it was last opened, by whatever app
    changed: f64,        // days since it was last changed
    times: f64,          // how often it was opened, as far as macOS counted
}

/// How likely a file is the one that is wanted, in points. Up to 50 for how its name fits,
/// 40 for a kind of file people look for by name (25 for pictures and the like), up to 40 for
/// a kind this user opens through Vela (`taste`), up to 30 for having been opened lately (15
/// for having been changed), which halves every month, and up to 40 for being opened often.
fn points(file: &Facts, taste: &HashMap<String, f32>) -> f32 {
    let kind = crate::learn::extension(file.name);
    let common = if file.folder || DOCUMENTS.contains(&kind.as_str()) { 40.0 } else if MEDIA.contains(&kind.as_str()) { 25.0 } else { 0.0 };
    let lately = |days: f64, most: f64| (most * 0.5f64.powf(days.max(0.0) / 30.0)) as f32;
    let often = (10.0 * (1.0 + file.times.max(0.0)).log2()).min(40.0) as f32;
    [50.0, 25.0, 0.0][file.fit.min(2) as usize] + common + taste.get(&kind).copied().unwrap_or(0.0) + file.opened.map_or(lately(file.changed, 15.0), |days| lately(days, 30.0)) + often
}

/// Whether a file is one of the many that programs keep for themselves: inside a hidden
/// folder, a Library, an app or a package of code. Those are found, but listed last.
fn buried(path: &str, home: &str) -> bool {
    let inside = path.strip_prefix(home).unwrap_or(path);
    let system = ["/Library/", "/System/", "/usr/", "/private/", "/opt/", "/bin/", "/sbin/"].iter().any(|start| inside.starts_with(start));
    let folders = inside.rsplit_once('/').map_or("", |split| split.0);
    system || folders.split('/').any(|folder| folder.starts_with('.') || ["node_modules", "target", "DerivedData", "__pycache__", "Pods", "venv"].contains(&folder) || [".app", ".framework", ".bundle", ".photoslibrary"].iter().any(|end| folder.ends_with(end)))
}

/// The user's folder, as the paths of what is in it start.
fn home() -> String {
    crate::config::home().to_string_lossy().into_owned()
}

/// The folder a file is in, as it is shown: "~" stands for the user's own.
pub fn folder(path: &str) -> String {
    let (folder, home) = (path.rsplit_once('/').map_or("", |split| split.0), home());
    match folder.strip_prefix(&home) {
        // Inside the user's folder, not beside it in one whose name starts the same.
        Some(inside) if !home.is_empty() && (inside.is_empty() || inside.starts_with('/')) => format!("~{inside}"),
        _ => folder.to_string(),
    }
}

/// The files and folders whose names match every word of `text` the way `pass` says, and
/// whether Spotlight knows more of them than it was allowed to gather. The likeliest come
/// first (see `points`; `taste` is what the user's own choices add to that), and those buried
/// in a program's own folders after those in plain sight. Waits for Spotlight: not for the main thread.
pub fn search(text: &str, pass: Pass, taste: &HashMap<String, f32>) -> (Vec<Found>, bool) {
    let words: Vec<String> = text.split_whitespace().map(|word| word.replace(['\\', '"', '\'', '*'], "")).filter(|word| !word.is_empty()).collect();
    if words.iter().map(String::len).sum::<usize>() < 2 {
        return (Vec::new(), false); // one letter matches half the disk
    }
    // Whatever the case and the accents. Apps are listed already; what the system files away
    // for itself is of no interest.
    let mut query: String = match pass {
        Pass::Full => words.iter().map(|word| format!("kMDItemDisplayName == \"*{word}*\"cd && ")).collect(),
        _ => words.iter().map(|word| format!("kMDItemDisplayName == \"{word}*\"cdw && ")).collect(),
    };
    query.push_str(match pass {
        Pass::Used => "kMDItemLastUsedDate >= $time.today(-365) && ",
        Pass::Recent => "(kMDItemFSContentChangeDate >= $time.today(-30) || kMDItemLastUsedDate >= $time.today(-365)) && ",
        _ => "",
    });
    query.push_str("kMDItemSupportFileType != \"MDSystemFile\" && kMDItemContentType != \"com.apple.application-bundle\"");
    // The fewer files Spotlight gathers, the sooner it answers.
    let most = if pass == Pass::Quick { QUICK } else { 1500 };
    let home = home();
    let lower = text.trim().to_lowercase();
    let (mut found, mut more) = (Vec::new(), false);
    // SAFETY: Spotlight's C interface, used as documented: strings and arrays are passed as their
    // Core Foundation twins, and the query is released once, after the last look at what it found.
    unsafe {
        // Asked for along with the search, these come in one go.
        let count = NSString::from_str("kMDItemUseCount"); // how often a file was opened: kept by macOS, named in no header
        let count: *const c_void = Retained::as_ptr(&count).cast();
        let wanted = NSArray::from_slice(&[kMDItemFSName, kMDItemContentType, kMDItemLastUsedDate, kMDItemFSContentChangeDate, count].map(|name| &*name.cast::<NSString>()));
        let (now, day) = (CFAbsoluteTimeGetCurrent(), 86400.0);
        let search = MDQueryCreate(std::ptr::null(), Retained::as_ptr(&NSString::from_str(&query)).cast(), Retained::as_ptr(&wanted).cast(), std::ptr::null());
        if search.is_null() {
            return (found, more);
        }
        MDQuerySetMaxCount(search, most);
        if MDQueryExecute(search, 1) != 0 {
            let gathered = MDQueryGetResultCount(search);
            more = gathered >= most;
            let mut candidates = Vec::with_capacity(gathered as usize);
            for index in 0..gathered {
                let name = string(search, kMDItemFSName, index).unwrap_or_default().to_lowercase();
                let fit = if name.starts_with(&lower) { 0 } else if words.iter().all(|word| name.contains(&word.to_lowercase())) { 1 } else { 2 };
                let (opened, changed) = (date(search, kMDItemLastUsedDate, index), date(search, kMDItemFSContentChangeDate, index).unwrap_or(0.0));
                let folder = string(search, kMDItemContentType, index).is_some_and(|kind| kind == "public.folder");
                let facts = Facts { name: &name, folder, fit, opened: opened.map(|at| (now - at) / day), changed: (now - changed) / day, times: number(search, count, index).unwrap_or(0.0) };
                candidates.push((points(&facts, taste), opened.unwrap_or(changed), index));
            }
            candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1)));
            // Where a file is, Spotlight tells one file at a time: the best ones are asked about,
            // until enough of them are in plain sight.
            for (points, used, index) in candidates.into_iter().take(WEIGHED) {
                let Some(path) = Retained::from_raw(MDItemCopyAttribute(MDQueryGetResultAtIndex(search, index), kMDItemPath).cast::<NSString>()) else { continue };
                let path = path.to_string();
                let name = path.rsplit_once('/').map_or(path.as_str(), |split| split.1).to_string();
                let buried = buried(&path, &home);
                found.push(Found { name, folder: folder(&path), kind: string(search, kMDItemContentType, index).unwrap_or_default(), points, used, buried, path });
                if found.iter().filter(|file| !file.buried).count() == SHOWN {
                    break;
                }
            }
        }
        CFRelease(search);
    }
    (merge(found, Vec::new()), more)
}

/// Asks Spotlight something for the first time, which takes 30 ms longer than any time after.
pub fn warm() {
    search("warm up", Pass::Used, &HashMap::new());
}

/// The number of the search the launcher wants answered now. What was asked for an earlier
/// one and has not been looked for yet is not looked for any more.
pub static ASKED: AtomicU64 = AtomicU64::new(0);

/// How many threads ask Spotlight for the launcher. A question that is being asked cannot be
/// taken back, and some take most of a second: this many can be waited for while the two of
/// the latest key press are asked at once.
const ASKING: usize = 12;

/// What a search will come to that Spotlight is asked for on another thread.
pub struct Answer(Arc<Mutex<Slot>>);

/// The answer, once it is there, and whom to tell that it is.
type Slot = (Option<(Vec<Found>, bool)>, Option<Waker>);

struct Question {
    text: String,
    pass: Pass,
    taste: Arc<HashMap<String, f32>>,
    asked: u64,
    answer: Arc<Mutex<Slot>>,
}

impl Future for Answer {
    type Output = (Vec<Found>, bool);

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = self.0.lock().unwrap();
        match slot.0.take() {
            Some(found) => Poll::Ready(found),
            None => {
                slot.1 = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// Asks as `search` does, for the launcher's search number `asked`, on one of a few threads
/// kept for nothing else. Spotlight is waited for, and a thread that waits must not be one of
/// those that everything else in the background runs on: there are only so many of them, and
/// with every one of them waiting for Spotlight, its answers did not get through either. A
/// question that more typing has overtaken before its turn came is not asked: it comes to nothing.
pub fn ask(text: String, pass: Pass, taste: Arc<HashMap<String, f32>>, asked: u64) -> Answer {
    static WAITING: (Mutex<VecDeque<Question>>, Condvar) = (Mutex::new(VecDeque::new()), Condvar::new());
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        for _ in 0..ASKING {
            std::thread::spawn(|| {
                loop {
                    let mut waiting = WAITING.0.lock().unwrap();
                    let question = loop {
                        match waiting.pop_front() {
                            Some(question) => break question,
                            None => waiting = WAITING.1.wait(waiting).unwrap(),
                        }
                    };
                    drop(waiting);
                    let wanted = question.asked == ASKED.load(Ordering::Relaxed);
                    // What Spotlight's interface leaves behind on a thread goes after each question.
                    let found = if wanted { objc2::rc::autoreleasepool(|_| search(&question.text, question.pass, &question.taste)) } else { (Vec::new(), false) };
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
    WAITING.0.lock().unwrap().push_back(Question { text, pass, taste, asked, answer: answer.clone() });
    WAITING.1.notify_one();
    Answer(answer)
}

/// Two answers to the same question as one: each file once, the best first.
pub fn merge(mut files: Vec<Found>, more: Vec<Found>) -> Vec<Found> {
    for file in more {
        if files.iter().all(|known| known.path != file.path) {
            files.push(file);
        }
    }
    files.sort_by(|a, b| a.buried.cmp(&b.buried).then(b.points.total_cmp(&a.points)).then(b.used.total_cmp(&a.used)));
    files.truncate(SHOWN);
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overtaken() {
        // Hundreds of questions at once, as a text typed in a burst asks them, all but the last
        // overtaken: each gets its answer, nothing, and the threads that ask are free again.
        ASKED.store(7, Ordering::Relaxed);
        let mut answers: Vec<Answer> = (0..600).map(|_| ask("overtaken".into(), Pass::Used, Arc::default(), 6)).collect();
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
    fn likely() {
        let file = |name, fit, opened, changed, times| Facts { name, folder: false, fit, opened, changed, times };
        let (plain, mut taste) = (HashMap::new(), HashMap::new());
        let points = |file: &Facts| super::points(file, &plain);
        // A document comes before a file of some program's, even one whose name fits better.
        assert!(points(&file("invoice 12.pdf", 1, None, 400.0, 0.0)) > points(&file("invoice.plist", 0, None, 400.0, 0.0)));
        assert!(points(&file("holiday.jpg", 0, None, 400.0, 0.0)) > points(&file("holiday.o", 0, None, 400.0, 0.0)));
        assert!(points(&Facts { folder: true, ..file("invoices", 0, None, 400.0, 0.0) }) > points(&file("invoices.log", 0, None, 400.0, 0.0)));
        // Of two alike, the one opened lately, or often, comes first; having been opened is worth more than having been changed.
        assert!(points(&file("a.pdf", 0, Some(2.0), 300.0, 1.0)) > points(&file("a.pdf", 0, Some(200.0), 300.0, 1.0)));
        assert!(points(&file("a.pdf", 0, Some(90.0), 300.0, 12.0)) > points(&file("a.pdf", 0, Some(90.0), 300.0, 1.0)));
        assert!(points(&file("a.pdf", 0, Some(1.0), 1.0, 1.0)) > points(&file("a.pdf", 0, None, 1.0, 0.0)));
        // A file in daily use beats a document nobody opened in a year.
        assert!(points(&file("notes.json", 0, Some(0.5), 0.5, 30.0)) > points(&file("notes.pdf", 0, None, 400.0, 0.0)));
        // What the user opens through Vela counts for its kind.
        taste.insert("rs".to_string(), 36.0);
        assert!(super::points(&file("main.rs", 1, None, 400.0, 0.0), &taste) > super::points(&file("main.txt", 1, None, 400.0, 0.0), &taste) - 5.0);
        assert!(super::points(&file("main.rs", 0, None, 400.0, 0.0), &taste) > super::points(&file("main.c", 0, None, 400.0, 0.0), &taste));
    }
    #[test]
    fn buried() {
        let buried = |path| super::buried(path, "/Users/me");
        assert!(!buried("/Users/me/Documents/Taxes 2025.pdf"));
        assert!(!buried("/Users/me/Library")); // the folder itself, not what is in it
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
        assert_eq!(folder(&format!("{home}-old/Documents/a.pdf")), format!("{home}-old/Documents")); // beside it, not in it
        assert_eq!(folder("/Library/Fonts/a.ttf"), "/Library/Fonts");
    }
}

