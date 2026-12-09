//! What macOS lets Vela do, and asking for more. Two things are behind a permission: the
//! files macOS guards (Full Disk Access, which only the user can switch on, in System
//! Settings) and acting in other apps (Accessibility): pressing keys there, which pasting a
//! clipboard entry needs, and moving their windows, which the window controls do. Vela asks
//! for Full Disk Access once, the first time it starts, and for as long as it lacks it says
//! so in the first row of its results. It never looks into Desktop, Documents or Downloads
//! itself, so macOS has no reason to ask about each of those folders in turn.

use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGRequestPostEventAccess() -> bool;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPost(tap: u32, event: *mut c_void);
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: &NSDictionary<NSString, NSNumber>) -> bool;
    fn CFRelease(object: *mut c_void);
}

pub const FULL_DISK: u8 = 1;
const LOOKED: u8 = 2; // `look_for_disk` has looked: without Full Disk Access now means it is known to be missing
pub const KEYS: u8 = 4;
pub const WINDOWS: u8 = 8;

/// What was allowed when `check` last looked.
static ALLOWED: AtomicU8 = AtomicU8::new(0);

/// Whether Vela had a permission when it last looked. Asking macOS takes milliseconds,
/// which showing the launcher does not have: `check` and `look_for_keys` ask, in the background.
/// Of several permissions at once, it has to have them all.
pub fn allowed(what: u8) -> bool {
    ALLOWED.load(Ordering::Relaxed) & what == what
}

/// What of Accessibility the settings in force make use of. macOS has one switch for it, but
/// keeps apart what an app asked it for: pressing keys, or everything, windows included.
pub fn wanted() -> u8 {
    let config = crate::config::get();
    [(config.clipboard, KEYS), (config.windows, WINDOWS)].iter().filter(|(on, _)| *on).fold(0, |all, (_, what)| all | what)
}

/// Finds out whether Vela may press keys in other apps, and move their windows.
pub fn look_for_keys() {
    // SAFETY: plain C call without arguments.
    if unsafe { CGPreflightPostEventAccess() } {
        ALLOWED.fetch_or(KEYS, Ordering::Relaxed);
    } else {
        ALLOWED.fetch_and(!KEYS, Ordering::Relaxed);
    }
    look_for_windows();
}

/// Finds out whether Vela may move and close the windows of other apps.
pub fn look_for_windows() -> bool {
    // SAFETY: plain C call without arguments.
    let trusted = unsafe { AXIsProcessTrusted() };
    if trusted {
        ALLOWED.fetch_or(WINDOWS, Ordering::Relaxed);
    } else {
        ALLOWED.fetch_and(!WINDOWS, Ordering::Relaxed);
    }
    trusted
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// Finds out whether Vela has Full Disk Access, by trying to open what only that opens: the
/// lists of permissions macOS keeps, the Mac's and the user's, and Safari's folder. None is read.
/// More than one, because they move: macOS 27 has no list in the user's Library any more, and
/// looking only there, Vela took the permission for missing when it had it. Trying is also what
/// puts Vela on the list in System Settings where the user can switch it on. No question from
/// macOS comes of it.
pub fn look_for_disk() -> bool {
    let list = "Library/Application Support/com.apple.TCC/TCC.db";
    let guarded = [PathBuf::from("/").join(list), home().join(list), home().join("Library/Safari")];
    let full = guarded.iter().any(|path| std::fs::File::open(path).is_ok());
    ALLOWED.update(Ordering::Relaxed, Ordering::Relaxed, |was| was & !FULL_DISK | LOOKED | if full { FULL_DISK } else { 0 });
    full
}

/// Whether Vela was found to be without Full Disk Access. Before it has looked, it is not: the
/// launcher says so in its first row, and should not for the moment in which nothing is known.
pub fn missing() -> bool {
    ALLOWED.load(Ordering::Relaxed) & (FULL_DISK | LOOKED) == LOOKED
}

/// Whether the file at `path` is in one of the folders macOS asks the user about, one question
/// per folder, when an app without Full Disk Access first touches something in them. Vela does
/// not touch those: what it shows of such a file, it knows from Spotlight or from its name.
pub fn guarded(path: &str) -> bool {
    let home = home();
    !allowed(FULL_DISK) && ["Desktop", "Documents", "Downloads"].iter().any(|folder| std::path::Path::new(path).starts_with(home.join(folder)))
}

/// Finds out what Vela may do. Takes milliseconds: not for the main thread while the launcher is wanted.
pub fn check() {
    look_for_disk();
    look_for_keys();
}

/// Has macOS ask the user for what `wanted` says of Accessibility, if that was never asked.
/// One question at a time: being allowed to move windows usually comes with being allowed to
/// press keys, so while the question about windows is open, none about keys is put next to it.
/// Should macOS allow the windows and still not the keys, it is asked for those as well.
pub fn ask_for_keys() {
    let wanted = wanted();
    if wanted & WINDOWS != 0 {
        ask_for_windows();
    }
    // SAFETY: plain C calls without arguments.
    unsafe {
        if wanted & KEYS != 0 && !CGPreflightPostEventAccess() && (wanted & WINDOWS == 0 || AXIsProcessTrusted()) {
            CGRequestPostEventAccess();
        }
    }
}

/// Has macOS ask the user to let Vela move the windows of other apps, if that was never asked.
pub fn ask_for_windows() {
    let prompt = NSDictionary::from_slices(&[&*NSString::from_str("AXTrustedCheckOptionPrompt")], &[&*NSNumber::numberWithBool(true)]);
    // SAFETY: a dictionary of the one option there is, which is a string, to a boolean.
    unsafe { AXIsProcessTrustedWithOptions(&prompt) };
}

/// Opens the page of System Settings where a permission is given.
pub fn open_settings(what: u8) {
    let page = if what == FULL_DISK { "Privacy_AllFiles" } else { "Privacy_Accessibility" };
    let url = NSURL::URLWithString(&NSString::from_str(&format!("x-apple.systempreferences:com.apple.preference.security?{page}")));
    url.map(|url| NSWorkspace::sharedWorkspace().openURL(&url));
}

/// Presses Command-V in the app in front.
pub fn paste() {
    // The key that types "v" on this keyboard, which is not the same one on every layout.
    let key = (0..64).find(|code| crate::hotkey::typed(*code, false) == "v").unwrap_or(9);
    for down in [true, false] {
        // SAFETY: an event created, posted and released here; 1 << 20 is the Command key, tap 0 the keyboard's own.
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), key, down);
            if !event.is_null() {
                CGEventSetFlags(event, 1 << 20);
                CGEventPost(0, event);
                CFRelease(event);
            }
        }
    }
}
