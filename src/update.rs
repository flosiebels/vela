//! Newer versions of Vela: looking for one, fetching it, and putting it in this one's place.
//!
//! Only a release has this (the `updates` feature, which `release.sh` switches on); a copy built
//! from source is the builder's to renew. Where a newer version comes from is GitHub: asking for
//! the latest release there is answered with a redirect to it, and its name is the version.
//! macOS's own `curl` does the asking and the fetching, so Vela itself still opens no connection.
//!
//! What was fetched is installed only if macOS takes it for the same app as this one: signed by
//! the same developer under the same name. That is also what lets it keep the permissions this
//! one was given. And it has to be newer, so that nobody can pass off an old release as an update.

use crate::config;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSString, NSURL};
use std::ffi::{CString, c_char, c_void};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecCodeCopySelf(flags: u32, code: *mut *mut c_void) -> i32;
    fn SecCodeCopyDesignatedRequirement(code: *mut c_void, flags: u32, requirement: *mut *mut c_void) -> i32;
    fn SecStaticCodeCreateWithPath(path: *const c_void, flags: u32, code: *mut *mut c_void) -> i32;
    fn SecStaticCodeCheckValidity(code: *mut c_void, flags: u32, requirement: *mut c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *mut c_void);
}

unsafe extern "C" {
    fn renamex_np(from: *const c_char, to: *const c_char, flags: u32) -> i32;
}

/// Whether this build renews itself.
pub const ENABLED: bool = cfg!(feature = "updates");

/// How much of it happens unasked, as `Config::updates` has it. Each does what the ones before it do.
// 0, "manual": nothing. A newer version is looked for when the user says so.
pub const CHECK: u8 = 1; // looking for one, when Vela starts and every quarter of an hour
pub const DOWNLOAD: u8 = 2; // and fetching it
pub const INSTALL: u8 = 3; // and putting it in place, once no window of Vela's is open

/// The same, as the settings file has them.
pub const MODES: [&str; 4] = ["manual", "check", "download", "install"];

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long after GitHub answered it is asked again, in seconds.
const EVERY: u64 = 900;
/// How long after it did not: soon at first, since a Mac that just woke or started is on its
/// network within moments, then ever later. The last of them counts from then on.
const AGAIN: [u64; 6] = [10, 30, 60, 120, 300, EVERY];
/// The same for a version that could not be fetched: its release may lack the archive for now.
const LATER: [u64; 5] = [60, 300, 900, 3600, 21600];

/// What is known of a newer version.
#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Idle,                // nothing: it was not looked for yet
    Checking,            // it is being looked for
    Current,             // there is none
    Failed,              // GitHub did not answer
    Found(String),       // there is one, with this version; not here yet, or it could not be fetched (see `held`)
    Downloading(String), // it is being fetched
    Ready(String),       // it is here, and is the same app as this one
}

/// When Vela looks and fetches unasked: what came of it so far says when it is time again.
struct Plan {
    checked: Option<SystemTime>, // when GitHub last answered
    tried: Option<SystemTime>,   // when it was last asked
    misses: u32,                 // how often in a row it has not answered since
    held: Option<Held>,          // a version that could not be fetched
}

/// A version that could not be fetched, how often by now, and when last. `refused` if all of
/// it came and it is not the same app as this one: fetching it again would bring the same.
struct Held {
    version: String,
    times: u32,
    since: SystemTime,
    refused: bool,
}

/// How fetching a version went.
#[derive(Clone, Copy, PartialEq)]
enum Fetched {
    Here,    // it came, and is the same app as this one
    Lost,    // not all of it came: the connection, or a release that lacks its archive for now
    Refused, // all of it came, and it is not
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static PLAN: Mutex<Plan> = Mutex::new(Plan { checked: None, tried: None, misses: 0, held: None });
/// One thing at a time: a look of Vela's own and one the user asked for do not fetch side by side.
static WORK: Mutex<()> = Mutex::new(());
/// Putting the newer version in place did not work: not tried again unasked.
static STUCK: AtomicBool = AtomicBool::new(false);
/// Counts what changed here, for those who show it and were not the ones to change it.
static CHANGES: AtomicU64 = AtomicU64::new(0);
/// This Vela was started by the version before it, which it took the place of: for as long as
/// it runs, and until the launcher has said so.
static UPDATED: AtomicBool = AtomicBool::new(false);
static UNSEEN: AtomicBool = AtomicBool::new(false);

pub fn state() -> State {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

fn set(state: State) {
    *STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
    changed();
}

fn plan() -> std::sync::MutexGuard<'static, Plan> {
    PLAN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn changed() {
    CHANGES.fetch_add(1, Ordering::Relaxed);
}

/// A number that is another one whenever something about a newer version changed.
pub fn changes() -> u64 {
    CHANGES.load(Ordering::Relaxed)
}

/// When GitHub last answered, in seconds since 1970. `None` if it was not asked yet, or never answered.
pub fn checked() -> Option<u64> {
    plan().checked.and_then(|at| at.duration_since(UNIX_EPOCH).ok()).map(|at| at.as_secs())
}

/// Whether the version on offer could not be fetched when that was last tried.
pub fn held() -> bool {
    matches!((state(), &plan().held), (State::Found(version), Some(held)) if held.version == version)
}

/// Whether Vela fetches it again unasked, should the settings have it do that: not what it refused.
pub fn retried() -> bool {
    held() && plan().held.as_ref().is_some_and(|held| !held.refused)
}

/// The wait after as many failures in a row, out of `steps`.
fn pause(steps: &[u64], failures: u32) -> Duration {
    Duration::from_secs(steps[(failures.max(1) as usize - 1).min(steps.len() - 1)])
}

/// Whether `wait` is over, counted from `then`. It is if the clock was set back meanwhile.
fn over(then: SystemTime, wait: Duration, now: SystemTime) -> bool {
    now.duration_since(then).map_or(true, |passed| passed >= wait)
}

impl Plan {
    /// Whether it is time to look for a newer version.
    fn wants(&self, now: SystemTime) -> bool {
        let wait = if self.misses == 0 { Duration::from_secs(EVERY) } else { pause(&AGAIN, self.misses) };
        self.tried.is_none_or(|tried| over(tried, wait, now))
    }

    /// Whether `version` may be fetched unasked: it was not tried yet, or long enough ago, and
    /// was not refused.
    fn fetches(&self, version: &str, now: SystemTime) -> bool {
        self.held.as_ref().is_none_or(|held| held.version != version || !held.refused && over(held.since, pause(&LATER, held.times), now))
    }

    /// Takes note of how fetching `version` went.
    fn fetched(&mut self, version: &str, how: Fetched, now: SystemTime) {
        let times = self.held.as_ref().filter(|held| held.version == version).map_or(0, |held| held.times);
        self.held = (how != Fetched::Here).then(|| Held { version: version.into(), times: times + 1, since: now, refused: how == Fetched::Refused });
    }
}

impl State {
    /// The newer version there is to have, fetched or not.
    pub fn offered(&self) -> Option<&str> {
        match self {
            State::Found(version) | State::Downloading(version) | State::Ready(version) => Some(version),
            _ => None,
        }
    }
}

/// A version such as "0.2.0" or "1.4", as numbers to compare. Anything else is none.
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

/// Whether `version` is newer than this one.
fn newer(version: &str) -> bool {
    numbers(version).zip(numbers(VERSION)).is_some_and(|(theirs, ours)| theirs > ours)
}

/// The version in the address of a release, ".../releases/tag/v0.2.0". It goes into another
/// address and into a path, so it is digits and dots or it is nothing.
fn tagged(address: &str) -> Option<String> {
    let version = address.trim().rsplit_once("/releases/tag/v")?.1;
    numbers(version).map(|_| version.to_string())
}

/// Runs a command to its end and returns what it printed. How it ended is not known: Vela has
/// macOS collect the commands it starts (see `main`), which leaves no exit code to ask for. So
/// what a command did is judged by what it printed and by what it left behind.
fn run(program: &str, arguments: &[&str]) -> String {
    let command = Command::new(program).args(arguments).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let (Ok(mut command), mut printed) = (command, String::new()) else { return String::new() };
    if let Some(mut output) = command.stdout.take() {
        let _ = output.read_to_string(&mut printed); // ends when the command does
    }
    let _ = command.wait();
    printed
}

/// What it says about the latest release that asking GitHub for it ended at `landed`: its
/// version, or `None` if there is none with a version for a name. GitHub sends on to the release,
/// from wherever the repository is by now, should it have been renamed or handed on. `Err` if it
/// ended elsewhere: GitHub did not answer then, or something between here and there answered in
/// its place, as the network of a hotel does until one has signed in.
fn answer(landed: &str) -> Result<Option<String>, ()> {
    let landed = landed.trim();
    let site = &REPOSITORY[..REPOSITORY.match_indices('/').nth(2).map_or(REPOSITORY.len(), |slash| slash.0)];
    let path = landed.get(..site.len()).filter(|start| start.eq_ignore_ascii_case(site)).map(|_| &landed[site.len()..]).ok_or(())?;
    // "/owner/name/releases", and after it nothing or the release.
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

/// Asks GitHub for the latest release. `Err` if it did not answer, `None` if it has none.
fn latest() -> Result<Option<String>, ()> {
    let address = format!("{REPOSITORY}/releases/latest");
    let limits = ["--max-redirs", "5", "--connect-timeout", "10", "--max-time", "20", "--proto", "=https", "--proto-redir", "=https"];
    // `-q`, which has to come first: no ~/.curlrc, which could say to trust any server or to write something else.
    answer(&run("/usr/bin/curl", &[&["-q", "-sIL"], &limits[..], &["-o", "/dev/null", "-w", "%{url_effective}", &address]].concat()))
}

/// Where a newer version waits until it is installed.
fn stage() -> PathBuf {
    config::dir().join("update")
}

fn staged() -> PathBuf {
    stage().join("Vela.app")
}

fn clear() {
    let _ = std::fs::remove_dir_all(stage());
}

/// Unpacks the archive of a release into the stage.
fn unpack(archive: &Path) {
    run("/usr/bin/ditto", &["-x", "-k", &archive.to_string_lossy(), &stage().to_string_lossy()]);
}

/// Fetches the release with this version into the stage. True if all of its archive came.
fn fetch(version: &str) -> bool {
    clear();
    let _ = std::fs::create_dir_all(stage());
    let (archive, address) = (stage().join("Vela.zip"), format!("{REPOSITORY}/releases/download/v{version}/Vela.zip"));
    // Over HTTPS only, wherever GitHub sends it on to; no more than 256 MB, and not for longer than a quarter of an hour.
    // Tried once: what goes wrong is tried again later (see `Plan::fetches`), not while everything else waits.
    let limits = ["--connect-timeout", "15", "--max-time", "900", "--max-filesize", "268435456", "--proto", "=https", "--proto-redir", "=https"];
    // How it ended is for curl to print, as nobody else can say (see `run`): with 0 if all of it came.
    let ended = run("/usr/bin/curl", &[&["-q", "-sfL"], &limits[..], &["-w", "%{exitcode}", "-o", &archive.to_string_lossy(), &address]].concat());
    unpack(&archive);
    let _ = std::fs::remove_file(archive);
    ended.trim() == "0"
}

/// The app Vela runs from, if it runs from one.
fn bundle() -> Option<PathBuf> {
    let app = std::env::current_exe().ok()?.parent()?.parent()?.parent()?.to_path_buf();
    app.extension().is_some_and(|extension| extension == "app").then_some(app)
}

/// Whether macOS takes the app at `path` for the same app as this one: intact, and meeting the
/// requirement this one's signature stands for. For a release that is its name and its developer.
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
        [me, requirement, other].into_iter().filter(|object| !object.is_null()).for_each(|object| CFRelease(object));
        same
    }
}

/// The version of the app at `path`, as its Info.plist has it. Read from the file each time:
/// NSBundle remembers what it once read at a path, and another version may be there by now.
fn version_of(path: &Path) -> Option<String> {
    let file = NSString::from_str(&path.join("Contents/Info.plist").to_string_lossy());
    // SAFETY: NSDictionary's constructor and its getter, each returning an object or nil.
    unsafe {
        let info: Option<Retained<AnyObject>> = msg_send![class!(NSDictionary), dictionaryWithContentsOfFile: &*file];
        let version: Option<Retained<AnyObject>> = msg_send![&info?, objectForKey: &*NSString::from_str("CFBundleShortVersionString")];
        Some(version?.downcast::<NSString>().ok()?.to_string())
    }
}

/// The version of the app at `path`, if that may take this one's place: newer, and the same app.
/// And a folder of its own: a link to an app elsewhere would pass for that app, and what would
/// be installed is the link, to whatever is there later.
fn verified(path: &Path) -> Option<String> {
    let real = std::fs::symlink_metadata(path).is_ok_and(|found| found.is_dir());
    objc2::rc::autoreleasepool(|_| version_of(path).filter(|version| real && newer(version) && same(path)))
}

/// Says that a newer version is being looked for, before `look` does so: what shows it has
/// that to show at once. A version on offer stays on offer meanwhile.
pub fn begin() {
    let mut state = STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.offered().is_none() {
        *state = State::Checking;
        changed();
    }
}

/// Looks for a newer version. One that is on offer stays on offer if GitHub does not answer,
/// and goes if GitHub says there is none: a release may be taken back.
pub fn look() {
    let _work = WORK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    ask();
}

/// Looks for a newer version if it is time to. Whether it is, is seen once nothing else is
/// under way: a look the user asked for meanwhile is as good as this one.
fn glance() {
    let _work = WORK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if plan().wants(SystemTime::now()) {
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
            let here = before == State::Ready(version.clone()) || verified(&staged()).as_ref() == Some(&version);
            if here { State::Ready(version) } else { State::Found(version) }
        }
        Ok(_) => State::Current,
        Err(()) if before.offered().is_some() => before,
        Err(()) => State::Failed,
    };
    // Unless the user had the version fetched meanwhile (see `claim`): that goes on, and is not
    // offered again as if it did not.
    let claimed = {
        let mut state = STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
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

/// What is known once a look found `found`, where it was `now` by then.
fn after(now: &State, found: State) -> State {
    if matches!(now, State::Downloading(_)) { now.clone() } else { found }
}

/// Says that the version found is being fetched, before `download` does so (see `begin`).
/// `None` if there is nothing to fetch.
pub fn claim() -> Option<String> {
    let mut state = STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let State::Found(version) = state.clone() else { return None };
    *state = State::Downloading(version.clone());
    changed();
    Some(version)
}

/// Fetches the version that was found, and keeps it if it is the same app as this one.
pub fn download() {
    let _work = WORK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    get();
}

/// If not, it stays on offer, to be fetched again. Unasked that is not at once, and ever later
/// the more often it went wrong, and not at all if what came is not this app (see `Plan::fetches`).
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

/// Fetches what was found, if the settings say to do that unasked and it is time to. Whether
/// it is, is seen once nothing else is under way: that may have been the fetching.
pub fn follow() {
    if config::get().updates < DOWNLOAD {
        return;
    }
    let _work = WORK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let State::Found(version) = state() {
        if plan().fetches(&version, SystemTime::now()) {
            get();
        }
    }
}

/// What was fetched before Vela last quit is still there, or is of no use by now.
pub fn restore() {
    if ENABLED && stage().exists() {
        match verified(&staged()) {
            Some(version) => set(State::Ready(version)),
            None => clear(),
        }
    }
}

/// Does unasked what the settings say, when Vela starts and every quarter of an hour from then
/// on, and sooner again after what went wrong (see `Plan`). Runs on a thread of its own, for as
/// long as Vela does. The clock on the wall counts, not the time Vela was awake: a Mac that
/// slept through its time looks as soon as it wakes, and again moments later if its network
/// was not there yet.
pub fn watch() {
    if !ENABLED {
        return;
    }
    restore();
    loop {
        if config::get().updates >= CHECK {
            glance();
        }
        follow();
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// Whether a newer version is to be put in place now, without asking.
pub fn due() -> bool {
    ENABLED && config::get().updates == INSTALL && matches!(state(), State::Ready(_)) && !STUCK.load(Ordering::Relaxed)
}

/// Puts the newer version in this one's place and starts it. True if Vela is to quit now: the
/// new one waits for that (see `main`). False if nothing changed, which is so when Vela may not
/// write where it is installed, or was started from a disk image.
pub fn install() -> bool {
    let done = replace().is_some();
    STUCK.store(!done, Ordering::Relaxed);
    if let (false, State::Ready(version), false) = (done, state(), staged().exists()) {
        set(State::Found(version)); // it got lost on the way: to be fetched again
    }
    done
}

fn replace() -> Option<()> {
    let app = bundle()?;
    let folder = app.parent()?;
    let (new, old) = (folder.join(".Vela.new.app"), folder.join(".Vela.old.app"));
    // What is beside the app is left over from an earlier try and goes: except this app itself,
    // should that try have moved it aside and not got it back (see `swap`). That goes back.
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
    // Beside the app first, which a rename cannot do from another disk. From there on, nothing
    // is copied any more: at no moment is there half an app.
    if std::fs::rename(staged(), &new).is_err() {
        run("/usr/bin/ditto", &[&staged().to_string_lossy(), &new.to_string_lossy()]);
    }
    // What is installed is what was checked: checked here, where it now is.
    let installed = verified(&new).is_some() && swap(&new, &app, &old);
    tidy();
    if !installed || !app.join("Contents/MacOS/vela").exists() {
        return None;
    }
    clear();
    // A new instance, since this one is still running, told to wait until it is not. In the
    // background (-g): it shows no window, and is not to take the keyboard from the app in use.
    Command::new("/usr/bin/open").args(["-g", "-n", &app.to_string_lossy(), "--args", "--updated"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    Some(())
}

/// Puts the app at `new` in the place of the one at `app`. True if it is there now; if not, the
/// one that was there still is, or, should even putting it back have failed, waits at `old`.
fn swap(new: &Path, app: &Path, old: &Path) -> bool {
    if exchange(new, app) {
        return true;
    }
    // Where the disk cannot do it in one step, in two: for a moment there is no app at its place.
    if std::fs::rename(app, old).is_err() {
        return false;
    }
    if std::fs::rename(new, app).is_ok() {
        return true;
    }
    let _ = std::fs::rename(old, app);
    false
}

/// Has two files or folders on one disk take each other's place, in a single step that
/// happens or does not. False if it did not, which is so on disks that have no such step.
fn exchange(one: &Path, other: &Path) -> bool {
    let (Ok(one), Ok(other)) = (CString::new(one.as_os_str().as_bytes()), CString::new(other.as_os_str().as_bytes())) else { return false };
    // SAFETY: two C strings that live through the call; 2 is RENAME_SWAP.
    unsafe { renamex_np(one.as_ptr(), other.as_ptr(), 2) == 0 }
}

fn open(page: &str) {
    let page = NSURL::URLWithString(&NSString::from_str(&format!("{REPOSITORY}/releases/{page}")));
    page.map(|page| NSWorkspace::sharedWorkspace().openURL(&page));
}

/// Opens the page of the latest release, for when Vela cannot put it in place itself.
pub fn open_page() {
    open("latest");
}

/// Opens the page of the release with this version, which says what is new in it.
pub fn open_notes(version: &str) {
    if numbers(version).is_some() {
        open(&format!("tag/v{version}"));
    }
}

/// Says that this Vela took the place of the one before it, which started it for that (see `main`).
pub fn arrive() {
    UPDATED.store(true, Ordering::Relaxed);
    UNSEEN.store(true, Ordering::Relaxed);
    changed();
}

/// Whether this Vela took the place of the one before it when it started.
pub fn updated() -> bool {
    UPDATED.load(Ordering::Relaxed)
}

/// Whether that is still to be told: the launcher does so, the first time it shows.
pub fn arrived() -> bool {
    UNSEEN.load(Ordering::Relaxed)
}

/// It was told.
pub fn seen() {
    if UNSEEN.swap(false, Ordering::Relaxed) {
        changed();
    }
}

/// For a picture of how it looks (see `bench::shot`): what is known of a newer version is as
/// `VELA_UPDATE` has it, "found:0.2.0" or "current" or one of the others here.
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

/// `vela --update watch`: does unasked what Vela would while it runs, as the settings have it, and
/// says what comes of it and when, until it is stopped. Nothing is installed.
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

/// `vela --update [Vela.zip | watch]`: what this copy of Vela knows about newer versions. With an archive,
/// that one is unpacked and checked as if it had been fetched, and is offered when Vela next starts.
pub fn try_out(archive: Option<&str>) {
    println!("Vela {VERSION}, {}", bundle().map_or("not run from an app".into(), |app| format!("run from {}", app.display())));
    if !ENABLED {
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
        // In one step: each is where the other was.
        fresh();
        assert!(exchange(&new, &app));
        assert_eq!((is(&new), is(&app)), ("app".into(), "new".into()));
        assert!(!exchange(&new, &at.join("nothing")) && is(&new) == "app");
        // Either way the new one ends up in the app's place, and the app beside it.
        fresh();
        assert!(swap(&new, &app, &old));
        assert_eq!(is(&app), "new");
        assert!(is(&new) == "app" || is(&old) == "app");
        // Nothing to put there: the app stays, and nothing is left beside it.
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
        assert!(numbers("0.10.0") > numbers("0.9.9")); // as numbers, not as text
        assert!(newer("999.0.0") && !newer(VERSION) && !newer("0.0.1") && !newer("nonsense"));
    }

    #[test]
    fn releases() {
        assert_eq!(tagged("https://github.com/flosiebels/vela/releases/tag/v0.2.0\n").as_deref(), Some("0.2.0"));
        assert_eq!(tagged("https://github.com/flosiebels/vela/releases"), None); // a repository without releases
        assert_eq!(tagged("https://github.com/flosiebels/vela/releases/tag/nightly"), None);
        assert_eq!(tagged("https://github.com/flosiebels/vela/releases/tag/v1.0/../../x"), None);
        assert_eq!(tagged(""), None);
    }

    #[test]
    fn answers() {
        let repository = "https://github.com/flosiebels/vela";
        assert_eq!(answer(&format!("{repository}/releases/tag/v0.2.0\n")), Ok(Some("0.2.0".into())));
        assert_eq!(answer(&format!("{}/releases/tag/v0.2.0", repository.to_uppercase())), Ok(Some("0.2.0".into())));
        assert_eq!(answer(&format!("{repository}/releases")), Ok(None)); // a repository without releases
        assert_eq!(answer(&format!("{repository}/releases/tag/nightly")), Ok(None));
        // The repository was renamed or handed on: GitHub sends on to where it is now.
        assert_eq!(answer("https://github.com/someone/sail/releases/tag/v0.3.0"), Ok(Some("0.3.0".into())));
        // No answer, which leaves it at what was asked for, and answers that are not GitHub's
        // about a release: nothing is known then.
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
        assert!(plan.wants(then)); // never looked: now
        // GitHub answered: again a quarter of an hour later.
        plan.tried = Some(then);
        assert!(!plan.wants(after(899)) && plan.wants(after(900)));
        // It did not: again in moments, and later each time.
        plan.misses = 1;
        assert!(!plan.wants(after(9)) && plan.wants(after(10)));
        plan.misses = 3;
        assert!(!plan.wants(after(59)) && plan.wants(after(60)));
        plan.misses = 50;
        assert!(!plan.wants(after(899)) && plan.wants(after(900)));
        // The clock was set back: now, not in however long that makes it.
        assert!(plan.wants(then - Duration::from_secs(5000)));

        // A version that could not be fetched waits, the longer the more often; another does not.
        assert!(plan.fetches("0.2.0", then));
        plan.fetched("0.2.0", Fetched::Lost, then);
        assert!(!plan.fetches("0.2.0", after(59)) && plan.fetches("0.2.0", after(60)) && plan.fetches("0.3.0", then));
        (1..4).for_each(|_| plan.fetched("0.2.0", Fetched::Lost, then));
        assert!(!plan.fetches("0.2.0", after(3599)) && plan.fetches("0.2.0", after(3600)));
        // One that came whole and is not this app is not fetched again, however long ago that was.
        plan.fetched("0.2.0", Fetched::Refused, then);
        assert!(!plan.fetches("0.2.0", after(10_000_000)) && plan.fetches("0.3.0", then));
        // Another version starts over, and one that came and is this app leaves nothing to wait for.
        plan.fetched("0.3.0", Fetched::Lost, then);
        assert!(!plan.fetches("0.3.0", after(59)) && plan.fetches("0.3.0", after(60)));
        plan.fetched("0.3.0", Fetched::Here, then);
        assert!(plan.held.is_none() && plan.fetches("0.3.0", then));
    }

    #[test]
    fn looks() {
        // What a look found is what is known from then on,
        assert_eq!(after(&State::Checking, State::Found("0.2.0".into())), State::Found("0.2.0".into()));
        assert_eq!(after(&State::Found("0.2.0".into()), State::Current), State::Current);
        // unless the user had the version fetched while GitHub was asked: that is not taken back.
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
