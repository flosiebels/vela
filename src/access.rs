//! What macOS lets Vela do, and asking for more. Two things are behind a permission: the
//! files macOS guards (Full Disk Access, which only the user can switch on, in System
//! Settings) and pressing keys in other apps (Accessibility), which pasting a clipboard
//! entry needs. Vela asks for Full Disk Access once, in its own Privacy tab, and never
//! looks into Desktop, Documents or Downloads itself, so macOS has no reason to ask about
//! each of those folders in turn.

use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSString, NSURL};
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
    fn CFRelease(object: *mut c_void);
}

pub const FULL_DISK: u8 = 1;
pub const KEYS: u8 = 4;

/// What was allowed when `check` last looked.
static ALLOWED: AtomicU8 = AtomicU8::new(0);

/// Whether Vela had a permission when it last looked. Asking macOS takes milliseconds,
/// which showing the launcher does not have: `check` and `look_for_keys` ask, in the background.
pub fn allowed(what: u8) -> bool {
    ALLOWED.load(Ordering::Relaxed) & what != 0
}

/// Finds out whether Vela may press keys in other apps.
pub fn look_for_keys() {
    // SAFETY: plain C call without arguments.
    if unsafe { CGPreflightPostEventAccess() } {
        ALLOWED.fetch_or(KEYS, Ordering::Relaxed);
    } else {
        ALLOWED.fetch_and(!KEYS, Ordering::Relaxed);
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// Finds out whether Vela has Full Disk Access. The list of permissions itself is among the
/// files only that opens; it is not read. Trying is also what puts Vela on the list in System
/// Settings where the user can switch it on. No question from macOS comes of it.
pub fn look_for_disk() -> bool {
    let full = std::fs::File::open(home().join("Library/Application Support/com.apple.TCC/TCC.db")).is_ok();
    if full {
        ALLOWED.fetch_or(FULL_DISK, Ordering::Relaxed);
    } else {
        ALLOWED.fetch_and(!FULL_DISK, Ordering::Relaxed);
    }
    full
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

/// Has macOS ask the user to let Vela press keys in other apps, if that was never asked.
pub fn ask_for_keys() {
    // SAFETY: plain C calls without arguments.
    unsafe {
        if !CGPreflightPostEventAccess() {
            CGRequestPostEventAccess();
        }
    }
}

/// Opens the page of System Settings where a permission is given.
pub fn open_settings(what: u8) {
    let page = if what == KEYS { "Privacy_Accessibility" } else { "Privacy_AllFiles" };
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
