//! The window controls: what the three buttons in a window's corner do (close, minimize,
//! full screen), and putting the window where it is wanted: on one half of the screen,
//! all over it, or in its middle. They act on the window in front, whichever app it
//! belongs to, from a global shortcut or from the launcher. Where a window was before it
//! was put somewhere is remembered for as long as Vela runs, so that it can go back.
//!
//! Other apps' windows are reached through the Accessibility API, which needs the
//! Accessibility permission. Vela asks a window where it is and tells it where to go;
//! it never reads what the window shows.

use crate::{access, native, settings, ui};
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::{NSScreen, NSWorkspace};
use objc2_foundation::{NSRect, NSString};
use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> *mut c_void;
    fn AXUIElementCopyAttributeValue(element: *mut c_void, attribute: &NSString, value: *mut *mut c_void) -> i32;
    fn AXUIElementSetAttributeValue(element: *mut c_void, attribute: &NSString, value: *const c_void) -> i32;
    fn AXUIElementPerformAction(element: *mut c_void, action: &NSString) -> i32;
    fn AXValueCreate(kind: u32, value: *const c_void) -> *mut c_void;
    fn AXValueGetValue(value: *mut c_void, kind: u32, out: *mut c_void) -> bool;
    fn AXValueGetTypeID() -> usize;
    fn CFGetTypeID(object: *const c_void) -> usize;
    static kCFBooleanTrue: *const c_void;
    static kCFBooleanFalse: *const c_void;
    fn CFEqual(one: *const c_void, other: *const c_void) -> bool;
    fn CFRelease(object: *mut c_void);
}

/// The kinds of value a window's place is told in: a CGPoint and a CGSize.
const POINT: u32 = 1;
const SIZE: u32 = 2;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Left,
    Right,
    Top,
    Bottom,
    Maximize,
    Center,
    Back,
    FullScreen,
    Minimize,
    Close,
}

pub struct Control {
    pub kind: Kind,
    pub name: &'static str,   // in English: shown translated
    pub id: &'static str,     // what the settings file and `--window` call it
    pub symbol: &'static str, // SF Symbol
    pub color: u32,           // of its icon in the launcher
    pub hotkey: &'static str, // unless the user chose another; empty: none
}

const fn control(kind: Kind, name: &'static str, id: &'static str, symbol: &'static str, color: u32, hotkey: &'static str) -> Control {
    Control { kind, name, id, symbol, color, hotkey }
}

/// Every control, in the order the settings list them. The last three are the buttons in a
/// window's corner, in their colors; macOS has shortcuts of its own for those, so Vela
/// gives them none until the user does.
pub const CONTROLS: [Control; 10] = [
    control(Kind::Left, "Left Half", "left", "rectangle.lefthalf.filled", 0x0a84ff, "ctrl+alt+left"),
    control(Kind::Right, "Right Half", "right", "rectangle.righthalf.filled", 0x0a84ff, "ctrl+alt+right"),
    control(Kind::Top, "Top Half", "top", "rectangle.tophalf.filled", 0x0a84ff, "ctrl+alt+up"),
    control(Kind::Bottom, "Bottom Half", "bottom", "rectangle.bottomhalf.filled", 0x0a84ff, "ctrl+alt+down"),
    control(Kind::Maximize, "Maximize Window", "maximize", "rectangle.inset.filled", 0x0a84ff, "ctrl+alt+return"),
    control(Kind::Center, "Center Window", "center", "rectangle.center.inset.filled", 0x0a84ff, "ctrl+alt+c"),
    control(Kind::Back, "Previous Position", "back", "arrow.uturn.backward", 0x0a84ff, "ctrl+alt+delete"),
    control(Kind::FullScreen, "Full Screen", "fullscreen", "arrow.up.left.and.arrow.down.right", 0x34c759, ""),
    control(Kind::Minimize, "Minimize Window", "minimize", "minus", 0xffb30f, ""),
    control(Kind::Close, "Close Window", "close", "xmark", 0xff3b30, ""),
];

/// Something the Accessibility API handed out, given back when it is no longer needed.
struct Element(*mut c_void);

// SAFETY: what the Accessibility API hands out may be used, kept and given back on any thread.
unsafe impl Send for Element {}

impl Drop for Element {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a Create or Copy call, is not null and is released once.
        unsafe { CFRelease(self.0) };
    }
}

impl Element {
    fn of(pointer: *mut c_void) -> Option<Element> {
        (!pointer.is_null()).then(|| Element(pointer)) // made only of what is there: giving back nothing is a crash
    }

    /// What the element has under the name `attribute`, if anything.
    fn copy(&self, attribute: &str) -> Option<Element> {
        let mut value = std::ptr::null_mut();
        // SAFETY: a valid element, a string for the attribute's name and room for one pointer.
        let error = unsafe { AXUIElementCopyAttributeValue(self.0, &NSString::from_str(attribute), &mut value) };
        Element::of(value).filter(|_| error == 0)
    }

    /// A point or a size of the element: both are two numbers.
    fn pair(&self, attribute: &str, kind: u32) -> Option<[f64; 2]> {
        let (value, mut pair) = (self.copy(attribute)?, [0.0; 2]);
        // SAFETY: `pair` has the layout of a CGPoint and of a CGSize; a value of another kind is refused,
        // and what an app hands out that is no such value at all is not asked.
        unsafe { CFGetTypeID(value.0) == AXValueGetTypeID() && AXValueGetValue(value.0, kind, pair.as_mut_ptr().cast()) }.then_some(pair)
    }

    fn put(&self, attribute: &str, kind: u32, pair: [f64; 2]) {
        // SAFETY: as in `pair`; the value is created, handed over and released here.
        if let Some(value) = Element::of(unsafe { AXValueCreate(kind, pair.as_ptr().cast()) }) {
            unsafe { AXUIElementSetAttributeValue(self.0, &NSString::from_str(attribute), value.0) };
        }
    }

    /// Whether something about the element that is either so or not is so.
    fn is(&self, attribute: &str) -> bool {
        // SAFETY: the constant is valid for the process lifetime; only the pointers are compared.
        self.copy(attribute).is_some_and(|value| value.0.cast_const() == unsafe { kCFBooleanTrue })
    }

    fn turn(&self, attribute: &str, on: bool) {
        // SAFETY: the constants are valid for the process lifetime.
        unsafe { AXUIElementSetAttributeValue(self.0, &NSString::from_str(attribute), if on { kCFBooleanTrue } else { kCFBooleanFalse }) };
    }
}

/// A window Vela moved, and where it was each time before that, the latest place last.
struct Moved {
    pid: i32,
    window: Element,
    places: Vec<[f64; 4]>,
}

/// The windows Vela moved, the one moved last at the end. Kept in memory only, and not
/// forever: of the windows the latest forty, of the places of each the latest twenty.
static MOVED: Mutex<Vec<Moved>> = Mutex::new(Vec::new());
const WINDOWS_KEPT: usize = 40;
const PLACES_KEPT: usize = 20;

/// Where in `moved` the `window` of the app with `pid` is.
fn known(moved: &[Moved], pid: i32, window: &Element) -> Option<usize> {
    // SAFETY: compares two valid elements, which are equal if they stand for the same window.
    moved.iter().position(|known| known.pid == pid && unsafe { CFEqual(known.window.0, window.0) })
}

/// Notes that `window` was at `place` before it was put somewhere else.
fn remember(pid: i32, window: Element, place: [f64; 4]) {
    let mut moved = MOVED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut entry = match known(&moved, pid, &window) {
        Some(at) => moved.remove(at),
        None => Moved { pid, window, places: Vec::new() },
    };
    if entry.places.last() != Some(&place) {
        entry.places.push(place);
    }
    let surplus = entry.places.len().saturating_sub(PLACES_KEPT);
    entry.places.drain(..surplus);
    moved.push(entry);
    let surplus = moved.len().saturating_sub(WINDOWS_KEPT);
    moved.drain(..surplus);
}

/// Where `window` was before it was last put somewhere, which is then no longer remembered:
/// asked again, the answer is the place before that.
fn recall(pid: i32, window: &Element) -> Option<[f64; 4]> {
    let mut moved = MOVED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let at = known(&moved, pid, window)?;
    let place = moved[at].places.pop();
    if moved[at].places.is_empty() {
        moved.remove(at);
    }
    place
}

/// A screen as [left, top, width, height], counted from the top left corner of the first
/// screen downwards, which is how the Accessibility API counts: all of it, and the part the
/// menu bar and the Dock leave free.
type Screen = ([f64; 4], [f64; 4]);

fn screens(mtm: MainThreadMarker) -> Vec<Screen> {
    let screens = NSScreen::screens(mtm).to_vec();
    // AppKit counts from the bottom left corner of the first screen upwards.
    let height = screens.first().map_or(0.0, |first| first.frame().size.height);
    let turned = |rect: NSRect| [rect.origin.x, height - rect.origin.y - rect.size.height, rect.size.width, rect.size.height];
    screens.iter().map(|screen| (turned(screen.frame()), turned(screen.visibleFrame()))).collect()
}

/// The free part of the screen that shows most of `window`; of the first one, if none shows any of it.
fn screen_of(window: [f64; 4], screens: &[Screen]) -> Option<[f64; 4]> {
    let shared = |from: f64, length: f64, other: f64, other_length: f64| ((from + length).min(other + other_length) - from.max(other)).max(0.0);
    let shown = |screen: &Screen| shared(window[0], window[2], screen.0[0], screen.0[2]) * shared(window[1], window[3], screen.0[1], screen.0[3]);
    let most = screens.iter().max_by(|a, b| shown(a).total_cmp(&shown(b)))?;
    Some(if shown(most) > 0.0 { most.1 } else { screens[0].1 })
}

/// The size a control asks a window of `size` to take on a screen whose free part is `free`.
fn size(kind: Kind, size: [f64; 2], free: [f64; 4]) -> [f64; 2] {
    let [_, _, width, height] = free;
    // Of an odd number of points, the right and the bottom half get the one more.
    let (half_width, half_height) = ((width / 2.0).floor(), (height / 2.0).floor());
    match kind {
        Kind::Left => [half_width, height],
        Kind::Right => [width - half_width, height],
        Kind::Top => [width, half_height],
        Kind::Bottom => [width, height - half_height],
        Kind::Maximize => [width, height],
        _ => [size[0].min(width), size[1].min(height)], // in the middle it stays as large as it is, if that fits
    }
}

/// Where the top left corner of a window of `size` goes. Asked twice: for the size that was
/// asked for, and for the one the app then gave its window, which may be another: many windows
/// will not be narrower than their toolbar, and a terminal grows by whole letters. Such a
/// window still touches the edge its half is on, and its top left corner stays in sight.
fn origin(kind: Kind, size: [f64; 2], free: [f64; 4]) -> [f64; 2] {
    let [left, top, width, height] = free;
    let x = match kind {
        Kind::Right => left + width - size[0],
        Kind::Center => left + ((width - size[0]) / 2.0).round(),
        _ => left,
    };
    let y = match kind {
        Kind::Bottom => top + height - size[1],
        Kind::Center => top + ((height - size[1]) / 2.0).round(),
        _ => top,
    };
    [x.max(left), y.max(top)]
}

/// The window the app with `pid` has in front.
fn front(pid: i32) -> Option<Element> {
    // SAFETY: creates an element for any process id; one that no app has answers nothing later.
    let app = Element::of(unsafe { AXUIElementCreateApplication(pid) })?;
    ["AXFocusedWindow", "AXMainWindow"].iter().find_map(|window| app.copy(window))
}

/// Where a window is: [left, top, width, height].
fn frame(window: &Element) -> Option<[f64; 4]> {
    let (at, size) = (window.pair("AXPosition", POINT)?, window.pair("AXSize", SIZE)?);
    Some([at[0], at[1], size[0], size[1]])
}

/// Does to the front window of the app with `pid` what the control of this `kind` is for.
/// Every step is a question to that app, which may take its time: not for the main thread,
/// and for one thread only, `worker`'s, while Vela runs as the launcher.
fn apply(kind: Kind, pid: i32, screens: &[Screen]) -> Option<()> {
    let window = front(pid)?;
    match kind {
        // SAFETY: a valid element and the name of the action a button has.
        Kind::Close => drop(unsafe { AXUIElementPerformAction(window.copy("AXCloseButton")?.0, &NSString::from_str("AXPress")) }),
        Kind::Minimize => window.turn("AXMinimized", true),
        Kind::FullScreen => window.turn("AXFullScreen", !window.is("AXFullScreen")),
        Kind::Back => {
            let [left, top, width, height] = recall(pid, &window)?;
            window.put("AXPosition", POINT, [left, top]);
            window.put("AXSize", SIZE, [width, height]);
        }
        _ => {
            let now = frame(&window)?;
            let free = screen_of(now, screens)?;
            let wanted = size(kind, [now[2], now[3]], free);
            // To where it will be first: an app may refuse a size that would not fit where the window is now.
            window.put("AXPosition", POINT, origin(kind, wanted, free));
            window.put("AXSize", SIZE, wanted);
            let given = window.pair("AXSize", SIZE).unwrap_or(wanted);
            if given != wanted {
                window.put("AXPosition", POINT, origin(kind, given, free));
            }
            // Where it was is worth going back to if it is somewhere else now.
            if frame(&window).is_none_or(|after| after != now) {
                remember(pid, window, now);
            }
        }
    }
    Some(())
}

/// What a control's shortcut and its command in the launcher do: `at` is its place in `CONTROLS`.
/// Called from outside GPUI, on the main thread.
pub fn act(at: usize) {
    let (Some(control), Some(mtm)) = (CONTROLS.get(at), MainThreadMarker::new()) else { return };
    if native::UNSEEN.load(Ordering::Relaxed) {
        return; // a window shown nowhere, for a test or a picture, moves nothing
    }
    if !access::look_for_windows() {
        // macOS asks once, the first time. From then on Vela's Privacy tab says what is missing and leads to where it is given.
        access::ask_for_windows();
        return ui::with_app(settings::open_privacy);
    }
    let Some(app) = NSWorkspace::sharedWorkspace().frontmostApplication() else { return };
    // SAFETY: a property getter that returns a pid_t.
    let pid: i32 = unsafe { msg_send![&app, processIdentifier] };
    // The launcher never is the app in front; the settings can be, and they have one size and their own place.
    if pid != std::process::id() as i32 {
        // Refused only if the worker is gone, which it is not while Vela runs.
        let _ = worker().send((control.kind, pid, screens(mtm)));
    }
}

/// Where what is to be done to a window is handed in: one thread does it all, one after the
/// other and in the order asked for. Two controls at once would each ask the window where it is
/// and tell it where to go, and note where it was, in whichever order they got to it.
fn worker() -> &'static Sender<(Kind, i32, Vec<Screen>)> {
    static WORKER: OnceLock<Sender<(Kind, i32, Vec<Screen>)>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (hand_in, asked) = channel::<(Kind, i32, Vec<Screen>)>();
        std::thread::spawn(move || {
            for (kind, pid, screens) in asked {
                apply(kind, pid, &screens);
            }
        });
        hand_in
    })
}

/// `vela --window [control [pid]]`: says where the front window of the app in front (or of the
/// one with `pid`) is and where each control would put it; with a control named, as in the
/// settings file, it does that to the window.
pub fn try_out(control: Option<&str>, pid: Option<i32>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let screens = screens(mtm);
    let front_app = || NSWorkspace::sharedWorkspace().frontmostApplication().map(|app| unsafe { msg_send![&app, processIdentifier] });
    let Some(pid) = pid.or_else(front_app) else { return println!("no app is in front") };
    println!("allowed: {}; app {pid}; screens {screens:?}", access::look_for_windows());
    let Some(now) = front(pid).as_ref().and_then(frame) else { return println!("that app shows no window Vela can reach") };
    println!("window    {now:?}");
    match control.map(|id| CONTROLS.iter().find(|control| control.id == id)) {
        Some(Some(control)) => {
            apply(control.kind, pid, &screens);
            std::thread::sleep(std::time::Duration::from_millis(400)); // a window may glide to its place
            println!("{:<9} {:?}", control.id, front(pid).as_ref().and_then(frame));
        }
        Some(None) => println!("controls: {}", CONTROLS.map(|control| control.id).join(", ")),
        None => {
            let Some(free) = screen_of(now, &screens) else { return };
            for control in CONTROLS.iter().filter(|control| control.kind as usize <= Kind::Center as usize) {
                let wanted = size(control.kind, [now[2], now[3]], free);
                println!("{:<9} {:?} {wanted:?}", control.id, origin(control.kind, wanted, free));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen of 1440 by 900 points with a menu bar of 25 and a Dock of 70, and a larger one to its right.
    const SCREENS: [Screen; 2] = [([0.0, 0.0, 1440.0, 900.0], [0.0, 25.0, 1440.0, 805.0]), ([1440.0, -180.0, 1920.0, 1080.0], [1440.0, -155.0, 1920.0, 1055.0])];

    fn placed(kind: Kind, window: [f64; 4]) -> [f64; 4] {
        let free = screen_of(window, &SCREENS).unwrap();
        let size = size(kind, [window[2], window[3]], free);
        let at = origin(kind, size, free);
        [at[0], at[1], size[0], size[1]]
    }

    #[test]
    fn placing() {
        let window = [200.0, 100.0, 800.0, 600.0];
        assert_eq!(placed(Kind::Left, window), [0.0, 25.0, 720.0, 805.0]);
        assert_eq!(placed(Kind::Right, window), [720.0, 25.0, 720.0, 805.0]);
        assert_eq!(placed(Kind::Top, window), [0.0, 25.0, 1440.0, 402.0]);
        assert_eq!(placed(Kind::Bottom, window), [0.0, 427.0, 1440.0, 403.0]); // the halves leave no gap and do not overlap
        assert_eq!(placed(Kind::Maximize, window), [0.0, 25.0, 1440.0, 805.0]);
        assert_eq!(placed(Kind::Center, window), [320.0, 128.0, 800.0, 600.0]);
        // Too large for the screen, it is made to fit before it is put in the middle.
        assert_eq!(placed(Kind::Center, [0.0, 0.0, 2000.0, 600.0]), [0.0, 128.0, 1440.0, 600.0]);
    }

    #[test]
    fn stubborn_windows() {
        let free = SCREENS[0].1;
        // Asked to be 720 points wide, the window stays at 900: on the right it ends at the screen's edge.
        assert_eq!(origin(Kind::Right, [900.0, 805.0], free), [540.0, 25.0]);
        assert_eq!(origin(Kind::Left, [900.0, 805.0], free), [0.0, 25.0]);
        assert_eq!(origin(Kind::Bottom, [1440.0, 500.0], free), [0.0, 330.0]);
        // Wider than the screen, its left edge is the one that stays in sight.
        assert_eq!(origin(Kind::Right, [1600.0, 805.0], free), [0.0, 25.0]);
    }

    #[test]
    fn screens_apart() {
        // Mostly on the second screen: that is the one it is arranged on.
        assert_eq!(placed(Kind::Left, [1300.0, 100.0, 800.0, 600.0]), [1440.0, -155.0, 960.0, 1055.0]);
        assert_eq!(placed(Kind::Right, [1300.0, 100.0, 800.0, 600.0]), [2400.0, -155.0, 960.0, 1055.0]);
        // On neither: the first.
        assert_eq!(screen_of([-5000.0, 0.0, 100.0, 100.0], &SCREENS), Some(SCREENS[0].1));
        assert_eq!(screen_of([0.0, 0.0, 100.0, 100.0], &[]), None);
    }

    #[test]
    fn going_back() {
        // Two apps that do not exist stand for two windows: equal to themselves, not to each other.
        // SAFETY: creates an element for any process id.
        let window = |pid: i32| Element::of(unsafe { AXUIElementCreateApplication(pid) }).unwrap();
        let (first, second) = ([10.0, 20.0, 800.0, 600.0], [0.0, 25.0, 720.0, 805.0]);
        assert_eq!(recall(-7, &window(-7)), None);
        remember(-7, window(-7), first);
        remember(-7, window(-7), second);
        remember(-7, window(-7), second); // put where it is already: nothing new to go back to
        remember(-8, window(-8), [1.0, 2.0, 3.0, 4.0]);
        // The latest place first, then the one before, then nothing; the other window keeps its own.
        assert_eq!(recall(-7, &window(-7)), Some(second));
        assert_eq!(recall(-7, &window(-7)), Some(first));
        assert_eq!(recall(-7, &window(-7)), None);
        assert_eq!(recall(-8, &window(-8)), Some([1.0, 2.0, 3.0, 4.0]));
        // Only so many places are kept, the oldest forgotten first.
        for step in 0..PLACES_KEPT + 5 {
            remember(-9, window(-9), [step as f64, 0.0, 100.0, 100.0]);
        }
        assert_eq!(recall(-9, &window(-9)), Some([PLACES_KEPT as f64 + 4.0, 0.0, 100.0, 100.0]));
        assert_eq!((1..PLACES_KEPT).filter_map(|_| recall(-9, &window(-9))).last(), Some([5.0, 0.0, 100.0, 100.0]));
        assert_eq!(recall(-9, &window(-9)), None);
    }

    #[test]
    fn controls() {
        // Each has its command in the launcher.
        let commands = crate::index::COMMANDS.iter().filter_map(|command| match command.action {
            crate::index::Action::Window(at) => Some(at),
            _ => None,
        });
        assert!(commands.eq(0..CONTROLS.len()));
        for (at, control) in CONTROLS.iter().enumerate() {
            // Each shortcut can be one, and no two controls share a name or a shortcut.
            assert!(control.hotkey.is_empty() || crate::hotkey::parse(control.hotkey).is_some(), "{}", control.id);
            for other in &CONTROLS[..at] {
                assert!(other.id != control.id && other.name != control.name && (control.hotkey.is_empty() || other.hotkey != control.hotkey), "{}", control.id);
            }
        }
    }
}
