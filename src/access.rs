//! What macOS lets Vela do, and asking for more. Three things are behind a permission:
//! files in Desktop, Documents and Downloads (macOS asks by itself when Vela first looks
//! there), every other protected file (Full Disk Access, which only the user can switch
//! on in System Settings), and pressing keys in other apps (Accessibility), which pasting
//! a clipboard entry needs.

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
pub const FOLDERS: u8 = 2;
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

/// Finds out what Vela may do. Looking into Desktop, Documents and Downloads is also what
/// makes macOS ask the user about them, once, and wait for the answer: not for the main thread.
pub fn check() {
    // The list of permissions itself is among the files only Full Disk Access opens. It is not read.
    let full = std::fs::File::open(home().join("Library/Application Support/com.apple.TCC/TCC.db")).is_ok();
    // Without the file search there is nothing to look for in those folders, and so nothing to ask.
    let folders = full || crate::config::get().files && ["Desktop", "Documents", "Downloads"].iter().all(|folder| std::fs::read_dir(home().join(folder)).is_ok());
    ALLOWED.fetch_and(KEYS, Ordering::Relaxed);
    ALLOWED.fetch_or(full as u8 * FULL_DISK | folders as u8 * FOLDERS, Ordering::Relaxed);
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
    let page = match what {
        KEYS => "Privacy_Accessibility",
        FOLDERS => "Privacy_FilesAndFolders",
        _ => "Privacy_AllFiles",
    };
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
