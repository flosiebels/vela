//! Request Accessibility only through Privacy settings or a window action.

use crate::config::home;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use std::ffi::c_void;
use std::path::Path;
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

pub const KEYS: u8 = 1;
pub const WINDOWS: u8 = 2;

static ALLOWED: AtomicU8 = AtomicU8::new(0);

pub fn allowed(what: u8) -> bool {
    ALLOWED.load(Ordering::Relaxed) & what == what
}

// macOS tracks key posting and window control separately.
pub fn wanted() -> u8 {
    let config = crate::config::get();
    (config.clipboard_paste as u8 * KEYS) | (config.windows as u8 * WINDOWS)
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
    if crate::config::preview() {
        return;
    }
    let wanted = wanted();
    // SAFETY: both preflight calls take no arguments and show no prompt.
    record(KEYS, wanted & KEYS != 0 && unsafe { CGPreflightPostEventAccess() });
    record(WINDOWS, wanted & WINDOWS != 0 && unsafe { AXIsProcessTrusted() });
}

pub fn look_for_windows() -> bool {
    // SAFETY: plain C call without arguments.
    record(WINDOWS, unsafe { AXIsProcessTrusted() })
}

// Avoid touching protected folders just to check a learned path or draw its
// icon. Let Spotlight and the user decide what to search and open.
pub fn guarded(path: &str) -> bool {
    protected(Path::new(path), &home())
}

fn protected(path: &Path, home: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(home) else { return false };
    ["Desktop", "Documents", "Downloads"].iter().any(|dir| relative.starts_with(dir))
}

// Request window access first. It usually covers key posting too.
pub fn request_accessibility() {
    if crate::config::preview() {
        return;
    }
    let wanted = wanted();
    if wanted & WINDOWS != 0 && !look_for_windows() {
        ask_for_windows();
    }
    // SAFETY: plain C calls without arguments.
    unsafe {
        if wanted & KEYS != 0 && !CGPreflightPostEventAccess() && (wanted & WINDOWS == 0 || AXIsProcessTrusted()) {
            CGRequestPostEventAccess();
        }
    }
    open_settings("Privacy_Accessibility");
}

pub fn ask_for_windows() {
    let prompt = NSDictionary::from_slices(&[&*NSString::from_str("AXTrustedCheckOptionPrompt")], &[&*NSNumber::numberWithBool(true)]);
    // SAFETY: a dictionary of the one option there is, which is a string, to a boolean.
    unsafe { AXIsProcessTrustedWithOptions(&prompt) };
}

pub fn disk_settings() {
    if !crate::config::preview() {
        open_settings("Privacy_AllFiles");
    }
}

fn open_settings(page: &str) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_folders_match_whole_components_under_the_home_directory() {
        let home = Path::new("/test/home");
        for path in ["Desktop", "Desktop/notes", "Documents/projects/work.txt", "Downloads/example.pdf"] {
            assert!(protected(&home.join(path), home));
        }
        for path in ["Desktop Pictures", "Documents-old/report.txt", "Applications/Downloads", "/test/other/Desktop"] {
            assert!(!protected(&home.join(path), home));
        }
    }
}
