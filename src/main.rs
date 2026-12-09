//! Vela: a small, fast, private launcher for macOS.
//!
//! One process, one window, no network code. Press the hotkey, type, hit Return.

mod bench;
mod calc;
mod fuzzy;
mod index;
mod ui;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSApplication, NSApplicationActivationPolicy};
use objc2_foundation::NSString;
use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::time::Instant;

// The global hotkey goes through Carbon: it needs no Accessibility permission.
#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

type EventHandler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(target: *mut c_void, handler: EventHandler, count: usize, types: *const EventTypeSpec, data: *mut c_void, out: *mut *mut c_void) -> i32;
    fn RegisterEventHotKey(code: u32, modifiers: u32, id: EventHotKeyID, target: *mut c_void, options: u32, out: *mut *mut c_void) -> i32;
}

unsafe extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
    fn signal(signal: i32, handler: usize) -> usize;
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
}

extern "C" fn on_hotkey(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
    ui::toggle();
    0
}

/// Parses "alt+space" or "cmd+shift+k" into a Carbon (key code, modifiers) pair.
fn parse_hotkey(spec: &str) -> Option<(u32, u32)> {
    // ANSI virtual key codes: a key's position in this string is its code.
    const KEYS: &[u8] = b"asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj'k;\\,/nm.";
    let (mut code, mut modifiers) = (None, 0);
    for part in spec.trim().to_lowercase().split('+') {
        match part.trim() {
            "cmd" | "command" => modifiers |= 0x100,
            "shift" => modifiers |= 0x200,
            "alt" | "opt" | "option" => modifiers |= 0x800,
            "ctrl" | "control" => modifiers |= 0x1000,
            "space" => code = Some(49),
            "return" | "enter" => code = Some(36),
            key if key.len() == 1 && key != "\0" => code = Some(KEYS.iter().position(|k| *k == key.as_bytes()[0])? as u32),
            _ => return None,
        }
    }
    code.filter(|_| modifiers != 0).map(|code| (code, modifiers))
}

fn register_hotkey(spec: &str) -> bool {
    let Some((code, modifiers)) = parse_hotkey(spec) else { return false };
    let pressed = EventTypeSpec { class: u32::from_be_bytes(*b"keyb"), kind: 5 };
    let id = EventHotKeyID { signature: u32::from_be_bytes(*b"vela"), id: 1 };
    let mut hotkey = std::ptr::null_mut();
    // SAFETY: plain C calls with valid pointers; the handler lives for the whole process.
    unsafe {
        let target = GetApplicationEventTarget();
        InstallEventHandler(target, on_hotkey, 1, &pressed, std::ptr::null_mut(), std::ptr::null_mut()) == 0
            && RegisterEventHotKey(code, modifiers, id, target, 0, &mut hotkey) == 0
    }
}

fn main() {
    let start = Instant::now();
    // SAFETY: plain C call. 0x21 is QOS_CLASS_USER_INTERACTIVE: after an idle gap
    // the main thread must wake on a fast core, or every keystroke costs 4x more.
    unsafe { pthread_set_qos_class_self_np(0x21, 0) };
    let mode = std::env::args().nth(1).unwrap_or_default();
    let Some(mtm) = MainThreadMarker::new() else { return };
    // AppKit needs ~50 ms to connect to the window server; scan apps meanwhile.
    let index = std::thread::spawn(index::Index::load);
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory); // no Dock icon, no menu bar
    ui::init(mtm, index);
    if mode == "--bench" {
        return bench::run(start);
    }
    if mode == "--shot" {
        ui::show();
        std::env::args().nth(3).unwrap_or_default().chars().for_each(|key| ui::press(key.encode_utf8(&mut [0; 4])));
        return bench::shot(&std::env::args().nth(2).unwrap_or_default(), ui::window());
    }

    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let spec = std::fs::read_to_string(home.join(".config/vela/hotkey")).unwrap_or_else(|_| "alt+space".into());
    if !register_hotkey(&spec) {
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(&format!("Vela could not register the hotkey \"{}\".", spec.trim())));
        alert.setInformativeText(&NSString::from_str("Put a combination such as cmd+shift+space into ~/.config/vela/hotkey and start Vela again."));
        alert.runModal();
        return;
    }
    if mode == "--startup" {
        return println!("ready in {:?}", start.elapsed()); // for timing cold starts
    }

    // One instance only: hold an exclusive lock for as long as the process lives.
    let dir = home.join("Library/Application Support/Vela");
    let _ = std::fs::create_dir_all(&dir);
    let lock = std::fs::File::create(dir.join("lock")).ok();
    // SAFETY: flock on an fd we own; SIGCHLD (20) set to SIG_IGN (1) reaps spawned commands.
    unsafe {
        if lock.as_ref().is_some_and(|file| flock(file.as_raw_fd(), 2 | 4) != 0) {
            return eprintln!("vela is already running");
        }
        signal(20, 1);
    }
    ui::warm();
    app.run();
}
