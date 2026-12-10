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
use std::ffi::c_void;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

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

/// Whether this build renews itself.
pub const ENABLED: bool = cfg!(feature = "updates");

/// How much of it happens unasked, as `Config::updates` has it. Each does what the ones before it do.
// 0, "manual": nothing. A newer version is looked for when the user says so.
pub const CHECK: u8 = 1; // looking for one, when Vela starts and every hour
pub const DOWNLOAD: u8 = 2; // and fetching it
pub const INSTALL: u8 = 3; // and putting it in place, once no window of Vela's is open

/// The same, as the settings file has them.
pub const MODES: [&str; 4] = ["manual", "check", "download", "install"];

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What is known of a newer version.
#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Idle,                // nothing: it was not looked for yet
    Checking,            // it is being looked for
    Current,             // there is none
    Failed,              // GitHub did not answer, or what it sent is not Vela
    Found(String),       // there is one, with this version
    Downloading(String), // it is being fetched
    Ready(String),       // it is here, and is the same app as this one
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
/// One thing at a time: the hourly look and one the user asked for do not fetch side by side.
static WORK: Mutex<()> = Mutex::new(());
/// A version that could not be fetched is not fetched again unasked, hour after hour.
static REJECTED: Mutex<String> = Mutex::new(String::new());
/// Putting the newer version in place did not work: not tried again unasked.
static STUCK: AtomicBool = AtomicBool::new(false);

pub fn state() -> State {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

fn set(state: State) {
    *STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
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

/// Asks GitHub for the latest release. `Err` if it did not answer, `None` if it has none.
fn latest() -> Result<Option<String>, ()> {
    let address = format!("{REPOSITORY}/releases/latest");
    let moved = run("/usr/bin/curl", &["-sI", "--max-time", "20", "--proto", "=https", "-o", "/dev/null", "-w", "%{redirect_url}", &address]);
    if moved.trim().is_empty() { Err(()) } else { Ok(tagged(&moved)) }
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

/// Fetches the release with this version into the stage.
fn fetch(version: &str) {
    clear();
    let _ = std::fs::create_dir_all(stage());
    let (archive, address) = (stage().join("Vela.zip"), format!("{REPOSITORY}/releases/download/v{version}/Vela.zip"));
    // Over HTTPS only, wherever GitHub sends it on to; no more than 256 MB, and not for longer than a quarter of an hour.
    let limits = ["--max-time", "900", "--max-filesize", "268435456", "--proto", "=https", "--proto-redir", "=https"];
    run("/usr/bin/curl", &[&["-sfL"], &limits[..], &["-o", &archive.to_string_lossy(), &address]].concat());
    unpack(&archive);
    let _ = std::fs::remove_file(archive);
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
fn verified(path: &Path) -> Option<String> {
    objc2::rc::autoreleasepool(|_| version_of(path).filter(|version| newer(version) && same(path)))
}

/// Says that a newer version is being looked for, before `look` does so: what shows it has
/// that to show at once. A version on offer stays on offer meanwhile.
pub fn begin() {
    let mut state = STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.offered().is_none() {
        *state = State::Checking;
    }
}

/// Looks for a newer version. One that is on offer stays on offer if GitHub does not answer,
/// and goes if GitHub says there is none: a release may be taken back.
pub fn look() {
    let _work = WORK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    begin();
    let before = state();
    set(match latest() {
        Ok(Some(version)) if newer(&version) => {
            let here = before == State::Ready(version.clone()) || verified(&staged()).as_ref() == Some(&version);
            if here { State::Ready(version) } else { State::Found(version) }
        }
        Ok(_) => {
            clear();
            State::Current
        }
        Err(()) if before.offered().is_some() => before,
        Err(()) => State::Failed,
    });
}

/// Says that the version found is being fetched, before `download` does so (see `begin`).
/// `None` if there is nothing to fetch.
pub fn claim() -> Option<String> {
    let mut state = STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let State::Found(version) = state.clone() else { return None };
    *state = State::Downloading(version.clone());
    Some(version)
}

/// Fetches the version that was found, and keeps it if it is the same app as this one.
pub fn download() {
    let _work = WORK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (State::Found(version) | State::Downloading(version)) = state() else { return };
    set(State::Downloading(version.clone()));
    fetch(&version);
    if verified(&staged()).as_ref() == Some(&version) {
        set(State::Ready(version));
    } else {
        clear();
        *REJECTED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = version;
        set(State::Failed);
    }
}

/// After looking: fetches what was found, if the settings say to do that unasked.
pub fn follow() {
    let rejected = REJECTED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    if config::get().updates >= DOWNLOAD && state().offered().is_some_and(|version| version != rejected) {
        download();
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

/// Does unasked what the settings say, when Vela starts and every hour from then on. Runs on a
/// thread of its own, for as long as Vela does. The clock on the wall counts, not the time
/// Vela was awake: a Mac that slept through the hour looks as soon as it wakes.
pub fn watch() {
    if !ENABLED {
        return;
    }
    restore();
    let mut looked: Option<SystemTime> = None;
    loop {
        let due = looked.is_none_or(|at| at.elapsed().map_or(true, |passed| passed >= Duration::from_secs(3600)));
        if due && config::get().updates >= CHECK {
            look();
            follow();
            looked = Some(SystemTime::now());
        }
        std::thread::sleep(Duration::from_secs(60));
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
    let _ = (std::fs::remove_dir_all(&new), std::fs::remove_dir_all(&old));
    // Beside the app first, which a rename cannot do from another disk. From there on, both steps
    // are renames within one folder: at no moment is there half an app.
    if std::fs::rename(staged(), &new).is_err() {
        run("/usr/bin/ditto", &[&staged().to_string_lossy(), &new.to_string_lossy()]);
    }
    // What is installed is what was checked: checked here, where it now is.
    let moved = verified(&new).is_some() && std::fs::rename(&app, &old).is_ok();
    if moved && std::fs::rename(&new, &app).is_err() {
        let _ = std::fs::rename(&old, &app);
    }
    let _ = (std::fs::remove_dir_all(&new), std::fs::remove_dir_all(&old));
    if !moved || !app.join("Contents/MacOS/vela").exists() {
        return None;
    }
    clear();
    // A new instance, since this one is still running, told to wait until it is not.
    Command::new("/usr/bin/open").args(["-n", &app.to_string_lossy(), "--args", "--updated"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    Some(())
}

/// Opens the page of the latest release, for when Vela cannot put it in place itself.
pub fn open_page() {
    let page = NSURL::URLWithString(&NSString::from_str(&format!("{REPOSITORY}/releases/latest")));
    page.map(|page| NSWorkspace::sharedWorkspace().openURL(&page));
}

/// `vela --update [Vela.zip]`: what this copy of Vela knows about newer versions. With an archive,
/// that one is unpacked and checked as if it had been fetched, and is offered when Vela next starts.
pub fn try_out(archive: Option<&str>) {
    println!("Vela {VERSION}, {}", bundle().map_or("not run from an app".into(), |app| format!("run from {}", app.display())));
    if !ENABLED {
        return println!("built without the `updates` feature: this copy does not look for newer versions");
    }
    println!("updates: {}", MODES[config::get().updates.min(INSTALL) as usize]);
    match archive {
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
    fn offers() {
        assert_eq!(State::Ready("0.2.0".into()).offered(), Some("0.2.0"));
        assert_eq!(State::Current.offered(), None);
    }
}
