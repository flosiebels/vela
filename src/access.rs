//! Cache permission checks off the main thread. Avoid per-folder prompts for protected paths.

use crate::config::home;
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
}

pub const FULL_DISK: u8 = 1;
const LOOKED: u8 = 2;
pub const KEYS: u8 = 4;
pub const WINDOWS: u8 = 8;

static ALLOWED: AtomicU8 = AtomicU8::new(0);

pub fn allowed(what: u8) -> bool {
    ALLOWED.load(Ordering::Relaxed) & what == what
}

// macOS tracks key posting and window control separately.
pub fn wanted() -> u8 {
    let config = crate::config::get();
    (config.clipboard as u8 * KEYS) | (config.windows as u8 * WINDOWS)
}

fn record(permission: u8, granted: bool) -> bool {
    if granted {
        ALLOWED.fetch_or(permission, Ordering::Relaxed);
    } else {
        ALLOWED.fetch_and(!permission, Ordering::Relaxed);
    }
    granted
}

pub fn look_for_keys() {
    // SAFETY: plain C call without arguments.
    record(KEYS, unsafe { CGPreflightPostEventAccess() });
    look_for_windows();
}

pub fn look_for_windows() -> bool {
    // SAFETY: plain C call without arguments.
    record(WINDOWS, unsafe { AXIsProcessTrusted() })
}

// Probe without reading. The TCC database location varies across macOS versions.
pub fn look_for_disk() -> bool {
    let list = "Library/Application Support/com.apple.TCC/TCC.db";
    let guarded = [PathBuf::from("/").join(list), home().join(list), home().join("Library/Safari")];
    let full = guarded.iter().any(|path| std::fs::File::open(path).is_ok());
    ALLOWED.update(Ordering::Relaxed, Ordering::Relaxed, |was| was & !FULL_DISK | LOOKED | if full { FULL_DISK } else { 0 });
    full
}

// Suppress the warning until the first check finishes.
pub fn missing() -> bool {
    ALLOWED.load(Ordering::Relaxed) & (FULL_DISK | LOOKED) == LOOKED
}

pub fn guarded(path: &str) -> bool {
    let home = home();
    !allowed(FULL_DISK) && ["Desktop", "Documents", "Downloads"].iter().any(|folder| std::path::Path::new(path).starts_with(home.join(folder)))
}

pub fn check() {
    look_for_disk();
    look_for_keys();
}

// Request window access first. It usually covers key posting too.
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

pub fn ask_for_windows() {
    let prompt = NSDictionary::from_slices(&[&*NSString::from_str("AXTrustedCheckOptionPrompt")], &[&*NSNumber::numberWithBool(true)]);
    // SAFETY: a dictionary of the one option there is, which is a string, to a boolean.
    unsafe { AXIsProcessTrustedWithOptions(&prompt) };
}

pub fn open_settings(what: u8) {
    let page = if what == FULL_DISK { "Privacy_AllFiles" } else { "Privacy_Accessibility" };
    let url = NSURL::URLWithString(&NSString::from_str(&format!("x-apple.systempreferences:com.apple.preference.security?{page}")));
    url.map(|url| NSWorkspace::sharedWorkspace().openURL(&url));
}

pub fn paste() {
    let key = (0..64).find(|code| crate::hotkey::typed(*code, false) == "v").unwrap_or(9);
    for down in [true, false] {
        // SAFETY: an event created, posted and released here; 1 << 20 is the Command key, tap 0 the keyboard's own.
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), key, down);
            if !event.is_null() {
                CGEventSetFlags(event, 1 << 20);
                CGEventPost(0, event);
                crate::CFRelease(event);
            }
        }
    }
}
