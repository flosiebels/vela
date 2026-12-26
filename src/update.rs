//! Release builds use system curl. Only newer bundles meeting our designated requirement can replace us.

use crate::config;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSString, NSURL};
use std::ffi::{CString, c_char, c_void};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Poll, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecCodeCopySelf(flags: u32, code: *mut *mut c_void) -> i32;
    fn SecCodeCopyDesignatedRequirement(code: *mut c_void, flags: u32, requirement: *mut *mut c_void) -> i32;
    fn SecStaticCodeCreateWithPath(path: *const c_void, flags: u32, code: *mut *mut c_void) -> i32;
    fn SecStaticCodeCheckValidity(code: *mut c_void, flags: u32, requirement: *mut c_void) -> i32;
}

unsafe extern "C" {
    fn renamex_np(from: *const c_char, to: *const c_char, flags: u32) -> i32;
    fn dispatch_walltime(when: *const c_void, delta: i64) -> u64;
    fn dispatch_get_global_queue(quality: isize, flags: usize) -> *const c_void;
    fn dispatch_after_f(when: u64, queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

pub fn enabled() -> bool {
    cfg!(feature = "updates") && !config::test_instance()
}

pub const CHECK: u8 = 1;
pub const DOWNLOAD: u8 = 2;
pub const INSTALL: u8 = 3;

pub const MODES: [&str; 4] = ["manual", "check", "download", "install"];

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const LABEL: &str = concat!("Vela ", env!("CARGO_PKG_VERSION"));

// Check interval and retry delays in seconds.
const EVERY: u64 = 900;
const AGAIN: [u64; 6] = [10, 30, 60, 120, 300, EVERY];
const LATER: [u64; 5] = [60, 300, 900, 3600, 21600];

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Idle,
    Checking,
    Current,
    Failed,
    Found(String),
    Downloading(String),
    Ready(String),
}

struct Plan {
    checked: Option<SystemTime>,
    tried: Option<SystemTime>,
    misses: u32,
    held: Option<Held>,
}

// Never retry a rejected archive automatically.
struct Held {
    version: String,
    times: u32,
    since: SystemTime,
    refused: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Fetched {
    Here,
    Lost,
    Refused,
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static PLAN: Mutex<Plan> = Mutex::new(Plan { checked: None, tried: None, misses: 0, held: None });
// Serialize manual and automatic checks and downloads.
static WORK: Mutex<()> = Mutex::new(());
static STUCK: AtomicBool = AtomicBool::new(false);
static CHANGES: Mutex<Changes> = Mutex::new(Changes { revision: 0, listener: None });
static WATCHER: OnceLock<std::thread::Thread> = OnceLock::new();
static ALARM: AtomicUsize = AtomicUsize::new(0);
static UPDATED: AtomicBool = AtomicBool::new(false);
static UNSEEN: AtomicBool = AtomicBool::new(false);

pub fn state() -> State {
    crate::lock(&STATE).clone()
}

fn set(state: State) {
    *crate::lock(&STATE) = state;
    changed();
}

fn plan() -> std::sync::MutexGuard<'static, Plan> {
    crate::lock(&PLAN)
}

// There is one UI listener. Test the revision and register its waker under
// the same lock so updates arriving between frames cannot be missed.
struct Changes {
    revision: u64,
    listener: Option<Waker>,
}

impl Changes {
    fn advance(&mut self) -> Option<Waker> {
        self.revision = self.revision.wrapping_add(1);
        self.listener.take()
    }

    fn listen(&mut self, seen: u64, waker: &Waker) -> Poll<()> {
        if self.revision != seen {
            return Poll::Ready(());
        }
        self.listener = Some(waker.clone());
        Poll::Pending
    }
}

fn changed() {
    let listener = crate::lock(&CHANGES).advance();
    if let Some(listener) = listener {
        listener.wake();
    }
}

pub fn changes() -> u64 {
    crate::lock(&CHANGES).revision
}

pub async fn wait_for_change(seen: u64) {
    std::future::poll_fn(|cx| crate::lock(&CHANGES).listen(seen, cx.waker())).await;
}

fn wake() {
    if let Some(watcher) = WATCHER.get() {
        watcher.unpark();
    }
}

pub fn mode_changed() {
    wake();
    changed();
}

pub fn checked() -> Option<u64> {
    plan().checked.and_then(|at| at.duration_since(UNIX_EPOCH).ok()).map(|at| at.as_secs())
}

pub fn held() -> bool {
    matches!((state(), &plan().held), (State::Found(version), Some(held)) if held.version == version)
}

pub fn retried() -> bool {
    held() && plan().held.as_ref().is_some_and(|held| !held.refused)
}

fn pause(steps: &[u64], failures: u32) -> Duration {
    Duration::from_secs(steps[(failures.max(1) as usize - 1).min(steps.len() - 1)])
}

fn over(then: SystemTime, wait: Duration, now: SystemTime) -> bool {
    now.duration_since(then).map_or(true, |passed| passed >= wait)
}

impl Plan {
    fn interval(&self) -> Duration {
        if self.misses == 0 { Duration::from_secs(EVERY) } else { pause(&AGAIN, self.misses) }
    }

    fn wants(&self, now: SystemTime) -> bool {
        self.tried.is_none_or(|tried| over(tried, self.interval(), now))
    }

    // Until the next check, or until a download that failed may try again.
    fn rest(&self, found: Option<&str>, now: SystemTime) -> Duration {
        let left = |then: SystemTime, wait: Duration| now.duration_since(then).map_or(Duration::ZERO, |passed| wait.saturating_sub(passed));
        let check = self.tried.map_or(Duration::ZERO, |tried| left(tried, self.interval()));
        let held = self.held.as_ref().filter(|held| found == Some(&held.version) && !held.refused);
        held.map_or(check, |held| check.min(left(held.since, pause(&LATER, held.times))))
    }

    fn fetches(&self, version: &str, now: SystemTime) -> bool {
        self.held.as_ref().is_none_or(|held| held.version != version || !held.refused && over(held.since, pause(&LATER, held.times), now))
    }

    fn fetched(&mut self, version: &str, how: Fetched, now: SystemTime) {
        let times = self.held.as_ref().filter(|held| held.version == version).map_or(0, |held| held.times);
        self.held = (how != Fetched::Here).then(|| Held { version: version.into(), times: times + 1, since: now, refused: how == Fetched::Refused });
    }
}

impl State {
    pub fn offered(&self) -> Option<&str> {
        match self {
            State::Found(version) | State::Downloading(version) | State::Ready(version) => Some(version),
            _ => None,
        }
    }
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        match parts.next() {
            Some(part) if !part.is_empty() && part.len() < 6 && part.bytes().all(|digit| digit.is_ascii_digit()) => *number = part.parse().ok()?,
            Some(_) => return None,
            None => break,
        }
    }
    (parts.next().is_none() && !version.is_empty()).then_some(numbers)
}

fn newer(version: &str) -> bool {
    numbers(version).zip(numbers(VERSION)).is_some_and(|(theirs, ours)| theirs > ours)
}

fn tagged(address: &str) -> Option<String> {
    let version = address.trim().rsplit_once("/releases/tag/v")?.1;
    numbers(version).map(|_| version.to_string())
}

// SIGCHLD is ignored. Use stdout and filesystem results because exit status may be unavailable.
fn run(program: &str, arguments: &[&str]) -> String {
    let command = Command::new(program).args(arguments).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let (Ok(mut command), mut printed) = (command, String::new()) else { return String::new() };
    if let Some(mut output) = command.stdout.take() {
        let _ = output.read_to_string(&mut printed);
    }
    let _ = command.wait();
    printed
}

// Allow repository renames but reject redirects off-site or outside the releases path.
fn answer(landed: &str) -> Result<Option<String>, ()> {
    let landed = landed.trim();
    let site = &REPOSITORY[..REPOSITORY.match_indices('/').nth(2).map_or(REPOSITORY.len(), |slash| slash.0)];
    let path = landed.get(..site.len()).filter(|start| start.eq_ignore_ascii_case(site)).map(|_| &landed[site.len()..]).ok_or(())?;
    let mut parts = path.splitn(5, '/');
    match (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(""), Some(owner), Some(name), Some("releases"), rest) if !owner.is_empty() && !name.is_empty() => match rest {
            None => Ok(None),
            Some(rest) if rest.starts_with("tag/") => Ok(tagged(landed)),
            Some(_) => Err(()),
        },
        _ => Err(()),
    }
}

fn latest() -> Result<Option<String>, ()> {
    let address = format!("{REPOSITORY}/releases/latest");
    // Keep -q first to ignore user curl configuration.
    answer(&run("/usr/bin/curl", &[
        "-q", "-sIL", "--max-redirs", "5", "--connect-timeout", "10", "--max-time", "20",
        "--proto", "=https", "--proto-redir", "=https", "-o", "/dev/null", "-w", "%{url_effective}", &address,
    ]))
}

fn stage() -> PathBuf {
    config::dir().join("update")
}

fn staged() -> PathBuf {
    stage().join("Vela.app")
}

fn clear() {
    let _ = std::fs::remove_dir_all(stage());
}

fn unpack(archive: &Path) {
    run("/usr/bin/ditto", &["-x", "-k", &archive.to_string_lossy(), &stage().to_string_lossy()]);
}

fn fetch(version: &str) -> bool {
    clear();
    let _ = std::fs::create_dir_all(stage());
    let (archive, address) = (stage().join("Vela.zip"), format!("{REPOSITORY}/releases/download/v{version}/Vela.zip"));
    let ended = run("/usr/bin/curl", &[
        "-q", "-sfL", "--connect-timeout", "15", "--max-time", "900", "--max-filesize", "268435456",
        "--proto", "=https", "--proto-redir", "=https", "-w", "%{exitcode}", "-o", &archive.to_string_lossy(), &address,
    ]);
    unpack(&archive);
    let _ = std::fs::remove_file(archive);
    ended.trim() == "0"
}

fn bundle() -> Option<PathBuf> {
    let app = std::env::current_exe().ok()?.parent()?.parent()?.parent()?.to_path_buf();
    app.extension().is_some_and(|extension| extension == "app").then_some(app)
}

fn same(path: &Path) -> bool {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let (mut me, mut requirement, mut other) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: each call fills in an object for the caller to release, or leaves null and says why not.
    // An NSURL is a CFURL. The flags, 1 | 8 | 16, ask for every architecture, what is nested, and strictly.
    unsafe {
        let same = SecCodeCopySelf(0, &mut me) == 0
            && SecCodeCopyDesignatedRequirement(me, 0, &mut requirement) == 0
            && SecStaticCodeCreateWithPath(Retained::as_ptr(&url).cast(), 0, &mut other) == 0
            && SecStaticCodeCheckValidity(other, 1 | 8 | 16, requirement) == 0;
        [me, requirement, other].into_iter().filter(|object| !object.is_null()).for_each(|object| crate::CFRelease(object));
        same
    }
}

// Read directly because NSBundle caches metadata by path.
fn version_of(path: &Path) -> Option<String> {
    let file = NSString::from_str(&path.join("Contents/Info.plist").to_string_lossy());
    // SAFETY: NSDictionary's constructor and its getter, each returning an object or nil.
    unsafe {
        let info: Option<Retained<AnyObject>> = msg_send![class!(NSDictionary), dictionaryWithContentsOfFile: &*file];
        let version: Option<Retained<AnyObject>> = msg_send![&info?, objectForKey: &*NSString::from_str("CFBundleShortVersionString")];
        Some(version?.downcast::<NSString>().ok()?.to_string())
    }
}

// Reject symlinks whose targets could change after verification.
fn verified(path: &Path) -> Option<String> {
    let real = std::fs::symlink_metadata(path).is_ok_and(|found| found.is_dir());
    objc2::rc::autoreleasepool(|_| version_of(path).filter(|version| real && newer(version) && same(path)))
}

pub fn begin() {
    let mut state = crate::lock(&STATE);
    if state.offered().is_none() {
        *state = State::Checking;
        drop(state);
        changed();
    }
}

pub fn look() {
    let _work = crate::lock(&WORK);
    ask();
    wake();
}

fn glance() {
    let _work = crate::lock(&WORK);
    if config::get().updates >= CHECK && plan().wants(SystemTime::now()) {
        ask();
    }
}

fn ask() {
    begin();
    let before = state();
    let latest = latest();
    {
        let (mut plan, now) = (plan(), SystemTime::now());
        plan.tried = Some(now);
        match latest {
            Ok(_) => (plan.checked, plan.misses) = (Some(now), 0),
            Err(()) => plan.misses += 1,
        }
    }
    let found = match latest {
        Ok(Some(version)) if newer(&version) => {
            let here = matches!(&before, State::Ready(ready) if *ready == version) || verified(&staged()).as_ref() == Some(&version);
            if here { State::Ready(version) } else { State::Found(version) }
        }
        Ok(_) => State::Current,
        Err(()) if before.offered().is_some() => before,
        Err(()) => State::Failed,
    };
    // A manual download claimed during the check takes precedence.
    let claimed = {
        let mut state = crate::lock(&STATE);
        let next = after(&state, found);
        let claimed = matches!(next, State::Downloading(_));
        *state = next;
        claimed
    };
    if !claimed && state() == State::Current {
        clear();
    }
    changed();
}

fn after(now: &State, found: State) -> State {
    if matches!(now, State::Downloading(_)) { now.clone() } else { found }
}

pub fn claim() -> bool {
    let mut state = crate::lock(&STATE);
    let State::Found(version) = &*state else { return false };
    *state = State::Downloading(version.clone());
    drop(state);
    changed();
    true
}

pub fn download() {
    let _work = crate::lock(&WORK);
    get();
    wake();
}

fn get() {
    let (State::Found(version) | State::Downloading(version)) = state() else { return };
    set(State::Downloading(version.clone()));
    let came = fetch(&version);
    let here = verified(&staged()).as_ref() == Some(&version);
    let how = if here { Fetched::Here } else if came { Fetched::Refused } else { Fetched::Lost };
    plan().fetched(&version, how, SystemTime::now());
    if here {
        set(State::Ready(version));
    } else {
        clear();
        set(State::Found(version));
    }
}

pub fn follow() {
    if config::get().updates < DOWNLOAD {
        return;
    }
    let _work = crate::lock(&WORK);
    // The preference may have changed while a check held the worker lock.
    if config::get().updates >= DOWNLOAD && let State::Found(version) = state() && plan().fetches(&version, SystemTime::now()) {
        get();
    }
}

pub fn restore() {
    if enabled() && stage().exists() {
        match verified(&staged()) {
            Some(version) => set(State::Ready(version)),
            None => clear(),
        }
    }
}

// Sleep until something is due or wake() is called. Use wall time so checks overdue after sleep run on wake.
fn rest(time: Duration) {
    extern "C" fn ring(alarm: *mut c_void) {
        // A later alarm replaces this one.
        if ALARM.load(Ordering::Relaxed) == alarm as usize {
            wake();
        }
    }
    let (alarm, grace) = (ALARM.fetch_add(1, Ordering::Relaxed) + 1, Duration::from_secs(5));
    // SAFETY: libdispatch calls `ring` once with a number that is not a pointer to anything. 0x11 is QOS_CLASS_UTILITY.
    unsafe { dispatch_after_f(dispatch_walltime(std::ptr::null(), time.saturating_sub(grace).as_nanos() as i64), dispatch_get_global_queue(0x11, 0), alarm as *mut c_void, ring) };
    std::thread::park();
    // Whoever called wake() may be about to check, too.
    std::thread::sleep(grace);
}

pub fn watch() {
    if !enabled() {
        return;
    }
    let _ = WATCHER.set(std::thread::current());
    restore();
    loop {
        if config::get().updates >= CHECK {
            glance();
            follow();
        } else {
            // Settings runs an immediate check when automatic checks resume.
            while config::get().updates < CHECK {
                std::thread::park();
            }
        }
        let found = if let State::Found(version) = state() && config::get().updates >= DOWNLOAD { Some(version) } else { None };
        let time = plan().rest(found.as_deref(), SystemTime::now());
        rest(time);
    }
}

pub fn due() -> bool {
    enabled() && config::get().updates == INSTALL && matches!(state(), State::Ready(_)) && !STUCK.load(Ordering::Relaxed)
}

pub fn install() -> bool {
    let done = replace().is_some();
    STUCK.store(!done, Ordering::Relaxed);
    if let (false, State::Ready(version), false) = (done, state(), staged().exists()) {
        set(State::Found(version));
    }
    done
}

fn replace() -> Option<()> {
    let app = bundle()?;
    let folder = app.parent()?;
    let (new, old) = (folder.join(".Vela.new.app"), folder.join(".Vela.old.app"));
    // Recover a failed swap before removing leftover bundles.
    let tidy = || {
        if !app.exists() {
            let _ = std::fs::rename(&old, &app);
        }
        let _ = std::fs::remove_dir_all(&new);
        if app.exists() {
            let _ = std::fs::remove_dir_all(&old);
        }
    };
    tidy();
    // Stage on the destination volume for an atomic swap.
    if std::fs::rename(staged(), &new).is_err() {
        run("/usr/bin/ditto", &[&staged().to_string_lossy(), &new.to_string_lossy()]);
    }
    // Verify again after any cross-volume copy.
    let installed = verified(&new).is_some() && swap(&new, &app, &old);
    tidy();
    if !installed || !app.join("Contents/MacOS/vela").exists() {
        return None;
    }
    clear();
    Command::new("/usr/bin/open").args(["-g", "-n", &app.to_string_lossy(), "--args", "--updated"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    Some(())
}

fn swap(new: &Path, app: &Path, old: &Path) -> bool {
    if exchange(new, app) {
        return true;
    }
    if std::fs::rename(app, old).is_err() {
        return false;
    }
    if std::fs::rename(new, app).is_ok() {
        return true;
    }
    let _ = std::fs::rename(old, app);
    false
}

fn exchange(one: &Path, other: &Path) -> bool {
    let (Ok(one), Ok(other)) = (CString::new(one.as_os_str().as_bytes()), CString::new(other.as_os_str().as_bytes())) else { return false };
    // SAFETY: two C strings that live through the call; 2 is RENAME_SWAP.
    unsafe { renamex_np(one.as_ptr(), other.as_ptr(), 2) == 0 }
}

fn open(page: &str) {
    if config::preview() {
        return;
    }
    crate::native::open(format!("{REPOSITORY}/releases/{page}"));
}

pub fn open_page() {
    open("latest");
}

pub fn open_notes(version: &str) {
    if numbers(version).is_some() {
        open(&format!("tag/v{version}"));
    }
}

pub fn arrive() {
    UPDATED.store(true, Ordering::Relaxed);
    UNSEEN.store(true, Ordering::Relaxed);
    changed();
}

pub fn updated() -> bool {
    UPDATED.load(Ordering::Relaxed)
}

pub fn arrived() -> bool {
    UNSEEN.load(Ordering::Relaxed)
}

pub fn seen() {
    if UNSEEN.swap(false, Ordering::Relaxed) {
        changed();
    }
}

// --shot accepts VELA_UPDATE values such as found:0.2.0.
pub fn pose() {
    let Ok(posed) = std::env::var("VELA_UPDATE") else { return };
    let (what, version) = posed.split_once(':').map_or((posed.as_str(), "9.9.9".to_string()), |(what, version)| (what, version.to_string()));
    let hour = SystemTime::now() - Duration::from_secs(3600);
    plan().checked = Some(hour);
    set(match what {
        "checking" => State::Checking,
        "current" => State::Current,
        "failed" => State::Failed,
        "found" => State::Found(version),
        "held" | "refused" => {
            plan().held = Some(Held { version: version.clone(), times: 1, since: hour, refused: what == "refused" });
            State::Found(version)
        }
        "downloading" => State::Downloading(version),
        "ready" => State::Ready(version),
        "updated" => {
            arrive();
            State::Current
        }
        _ => {
            plan().checked = None;
            State::Idle
        }
    });
}

fn try_watching() {
    std::thread::spawn(watch);
    let (began, mut told) = (std::time::Instant::now(), None);
    loop {
        if told != Some(changes()) {
            told = Some(changes());
            println!("{:>5} s  {:?}{}", began.elapsed().as_secs(), state(), if held() { ", which could not be fetched" } else { "" });
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub fn try_out(archive: Option<&str>) {
    println!("Vela {VERSION}, {}", bundle().map_or("not run from an app".into(), |app| format!("run from {}", app.display())));
    if !enabled() {
        return println!("built without the `updates` feature: this copy does not look for newer versions");
    }
    println!("updates: {}", MODES[config::get().updates.min(INSTALL) as usize]);
    match archive {
        Some("watch") => try_watching(),
        Some(archive) => {
            clear();
            let _ = std::fs::create_dir_all(stage());
            unpack(Path::new(archive));
            let (version, verified) = (version_of(&staged()), verified(&staged()));
            if verified.is_none() {
                clear();
            }
            match (version, verified) {
                (_, Some(version)) => println!("{archive}: Vela {version}, newer and the same app as this one: ready to install"),
                (Some(version), None) if !newer(&version) => println!("{archive}: Vela {version}, which is not newer: refused"),
                (Some(version), None) => println!("{archive}: Vela {version}, but not the same app as this one, or not intact: refused"),
                (None, None) => println!("{archive}: no Vela.app in it: refused"),
            }
        }
        None => {
            match latest() {
                Ok(Some(version)) => println!("latest release: {version}{}", if newer(&version) { ", which is newer" } else { "" }),
                Ok(None) => println!("latest release: none with a version for a name"),
                Err(()) => println!("latest release: no answer from {REPOSITORY}"),
            }
            match verified(&staged()) {
                Some(version) => println!("fetched and ready to install: {version}"),
                None => println!("fetched and ready to install: nothing"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_listener_handles_early_and_coalesced_changes() {
        use std::sync::Arc;
        struct Notified(AtomicBool);
        impl std::task::Wake for Notified {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let mut changes = Changes { revision: 0, listener: None };
        let notified = Arc::new(Notified(AtomicBool::new(false)));
        let waker = &Waker::from(notified.clone());
        assert!(changes.advance().is_none());
        assert_eq!(changes.listen(0, waker), Poll::Ready(()));
        assert_eq!(changes.listen(1, waker), Poll::Pending);
        changes.advance().unwrap().wake();
        assert!(notified.0.load(Ordering::Relaxed));
        assert!(changes.advance().is_none());
        assert_eq!(changes.listen(1, waker), Poll::Ready(()));
        assert_eq!(changes.listen(3, waker), Poll::Pending);
    }

    #[test]
    fn swapping() {
        let at = std::env::temp_dir().join(format!("vela-swap-{}", std::process::id()));
        let (new, app, old) = (at.join("new"), at.join("app"), at.join("old"));
        let fresh = || {
            let _ = std::fs::remove_dir_all(&at);
            for (folder, what) in [(&new, "new"), (&app, "app")] {
                std::fs::create_dir_all(folder).unwrap();
                std::fs::write(folder.join("is"), what).unwrap();
            }
        };
        let is = |folder: &Path| std::fs::read_to_string(folder.join("is")).unwrap_or_default();
        fresh();
        assert!(exchange(&new, &app));
        assert_eq!((is(&new), is(&app)), ("app".into(), "new".into()));
        assert!(!exchange(&new, &at.join("nothing")) && is(&new) == "app");
        fresh();
        assert!(swap(&new, &app, &old));
        assert_eq!(is(&app), "new");
        assert!(is(&new) == "app" || is(&old) == "app");
        fresh();
        std::fs::remove_dir_all(&new).unwrap();
        assert!(!swap(&new, &app, &old));
        assert!(is(&app) == "app" && !old.exists());
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn versions() {
        assert_eq!(numbers("0.2.0"), Some([0, 2, 0]));
        assert_eq!(numbers("1.4"), Some([1, 4, 0]));
        assert_eq!(numbers("12"), Some([12, 0, 0]));
        for wrong in ["", "v1.0", "1..0", "1.0.0.0", "1.0-beta", "1.a", "../..", "1.0.", "1000000.0"] {
            assert_eq!(numbers(wrong), None, "{wrong}");
        }
        assert!(numbers("0.10.0") > numbers("0.9.9"));
        assert!(newer("999.0.0") && !newer(VERSION) && !newer("0.0.1") && !newer("nonsense"));
    }

    #[test]
    fn releases() {
        assert_eq!(tagged("https://github.com/flosiebels/vela/releases/tag/v0.2.0\n").as_deref(), Some("0.2.0"));
        assert_eq!(tagged("https://github.com/flosiebels/vela/releases"), None);
        assert_eq!(tagged("https://github.com/flosiebels/vela/releases/tag/nightly"), None);
        assert_eq!(tagged("https://github.com/flosiebels/vela/releases/tag/v1.0/../../x"), None);
        assert_eq!(tagged(""), None);
    }

    #[test]
    fn answers() {
        let repository = "https://github.com/flosiebels/vela";
        assert_eq!(answer(&format!("{repository}/releases/tag/v0.2.0\n")), Ok(Some("0.2.0".into())));
        assert_eq!(answer(&format!("{}/releases/tag/v0.2.0", repository.to_uppercase())), Ok(Some("0.2.0".into())));
        assert_eq!(answer(&format!("{repository}/releases")), Ok(None));
        assert_eq!(answer(&format!("{repository}/releases/tag/nightly")), Ok(None));
        assert_eq!(answer("https://github.com/someone/sail/releases/tag/v0.3.0"), Ok(Some("0.3.0".into())));
        let wrong = [
            "",
            "https://github.com/flosiebels/vela/releases/latest",
            "https://login.hotel.example/?to=github.com",
            "https://github.com.hotel.example/flosiebels/vela/releases/tag/v9.0.0",
            "http://github.com/flosiebels/vela/releases/tag/v9.0.0",
            "https://github.com/login",
            "https://github.com/flosiebels/vela",
            "https://github.com/flosiebels/vela/releases/download/v9.0.0/Vela.zip",
        ];
        for wrong in wrong {
            assert_eq!(answer(wrong), Err(()), "{wrong}");
        }
    }

    #[test]
    fn pauses() {
        let seconds = |steps: &[u64], failures| pause(steps, failures).as_secs();
        assert_eq!((1..=8).map(|failures| seconds(&AGAIN, failures)).collect::<Vec<_>>(), [10, 30, 60, 120, 300, 900, 900, 900]);
        assert_eq!((1..=7).map(|failures| seconds(&LATER, failures)).collect::<Vec<_>>(), [60, 300, 900, 3600, 21600, 21600, 21600]);
        assert_eq!(seconds(&AGAIN, 0), 10);
    }

    #[test]
    fn plans() {
        let (then, after) = (UNIX_EPOCH + Duration::from_secs(1_000_000), |seconds: u64| UNIX_EPOCH + Duration::from_secs(1_000_000 + seconds));
        let mut plan = Plan { checked: None, tried: None, misses: 0, held: None };
        assert!(plan.wants(then));
        plan.tried = Some(then);
        assert!(!plan.wants(after(899)) && plan.wants(after(900)));
        plan.misses = 1;
        assert!(!plan.wants(after(9)) && plan.wants(after(10)));
        plan.misses = 3;
        assert!(!plan.wants(after(59)) && plan.wants(after(60)));
        plan.misses = 50;
        assert!(!plan.wants(after(899)) && plan.wants(after(900)));
        assert!(plan.wants(then - Duration::from_secs(5000)));

        assert!(plan.fetches("0.2.0", then));
        plan.fetched("0.2.0", Fetched::Lost, then);
        assert!(!plan.fetches("0.2.0", after(59)) && plan.fetches("0.2.0", after(60)) && plan.fetches("0.3.0", then));
        (1..4).for_each(|_| plan.fetched("0.2.0", Fetched::Lost, then));
        assert!(!plan.fetches("0.2.0", after(3599)) && plan.fetches("0.2.0", after(3600)));
        plan.fetched("0.2.0", Fetched::Refused, then);
        assert!(!plan.fetches("0.2.0", after(10_000_000)) && plan.fetches("0.3.0", then));
        plan.fetched("0.3.0", Fetched::Lost, then);
        assert!(!plan.fetches("0.3.0", after(59)) && plan.fetches("0.3.0", after(60)));
        plan.fetched("0.3.0", Fetched::Here, then);
        assert!(plan.held.is_none() && plan.fetches("0.3.0", then));
    }

    #[test]
    fn sleeps_until_something_is_due() {
        let (then, after) = (UNIX_EPOCH + Duration::from_secs(1_000_000), |seconds: u64| UNIX_EPOCH + Duration::from_secs(1_000_000 + seconds));
        let mut plan = Plan { checked: None, tried: None, misses: 0, held: None };
        assert_eq!(plan.rest(None, then), Duration::ZERO);
        plan.tried = Some(then);
        assert_eq!(plan.rest(None, after(100)), Duration::from_secs(800));
        plan.misses = 1;
        assert_eq!(plan.rest(None, after(4)), Duration::from_secs(6));
        assert_eq!(plan.rest(None, after(5000)), Duration::ZERO);
        // Someone set the clock back.
        assert_eq!(plan.rest(None, then - Duration::from_secs(5000)), Duration::ZERO);
        plan.misses = 0;
        plan.fetched("0.2.0", Fetched::Lost, then);
        assert_eq!(plan.rest(Some("0.2.0"), after(10)), Duration::from_secs(50));
        assert_eq!(plan.rest(Some("0.3.0"), after(10)), Duration::from_secs(890));
        plan.fetched("0.2.0", Fetched::Refused, then);
        assert_eq!(plan.rest(Some("0.2.0"), after(10)), Duration::from_secs(890));
        // Nothing can be due without a check or a download that would go ahead.
        for seconds in [0, 59, 60, 899, 900, 5000] {
            let now = after(seconds);
            assert_eq!(plan.rest(None, now).is_zero(), plan.wants(now));
        }
    }

    #[test]
    fn looks() {
        assert_eq!(after(&State::Checking, State::Found("0.2.0".into())), State::Found("0.2.0".into()));
        assert_eq!(after(&State::Found("0.2.0".into()), State::Current), State::Current);
        let fetching = State::Downloading("0.2.0".into());
        for found in [State::Found("0.2.0".into()), State::Current, State::Failed] {
            assert_eq!(after(&fetching, found), fetching);
        }
    }

    #[test]
    fn offers() {
        assert_eq!(State::Ready("0.2.0".into()).offered(), Some("0.2.0"));
        assert_eq!(State::Current.offered(), None);
    }
}
