//! Carbon shortcuts use modifier+key, e.g. alt+space or ctrl+#49.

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
    fn GetEventParameter(event: *mut c_void, name: u32, kind: u32, actual_kind: *mut u32, size: usize, actual_size: *mut usize, data: *mut EventHotKeyID) -> i32;
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: *const c_void) -> *const c_void;
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    fn LMGetKbdType() -> u8;
    #[allow(clippy::too_many_arguments)]
    fn UCKeyTranslate(layout: *const u8, code: u16, action: u16, modifiers: u32, keyboard: u32, options: u32, dead: *mut u32, capacity: usize, length: *mut usize, text: *mut u16) -> i32;
}

// Name, label, Carbon bit, AppKit flag.
const MODIFIERS: [(&str, &str, u32, usize); 4] =
    [("ctrl", "⌃", 0x1000, 1 << 18), ("alt", "⌥", 0x800, 1 << 19), ("shift", "⇧", 0x200, 1 << 17), ("cmd", "⌘", 0x100, 1 << 20)];

const KEYS: &[u8] = b"asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj'k;\\,/nm.";

const NAMED: [(u32, &str, &str); 36] = [
    (49, "space", ""),
    (36, "return", "↩"),
    (48, "tab", "⇥"),
    (51, "delete", "⌫"),
    (53, "escape", "⎋"),
    (123, "left", "←"),
    (124, "right", "→"),
    (125, "down", "↓"),
    (126, "up", "↑"),
    (115, "home", "↖"),
    (119, "end", "↘"),
    (116, "pageup", "⇞"),
    (121, "pagedown", "⇟"),
    (117, "forwarddelete", "⌦"),
    (71, "clear", "⌧"),
    (76, "keypadenter", "⌤"),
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
    (105, "f13", "F13"),
    (107, "f14", "F14"),
    (113, "f15", "F15"),
    (106, "f16", "F16"),
    (64, "f17", "F17"),
    (79, "f18", "F18"),
    (80, "f19", "F19"),
    (90, "f20", "F20"),
];

const ALONE: usize = 16;

pub const LAUNCHER: usize = 0;
pub const CLIPBOARD: usize = 1;
pub const WINDOWS: usize = 2;

pub const SLOTS: usize = WINDOWS + crate::windows::CONTROLS.len();

static REGISTERED: [AtomicPtr<c_void>; SLOTS] = [const { AtomicPtr::new(std::ptr::null_mut()) }; SLOTS];
static HANDLING: AtomicBool = AtomicBool::new(false);

extern "C" fn pressed(_: *mut c_void, event: *mut c_void, _: *mut c_void) -> i32 {
    let mut id = EventHotKeyID { signature: 0, id: 0 };
    // SAFETY: asks the event for its hotkey id ('----' of type 'hkid'), which is what `id` has room for.
    unsafe { GetEventParameter(event, u32::from_be_bytes(*b"----"), u32::from_be_bytes(*b"hkid"), std::ptr::null_mut(), size_of::<EventHotKeyID>(), std::ptr::null_mut(), &mut id) };
    match (id.id as usize).wrapping_sub(1) {
        LAUNCHER => crate::ui::toggle(),
        CLIPBOARD => crate::ui::toggle_clipboard(),
        slot => crate::windows::act(slot - WINDOWS),
    }
    0
}

pub fn chosen(slot: usize) -> String {
    crate::config::get().hotkeys.get(slot).cloned().unwrap_or_default()
}

pub fn listen(slot: usize) -> bool {
    let hotkey = chosen(slot);
    if hotkey.is_empty() {
        clear(slot);
        return true;
    }
    set(slot, &hotkey)
}

pub fn windows(on: bool) {
    for slot in WINDOWS..SLOTS {
        if on { listen(slot); } else { clear(slot) }
    }
}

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
    code.filter(|code| modifiers & !0x200 != 0 || NAMED[ALONE..].iter().any(|named| named.0 == *code)).map(|code| (code, modifiers))
}

pub fn from_event(code: u16, flags: usize) -> Option<String> {
    let mut hotkey: String = MODIFIERS.iter().filter(|modifier| flags & modifier.3 != 0).map(|modifier| format!("{}+", modifier.0)).collect();
    match NAMED.iter().find(|named| named.0 == code as u32) {
        Some(named) => hotkey.push_str(named.1),
        None => hotkey.push_str(&format!("#{code}")),
    }
    parse(&hotkey).map(|_| hotkey)
}

pub fn label(hotkey: &str) -> String {
    let Some((code, modifiers)) = parse(hotkey) else { return hotkey.to_string() };
    let mut label: String = MODIFIERS.iter().filter(|modifier| modifiers & modifier.2 != 0).map(|modifier| modifier.1).collect();
    match NAMED.iter().find(|named| named.0 == code) {
        Some((49, ..)) => label.push_str(&format!(" {}", t("hotkey.space"))),
        Some(named) => label.push_str(named.2),
        None => {
            let typed = typed(code as u16, false).to_uppercase();
            label.push_str(&if typed.trim().is_empty() || typed.chars().any(char::is_control) { format!("#{code}") } else { typed });
        }
    }
    label
}

pub fn taken(slot: usize, hotkey: &str) -> bool {
    let wanted = parse(hotkey);
    wanted.is_some() && crate::config::get().hotkeys.iter().enumerate().any(|(other, key)| other != slot && parse(key) == wanted)
}

pub fn typed(code: u16, shift: bool) -> String {
    let (mut text, mut length, mut dead) = ([0u16; 4], 0, 0);
    // SAFETY: the layout data belongs to the input source, which is released after its last use;
    // the buffer holds four UTF-16 units. Action 0 is a key press, option 1 ignores dead keys.
    unsafe {
        let source = TISCopyCurrentKeyboardLayoutInputSource();
        if source.is_null() {
            return String::new();
        }
        let layout = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
        if !layout.is_null() {
            UCKeyTranslate(CFDataGetBytePtr(layout), code, 0, if shift { 2 } else { 0 }, LMGetKbdType() as u32, 1, &mut dead, text.len(), &mut length, text.as_mut_ptr());
        }
        crate::CFRelease(source);
    }
    String::from_utf16_lossy(&text[..length.min(4)])
}

pub fn clear(slot: usize) {
    let registered = REGISTERED[slot].swap(std::ptr::null_mut(), Ordering::Relaxed);
    if !registered.is_null() {
        // SAFETY: `registered` came from RegisterEventHotKey and is unregistered once.
        unsafe { UnregisterEventHotKey(registered) };
    }
}

pub fn set(slot: usize, hotkey: &str) -> bool {
    clear(slot);
    let Some((code, modifiers)) = parse(hotkey) else { return false };
    if crate::config::preview() {
        return true;
    }
    let down = EventTypeSpec { class: u32::from_be_bytes(*b"keyb"), kind: 5 };
    let id = EventHotKeyID { signature: u32::from_be_bytes(*b"vela"), id: slot as u32 + 1 };
    let mut registered = std::ptr::null_mut();
    // SAFETY: plain C calls with valid pointers; the handler is a function and lives forever.
    let ok = unsafe {
        let target = GetApplicationEventTarget();
        if !HANDLING.swap(true, Ordering::Relaxed) {
            InstallEventHandler(target, pressed, 1, &down, std::ptr::null_mut(), std::ptr::null_mut());
        }
        RegisterEventHotKey(code, modifiers, id, target, 0, &mut registered) == 0
    };
    REGISTERED[slot].store(if ok { registered } else { std::ptr::null_mut() }, Ordering::Relaxed);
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
        assert_eq!(parse("k"), None);
        assert_eq!(parse("shift+k"), None);
        assert_eq!(parse("cmd"), None);
        assert_eq!(parse("cmd+nonsense"), None);
        assert_eq!(parse("f13"), Some((105, 0)));
        assert_eq!(parse("home"), None);
        assert_eq!(parse("cmd+home"), Some((115, 0x100)));
        assert_eq!(parse("ctrl+#115"), Some((115, 0x1000)));
    }

    #[test]
    fn names() {
        for (at, named) in NAMED.iter().enumerate() {
            assert!(NAMED[at + 1..].iter().all(|other| other.0 != named.0 && other.1 != named.1), "{}", named.1);
            assert_eq!(at >= ALONE, named.1.starts_with('f') && named.1[1..].parse::<u8>().is_ok(), "{}", named.1);
            assert_eq!(from_event(named.0 as u16, 1 << 20), Some(format!("cmd+{}", named.1)));
        }
        assert_eq!(label("cmd+home"), "⌘↖");
        assert_eq!(label("ctrl+alt+f13"), "⌃⌥F13");
        assert_eq!(label("ctrl+#115"), "⌃↖");
    }

    #[test]
    fn events() {
        assert_eq!(from_event(49, 1 << 19).as_deref(), Some("alt+space"));
        assert_eq!(from_event(40, 1 << 20 | 1 << 17).as_deref(), Some("shift+cmd+#40"));
        assert_eq!(from_event(40, 0), None);
        assert_eq!(parse(&from_event(40, 1 << 18).unwrap()), Some((40, 0x1000)));
    }
}
