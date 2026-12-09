//! The global hotkey. It goes through Carbon, which needs no Accessibility
//! permission and never sees any other key the user presses.
//!
//! A hotkey is written as modifiers and one key joined by `+`: `alt+space`,
//! `cmd+shift+k`, or with a raw key code, `ctrl+#49`.

use crate::lang::t;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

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
    fn UnregisterEventHotKey(hotkey: *mut c_void) -> i32;
    fn CGEventCreateKeyboardEvent(source: *const c_void, code: u16, down: bool) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventKeyboardGetUnicodeString(event: *mut c_void, capacity: usize, length: *mut usize, text: *mut u16);
    fn CFRelease(object: *mut c_void);
}

/// (name in a hotkey, symbol shown, Carbon modifier bit, AppKit modifier flag)
const MODIFIERS: [(&str, &str, u32, usize); 4] =
    [("ctrl", "⌃", 0x1000, 1 << 18), ("alt", "⌥", 0x800, 1 << 19), ("shift", "⇧", 0x200, 1 << 17), ("cmd", "⌘", 0x100, 1 << 20)];

/// ANSI virtual key codes: a key's position in this string is its code.
const KEYS: &[u8] = b"asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj'k;\\,/nm.";

/// Keys with a name of their own: (key code, name in a hotkey, what is shown).
const NAMED: [(u32, &str, &str); 21] = [
    (49, "space", ""),
    (36, "return", "↩"),
    (48, "tab", "⇥"),
    (51, "delete", "⌫"),
    (53, "escape", "⎋"),
    (123, "left", "←"),
    (124, "right", "→"),
    (125, "down", "↓"),
    (126, "up", "↑"),
    (122, "f1", "F1"),
    (120, "f2", "F2"),
    (99, "f3", "F3"),
    (118, "f4", "F4"),
    (96, "f5", "F5"),
    (97, "f6", "F6"),
    (98, "f7", "F7"),
    (100, "f8", "F8"),
    (101, "f9", "F9"),
    (109, "f10", "F10"),
    (103, "f11", "F11"),
    (111, "f12", "F12"),
];

static REGISTERED: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static HANDLING: AtomicBool = AtomicBool::new(false);

extern "C" fn pressed(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
    crate::ui::toggle();
    0
}

/// Parses a hotkey into a Carbon (key code, modifiers) pair.
pub fn parse(hotkey: &str) -> Option<(u32, u32)> {
    let (mut code, mut modifiers) = (None, 0);
    for part in hotkey.trim().to_lowercase().split('+').map(str::trim) {
        let part = match part {
            "control" => "ctrl",
            "opt" | "option" => "alt",
            "command" => "cmd",
            "enter" => "return",
            "esc" => "escape",
            part => part,
        };
        if let Some(modifier) = MODIFIERS.iter().find(|modifier| modifier.0 == part) {
            modifiers |= modifier.2;
        } else if let Some(named) = NAMED.iter().find(|named| named.1 == part) {
            code = Some(named.0);
        } else if let Some(number) = part.strip_prefix('#') {
            code = Some(number.parse().ok().filter(|code| *code < 128)?);
        } else if part.len() == 1 && part != "\0" {
            code = Some(KEYS.iter().position(|key| *key == part.as_bytes()[0])? as u32);
        } else {
            return None;
        }
    }
    // A key alone would be taken away from every other app, unless it is a function key.
    code.filter(|code| modifiers & !0x200 != 0 || NAMED[9..].iter().any(|named| named.0 == *code)).map(|code| (code, modifiers))
}

/// The hotkey for a key press as AppKit reports it, if it can be one.
pub fn from_event(code: u16, flags: usize) -> Option<String> {
    let mut hotkey: String = MODIFIERS.iter().filter(|modifier| flags & modifier.3 != 0).map(|modifier| format!("{}+", modifier.0)).collect();
    match NAMED.iter().find(|named| named.0 == code as u32) {
        Some(named) => hotkey.push_str(named.1),
        None => hotkey.push_str(&format!("#{code}")),
    }
    parse(&hotkey).map(|_| hotkey)
}

/// How a hotkey is shown to the user: "⌥ Space", "⌃⇧K".
pub fn label(hotkey: &str) -> String {
    let Some((code, modifiers)) = parse(hotkey) else { return hotkey.to_string() };
    let mut label: String = MODIFIERS.iter().filter(|modifier| modifiers & modifier.2 != 0).map(|modifier| modifier.1).collect();
    match NAMED.iter().find(|named| named.0 == code) {
        Some((49, ..)) => label.push_str(&format!(" {}", t("Space"))),
        Some(named) => label.push_str(named.2),
        None => {
            // What the key types on the current keyboard layout.
            let (mut text, mut length) = ([0u16; 4], 0);
            // SAFETY: the event is created, read and released here; the buffer holds four UTF-16 units.
            unsafe {
                let event = CGEventCreateKeyboardEvent(std::ptr::null(), code as u16, true);
                if !event.is_null() {
                    CGEventSetFlags(event, 0);
                    CGEventKeyboardGetUnicodeString(event, text.len(), &mut length, text.as_mut_ptr());
                    CFRelease(event);
                }
            }
            label.push_str(&String::from_utf16_lossy(&text[..length.min(4)]).to_uppercase());
        }
    }
    label
}

/// Stops listening for the hotkey.
pub fn clear() {
    let registered = REGISTERED.swap(std::ptr::null_mut(), Ordering::Relaxed);
    if !registered.is_null() {
        // SAFETY: `registered` came from RegisterEventHotKey and is unregistered once.
        unsafe { UnregisterEventHotKey(registered) };
    }
}

/// Makes `hotkey` the one that opens Vela. False if it cannot be parsed or
/// the system refuses it; no hotkey is active then.
pub fn set(hotkey: &str) -> bool {
    clear();
    let Some((code, modifiers)) = parse(hotkey) else { return false };
    let down = EventTypeSpec { class: u32::from_be_bytes(*b"keyb"), kind: 5 };
    let id = EventHotKeyID { signature: u32::from_be_bytes(*b"vela"), id: 1 };
    let mut registered = std::ptr::null_mut();
    // SAFETY: plain C calls with valid pointers; the handler is a function and lives forever.
    let ok = unsafe {
        let target = GetApplicationEventTarget();
        if !HANDLING.swap(true, Ordering::Relaxed) {
            InstallEventHandler(target, pressed, 1, &down, std::ptr::null_mut(), std::ptr::null_mut());
        }
        RegisterEventHotKey(code, modifiers, id, target, 0, &mut registered) == 0
    };
    REGISTERED.store(if ok { registered } else { std::ptr::null_mut() }, Ordering::Relaxed);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(parse("alt+space"), Some((49, 0x800)));
        assert_eq!(parse(" Cmd + Shift + K "), Some((40, 0x300)));
        assert_eq!(parse("ctrl+#49"), Some((49, 0x1000)));
        assert_eq!(parse("f5"), Some((96, 0)));
        assert_eq!(parse("k"), None); // a plain key
        assert_eq!(parse("shift+k"), None); // still typing
        assert_eq!(parse("cmd"), None);
        assert_eq!(parse("cmd+nonsense"), None);
    }

    #[test]
    fn events() {
        assert_eq!(from_event(49, 1 << 19).as_deref(), Some("alt+space"));
        assert_eq!(from_event(40, 1 << 20 | 1 << 17).as_deref(), Some("shift+cmd+#40"));
        assert_eq!(from_event(40, 0), None);
        assert_eq!(parse(&from_event(40, 1 << 18).unwrap()), Some((40, 0x1000)));
    }
}
