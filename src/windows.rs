use crate::{access, native, settings, ui};
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::{NSRect, NSString};
use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> *mut c_void;
    fn AXUIElementCreateSystemWide() -> *mut c_void;
    fn AXUIElementCopyAttributeValue(element: *mut c_void, attribute: &NSString, value: *mut *mut c_void) -> i32;
    fn AXUIElementSetAttributeValue(element: *mut c_void, attribute: &NSString, value: *const c_void) -> i32;
    fn AXUIElementPerformAction(element: *mut c_void, action: &NSString) -> i32;
    fn AXUIElementSetMessagingTimeout(element: *mut c_void, seconds: f32) -> i32;
    fn AXValueCreate(kind: u32, value: *const c_void) -> *mut c_void;
    fn AXValueGetValue(value: *mut c_void, kind: u32, out: *mut c_void) -> bool;
    fn AXValueGetTypeID() -> usize;
    fn CFGetTypeID(object: *const c_void) -> usize;
    static kCFBooleanTrue: *const c_void;
    static kCFBooleanFalse: *const c_void;
    fn CFEqual(one: *const c_void, other: *const c_void) -> bool;
}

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
    PreviousDisplay,
    NextDisplay,
}

pub struct Control {
    pub kind: Kind,
    pub key: &'static str,
    pub id: &'static str,
    pub symbol: &'static str,
    pub color: u32,
    pub hotkey: &'static str,
}

const fn control(kind: Kind, key: &'static str, id: &'static str, symbol: &'static str, color: u32, hotkey: &'static str) -> Control {
    Control { kind, key, id, symbol, color, hotkey }
}

pub const CONTROLS: [Control; 12] = [
    control(Kind::Left, "command.window.left", "left", "rectangle.lefthalf.filled", 0x0a84ff, "ctrl+alt+left"),
    control(Kind::Right, "command.window.right", "right", "rectangle.righthalf.filled", 0x0a84ff, "ctrl+alt+right"),
    control(Kind::Top, "command.window.top", "top", "rectangle.tophalf.filled", 0x0a84ff, "ctrl+alt+up"),
    control(Kind::Bottom, "command.window.bottom", "bottom", "rectangle.bottomhalf.filled", 0x0a84ff, "ctrl+alt+down"),
    control(Kind::Maximize, "command.window.maximize", "maximize", "rectangle.inset.filled", 0x0a84ff, "ctrl+alt+return"),
    control(Kind::Center, "command.window.center", "center", "rectangle.center.inset.filled", 0x0a84ff, "ctrl+alt+c"),
    control(Kind::Back, "command.window.previous_position", "back", "arrow.uturn.backward", 0x0a84ff, "ctrl+alt+delete"),
    control(Kind::FullScreen, "command.window.fullscreen", "fullscreen", "arrow.up.left.and.arrow.down.right", 0x34c759, ""),
    control(Kind::Minimize, "command.window.minimize", "minimize", "minus", 0xffb30f, ""),
    control(Kind::Close, "command.window.close", "close", "xmark", 0xff3b30, ""),
    control(Kind::PreviousDisplay, "command.window.previous_display", "previous_display", "arrow.left", 0x0a84ff, "ctrl+alt+shift+left"),
    control(Kind::NextDisplay, "command.window.next_display", "next_display", "arrow.right", 0x0a84ff, "ctrl+alt+shift+right"),
];

struct Element(*mut c_void);

// SAFETY: what the Accessibility API hands out may be used, kept and given back on any thread.
unsafe impl Send for Element {}

impl Drop for Element {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a Create or Copy call, is not null and is released once.
        unsafe { crate::CFRelease(self.0) };
    }
}

impl Element {
    fn of(pointer: *mut c_void) -> Option<Element> {
        (!pointer.is_null()).then(|| Element(pointer))
    }

    fn copy(&self, attribute: &str) -> Option<Element> {
        let mut value = std::ptr::null_mut();
        // SAFETY: a valid element, a string for the attribute's name and room for one pointer.
        let error = unsafe { AXUIElementCopyAttributeValue(self.0, &NSString::from_str(attribute), &mut value) };
        Element::of(value).filter(|_| error == 0)
    }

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

    fn is(&self, attribute: &str) -> bool {
        // SAFETY: the constant is valid for the process lifetime; only the pointers are compared.
        self.copy(attribute).is_some_and(|value| value.0.cast_const() == unsafe { kCFBooleanTrue })
    }

    fn turn(&self, attribute: &str, on: bool) {
        // SAFETY: the constants are valid for the process lifetime.
        unsafe { AXUIElementSetAttributeValue(self.0, &NSString::from_str(attribute), if on { kCFBooleanTrue } else { kCFBooleanFalse }) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Layout {
    Left,
    Right,
    Top,
    Bottom,
    Maximized,
    Floating { original: [f64; 2], anchor: [f64; 2] },
}

#[derive(Clone, Copy)]
struct Move {
    before: [f64; 4],
    after: [f64; 4],
    // Undoing a move also brings back the previous layout.
    layout: Layout,
}

struct Moved {
    pid: i32,
    window: Element,
    places: Vec<Move>,
}

static MOVED: Mutex<Vec<Moved>> = Mutex::new(Vec::new());
const WINDOWS_KEPT: usize = 40;
const PLACES_KEPT: usize = 20;

fn known(moved: &[Moved], pid: i32, window: &Element) -> Option<usize> {
    // SAFETY: compares two valid elements, which are equal if they stand for the same window.
    moved.iter().position(|known| known.pid == pid && unsafe { CFEqual(known.window.0, window.0) })
}

fn last_move(pid: i32, window: &Element) -> Option<Move> {
    let moved = crate::lock(&MOVED);
    moved[known(&moved, pid, window)?].places.last().copied()
}

fn remember(pid: i32, window: Element, action: Move) {
    let mut moved = crate::lock(&MOVED);
    let known_at = known(&moved, pid, &window);
    if action.before == action.after {
        // Explicitly maximizing a window already fitted to the screen changes intent only.
        if let Some(last) = known_at.and_then(|at| moved[at].places.last_mut()) {
            *last = Move { before: last.before, ..action };
        }
        return;
    }
    let mut entry = match known_at {
        Some(at) => moved.remove(at),
        None => Moved { pid, window, places: Vec::new() },
    };
    if let Some(last) = entry.places.last_mut().filter(|last| last.before == action.before) {
        *last = action;
    } else {
        entry.places.push(action);
    }
    let surplus = entry.places.len().saturating_sub(PLACES_KEPT);
    entry.places.drain(..surplus);
    moved.push(entry);
    let surplus = moved.len().saturating_sub(WINDOWS_KEPT);
    moved.drain(..surplus);
}

fn recall(pid: i32, window: &Element) -> Option<[f64; 4]> {
    let mut moved = crate::lock(&MOVED);
    let at = known(&moved, pid, window)?;
    let place = moved[at].places.pop();
    if moved[at].places.is_empty() {
        moved.remove(at);
    }
    place.map(|place| place.before)
}

// AX uses [left, top, width, height] from the primary screen’s top left. AppKit counts upward.
type Screen = ([f64; 4], [f64; 4]);

fn screens(mtm: MainThreadMarker) -> Vec<Screen> {
    let screens = NSScreen::screens(mtm).to_vec();
    let height = screens.first().map_or(0.0, |first| first.frame().size.height);
    let turned = |rect: NSRect| [rect.origin.x, height - rect.origin.y - rect.size.height, rect.size.width, rect.size.height];
    screens.iter().map(|screen| (turned(screen.frame()), turned(screen.visibleFrame()))).collect()
}

fn screen_of(window: [f64; 4], screens: &[Screen]) -> Option<[f64; 4]> {
    let shared = |from: f64, length: f64, other: f64, other_length: f64| ((from + length).min(other + other_length) - from.max(other)).max(0.0);
    let shown = |screen: &Screen| shared(window[0], window[2], screen.0[0], screen.0[2]) * shared(window[1], window[3], screen.0[1], screen.0[3]);
    let most = screens.iter().max_by(|a, b| shown(a).total_cmp(&shown(b)))?;
    Some(if shown(most) > 0.0 { most.1 } else { screens[0].1 })
}

fn destination(kind: Kind, current: [f64; 4], screens: &[Screen]) -> Option<[f64; 4]> {
    // Sort a copy so screen_of can still fall back to the primary display.
    let mut ordered = screens.to_vec();
    ordered.sort_by(|(a, _), (b, _)| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])));
    let at = ordered.iter().position(|screen| screen.1 == current)?;
    let count = ordered.len();
    let next = match kind {
        Kind::PreviousDisplay => (at + count - 1) % count,
        Kind::NextDisplay => (at + 1) % count,
        _ => return None,
    };
    (ordered[next].1 != current).then_some(ordered[next].1)
}

fn close_frame(a: [f64; 4], b: [f64; 4], tolerance: f64) -> bool {
    a.into_iter().zip(b).all(|(x, y)| (x - y).abs() <= tolerance)
}

impl Layout {
    fn for_action(kind: Kind, now: [f64; 4], free: [f64; 4], last: Option<Move>) -> Self {
        match kind {
            Kind::Left => return Self::Left,
            Kind::Right => return Self::Right,
            Kind::Top => return Self::Top,
            Kind::Bottom => return Self::Bottom,
            Kind::Maximize => return Self::Maximized,
            _ => {}
        }
        // A floating window fitted to a smaller screen can look exactly maximized.
        // An app's minimum width can also make a snapped window wider than half.
        if kind != Kind::Center && let Some(previous) = last && close_frame(now, previous.after, 1.0) {
            return previous.layout;
        }
        let original = match last {
            Some(Move { after, layout: Self::Floating { original, .. }, .. }) if after[2..] == now[2..] => original,
            _ => [now[2], now[3]],
        };
        if kind == Kind::Center {
            return Self::Floating { original, anchor: [0.5; 2] };
        }

        // Recognize existing tiles even when another app placed the window.
        // Allow small gaps and apps that round sizes to character cells.
        for layout in [Self::Maximized, Self::Left, Self::Right, Self::Top, Self::Bottom] {
            if close_frame(now, layout.target(free), 16.0) {
                return layout;
            }
        }

        let anchor = std::array::from_fn(|axis| {
            let travel = free[axis + 2] - now[axis + 2];
            let offset = now[axis] - free[axis];
            if travel <= 0.0 || (offset - travel / 2.0).abs() <= 0.5 {
                0.5
            } else {
                (offset / travel).clamp(0.0, 1.0)
            }
        });
        Self::Floating { original, anchor }
    }

    fn size(self, free: [f64; 4]) -> [f64; 2] {
        let [_, _, width, height] = free;
        let (half_width, half_height) = ((width / 2.0).floor(), (height / 2.0).floor());
        match self {
            Self::Left => [half_width, height],
            Self::Right => [width - half_width, height],
            Self::Top => [width, half_height],
            Self::Bottom => [width, height - half_height],
            Self::Maximized => [width, height],
            Self::Floating { original, .. } => [original[0].min(width), original[1].min(height)],
        }
    }

    fn target(self, free: [f64; 4]) -> [f64; 4] {
        self.frame(free, self.size(free))
    }

    // Re-anchor after resizing, since apps can enforce minimum sizes or increments.
    fn frame(self, free: [f64; 4], given: [f64; 2]) -> [f64; 4] {
        let anchor = match self {
            Self::Right => [1.0, 0.0],
            Self::Bottom => [0.0, 1.0],
            Self::Left | Self::Top | Self::Maximized => [0.0, 0.0],
            Self::Floating { anchor, .. } => anchor,
        };
        let [x, y] = std::array::from_fn(|axis| {
            free[axis] + (anchor[axis] * (free[axis + 2] - given[axis]).max(0.0)).round()
        });
        [x, y, given[0], given[1]]
    }
}

// Give up on an app that hangs, and on what was asked of it while it did. Six seconds are the default for each call.
const PATIENCE: Duration = Duration::from_secs(1);

fn front(pid: i32) -> Option<Element> {
    // SAFETY: creates an element for any process id; one that no app has answers nothing later.
    let app = Element::of(unsafe { AXUIElementCreateApplication(pid) })?;
    ["AXFocusedWindow", "AXMainWindow"].iter().find_map(|window| app.copy(window))
}

fn frame(window: &Element) -> Option<[f64; 4]> {
    let (at, size) = (window.pair("AXPosition", POINT)?, window.pair("AXSize", SIZE)?);
    Some([at[0], at[1], size[0], size[1]])
}

fn resize(window: &Element, now: [f64; 4], [x, y]: [f64; 2], wanted: [f64; 2], moving: bool) -> [f64; 2] {
    // Shrink before positioning so the old frame doesn't extend past the
    // destination. Grow only once the window is on the larger display.
    let smaller = [wanted[0].min(now[2]), wanted[1].min(now[3])];
    if smaller != [now[2], now[3]] {
        window.put("AXSize", SIZE, smaller);
    }
    window.put("AXPosition", POINT, [x, y]);
    if moving {
        // Give AppKit time to update the window's screen before it constrains
        // the new size to the old display's bounds. This runs on the AX worker.
        std::thread::sleep(Duration::from_millis(35));
    }
    window.put("AXSize", SIZE, wanted);
    window.pair("AXSize", SIZE).unwrap_or(wanted)
}

fn apply(kind: Kind, pid: i32, screens: &[Screen]) -> Option<()> {
    let window = front(pid)?;
    match kind {
        // SAFETY: a valid element and the name of the action a button has.
        Kind::Close => drop(unsafe { AXUIElementPerformAction(window.copy("AXCloseButton")?.0, &NSString::from_str("AXPress")) }),
        Kind::Minimize => window.turn("AXMinimized", true),
        Kind::FullScreen => window.turn("AXFullScreen", !window.is("AXFullScreen")),
        Kind::Back => {
            let [left, top, width, height] = recall(pid, &window)?;
            let now = frame(&window).unwrap_or([left, top, width, height]);
            let moving = screen_of(now, screens) != screen_of([left, top, width, height], screens);
            resize(&window, now, [left, top], [width, height], moving);
            window.put("AXPosition", POINT, [left, top]);
        }
        _ => {
            let now = frame(&window)?;
            let current = screen_of(now, screens)?;
            let moving = matches!(kind, Kind::PreviousDisplay | Kind::NextDisplay);
            let free = if moving {
                if window.is("AXFullScreen") {
                    return None;
                }
                destination(kind, current, screens)?
            } else {
                current
            };
            let layout = Layout::for_action(kind, now, current, last_move(pid, &window));
            let wanted = layout.size(free);
            let [x, y, ..] = layout.frame(free, wanted);
            let given = resize(&window, now, [x, y], wanted, moving);
            let target = layout.frame(free, given);
            window.put("AXPosition", POINT, [target[0], target[1]]);
            let after = frame(&window).unwrap_or(target);
            if !moving || screen_of(after, screens) == Some(free) {
                remember(pid, window, Move { before: now, after, layout });
            }
        }
    }
    Some(())
}

pub fn act(at: usize) {
    let (Some(control), Some(mtm)) = (CONTROLS.get(at), MainThreadMarker::new()) else { return };
    if native::UNSEEN.load(Ordering::Relaxed) {
        return;
    }
    if !access::look_for_windows() {
        access::ask_for_windows();
        return ui::with_app(settings::open_privacy);
    }
    let Some(pid) = native::front_pid() else { return };
    if pid != std::process::id() as i32 {
        let _ = worker().send(Task { kind: control.kind, pid, screens: screens(mtm), asked: Instant::now() });
    }
}

struct Task {
    kind: Kind,
    pid: i32,
    screens: Vec<Screen>,
    asked: Instant,
}

impl Task {
    // Some apps take a tenth of a second to move a window. When shortcuts come faster than that, skip a place that
    // the next one replaces no matter what. Centering keeps the size a window has, and closing is meant for one each.
    fn overtaken(&self, next: Option<&Task>) -> bool {
        next.is_some_and(|next| self.pid == next.pid && self.kind as usize <= Kind::Center as usize && next.kind as usize <= Kind::Maximize as usize)
    }
}

// Serialize AX calls to keep window changes and undo history in sync.
fn worker() -> &'static Sender<Task> {
    static WORKER: OnceLock<Sender<Task>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (hand_in, asked) = channel::<Task>();
        // SAFETY: the element that stands for all of them sets the time limit for this process.
        unsafe {
            if let Some(all) = Element::of(AXUIElementCreateSystemWide()) {
                AXUIElementSetMessagingTimeout(all.0, PATIENCE.as_secs_f32());
            }
        }
        std::thread::spawn(move || {
            let mut tasks = std::collections::VecDeque::new();
            while let Some(task) = tasks.pop_front().or_else(|| asked.recv().ok()) {
                tasks.extend(asked.try_iter());
                if task.asked.elapsed() < 2 * PATIENCE && !task.overtaken(tasks.front()) {
                    apply(task.kind, task.pid, &task.screens);
                }
            }
        });
        hand_in
    })
}

pub fn try_out(control: Option<&str>, pid: Option<i32>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // Without an application, visibleFrame includes the menu bar on secondary screens.
    let _app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    let screens = screens(mtm);
    let Some(pid) = pid.or_else(native::front_pid) else { return println!("no app is in front") };
    println!("allowed: {}; app {pid}; screens {screens:?}", access::look_for_windows());
    let Some(now) = front(pid).as_ref().and_then(frame) else { return println!("that app shows no window Vela can reach") };
    println!("window    {now:?}");
    match control.map(|id| CONTROLS.iter().find(|control| control.id == id)) {
        Some(Some(control)) => {
            apply(control.kind, pid, &screens);
            std::thread::sleep(Duration::from_millis(400));
            println!("{:<9} {:?}", control.id, front(pid).as_ref().and_then(frame));
        }
        Some(None) => println!("controls: {}", CONTROLS.map(|control| control.id).join(", ")),
        None => {
            let Some(free) = screen_of(now, &screens) else { return };
            for control in CONTROLS.iter().filter(|control| control.kind as usize <= Kind::Center as usize) {
                let [x, y, w, h] = Layout::for_action(control.kind, now, free, None).target(free);
                println!("{:<9} {:?} {:?}", control.id, [x, y], [w, h]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREENS: [Screen; 2] = [([0.0, 0.0, 1440.0, 900.0], [0.0, 25.0, 1440.0, 805.0]), ([1440.0, -180.0, 1920.0, 1080.0], [1440.0, -155.0, 1920.0, 1055.0])];

    fn placed(kind: Kind, window: [f64; 4]) -> [f64; 4] {
        let free = screen_of(window, &SCREENS).unwrap();
        Layout::for_action(kind, window, free, None).target(free)
    }

    #[test]
    fn placing() {
        let window = [200.0, 100.0, 800.0, 600.0];
        assert_eq!(placed(Kind::Left, window), [0.0, 25.0, 720.0, 805.0]);
        assert_eq!(placed(Kind::Right, window), [720.0, 25.0, 720.0, 805.0]);
        assert_eq!(placed(Kind::Top, window), [0.0, 25.0, 1440.0, 402.0]);
        assert_eq!(placed(Kind::Bottom, window), [0.0, 427.0, 1440.0, 403.0]);
        assert_eq!(placed(Kind::Maximize, window), [0.0, 25.0, 1440.0, 805.0]);
        assert_eq!(placed(Kind::Center, window), [320.0, 128.0, 800.0, 600.0]);
        assert_eq!(placed(Kind::Center, [0.0, 0.0, 2000.0, 600.0]), [0.0, 128.0, 1440.0, 600.0]);
    }

    #[test]
    fn mashed_shortcuts_skip_places_a_window_would_only_pass_through() {
        let task = |kind, pid| Task { kind, pid, screens: vec![], asked: Instant::now() };
        assert!(task(Kind::Left, 1).overtaken(Some(&task(Kind::Right, 1))));
        assert!(task(Kind::Center, 1).overtaken(Some(&task(Kind::Maximize, 1))));
        assert!(!task(Kind::Left, 1).overtaken(None) && !task(Kind::Left, 1).overtaken(Some(&task(Kind::Center, 1))));
        assert!(!task(Kind::Left, 1).overtaken(Some(&task(Kind::Right, 2))));
        for kind in [Kind::Back, Kind::FullScreen, Kind::Minimize, Kind::Close, Kind::PreviousDisplay, Kind::NextDisplay] {
            assert!(!task(kind, 1).overtaken(Some(&task(Kind::Left, 1))) && !task(Kind::Left, 1).overtaken(Some(&task(kind, 1))));
        }
    }

    #[test]
    fn stubborn_windows() {
        let free = SCREENS[0].1;
        assert_eq!(Layout::Right.frame(free, [900.0, 805.0]), [540.0, 25.0, 900.0, 805.0]);
        assert_eq!(Layout::Left.frame(free, [900.0, 805.0]), [0.0, 25.0, 900.0, 805.0]);
        assert_eq!(Layout::Bottom.frame(free, [1440.0, 500.0]), [0.0, 330.0, 1440.0, 500.0]);
        assert_eq!(Layout::Right.frame(free, [1600.0, 805.0]), [0.0, 25.0, 1600.0, 805.0]);
    }

    #[test]
    fn screens_apart() {
        assert_eq!(placed(Kind::Left, [1300.0, 100.0, 800.0, 600.0]), [1440.0, -155.0, 960.0, 1055.0]);
        assert_eq!(placed(Kind::Right, [1300.0, 100.0, 800.0, 600.0]), [2400.0, -155.0, 960.0, 1055.0]);
        assert_eq!(screen_of([-5000.0, 0.0, 100.0, 100.0], &SCREENS), Some(SCREENS[0].1));
        assert_eq!(screen_of([0.0, 0.0, 100.0, 100.0], &[]), None);
    }

    #[test]
    fn display_order_and_wraparound() {
        let [primary, right] = SCREENS;
        let above = ([0.0, -900.0, 1440.0, 900.0], [0.0, -875.0, 1440.0, 875.0]);
        let screens = [primary, right, above];
        assert_eq!(destination(Kind::NextDisplay, primary.1, &screens), Some(right.1));
        assert_eq!(destination(Kind::PreviousDisplay, primary.1, &screens), Some(above.1));
        assert_eq!(destination(Kind::NextDisplay, right.1, &screens), Some(above.1));
        assert_eq!(destination(Kind::PreviousDisplay, above.1, &screens), Some(right.1));
        assert_eq!(destination(Kind::NextDisplay, primary.1, &[primary]), None);
        assert_eq!(destination(Kind::PreviousDisplay, primary.1, &[]), None);
    }

    #[test]
    fn recognize_tiles_without_history_in_both_directions() {
        let [(_, small), (_, large)] = SCREENS;
        for kind in [Kind::Left, Kind::Right, Kind::Top, Kind::Bottom, Kind::Maximize] {
            let on_small = placed(kind, small);
            let on_large = placed(kind, large);
            assert_eq!(Layout::for_action(Kind::NextDisplay, on_small, small, None).target(large), on_large);
            assert_eq!(Layout::for_action(Kind::PreviousDisplay, on_large, large, None).target(small), on_small);
        }
    }

    #[test]
    fn right_half_on_stacked_displays() {
        let laptop = [0.0, 45.0, 1512.0, 866.0];
        let external = [-516.0, -1410.0, 2560.0, 1410.0];
        for now in [[756.0, 45.0, 756.0, 866.0], [760.0, 53.0, 744.0, 850.0]] {
            let layout = Layout::for_action(Kind::NextDisplay, now, laptop, None);
            assert_eq!(layout.target(external), [764.0, -1410.0, 1280.0, 1410.0]);
        }
    }

    #[test]
    fn remembered_snap_survives_minimum_width_until_manually_changed() {
        let [(_, small), (_, large)] = SCREENS;
        let layout = Layout::Right;
        let after = layout.frame(small, [900.0, 805.0]);
        let last = Some(Move { before: large, after, layout });
        assert_eq!(Layout::for_action(Kind::NextDisplay, after, small, last).target(large), [2400.0, -155.0, 960.0, 1055.0]);
        let resized = [540.0, 25.0, 900.0, 650.0];
        assert_eq!(Layout::for_action(Kind::NextDisplay, resized, small, last).target(large), [2460.0, -155.0, 900.0, 650.0]);
        let other_side = placed(Kind::Left, small);
        assert_eq!(Layout::for_action(Kind::PreviousDisplay, other_side, small, last), Layout::Left);
    }

    #[test]
    fn floating_windows_keep_their_anchor_and_center() {
        let [(_, small), (_, large)] = SCREENS;
        let centered = [320.0, 125.0, 800.0, 605.0];
        let layout = Layout::for_action(Kind::NextDisplay, centered, small, None);
        assert_eq!(layout.target(large), [2000.0, 70.0, 800.0, 605.0]);
        let bottom_right = [640.0, 230.0, 800.0, 600.0];
        let layout = Layout::for_action(Kind::NextDisplay, bottom_right, small, None);
        assert_eq!(layout.frame(large, [900.0, 600.0]), [2460.0, 300.0, 900.0, 600.0]);
        let centered = Layout::for_action(Kind::Center, bottom_right, small, None);
        assert_eq!(centered.target(large), [2000.0, 73.0, 800.0, 600.0]);
    }

    fn test_window(pid: i32) -> Element {
        // SAFETY: creates an element for any process id.
        Element::of(unsafe { AXUIElementCreateApplication(pid) }).unwrap()
    }

    #[test]
    fn fitted_window_is_not_maximized_and_survives_undo() {
        let pid = -10;
        let window = || test_window(pid);
        let [(_, small), (_, large)] = SCREENS;
        let before = [1470.0, -140.0, 1800.0, 1000.0];
        let layout = Layout::for_action(Kind::PreviousDisplay, before, large, None);
        let after = layout.target(small);
        assert_eq!(after, small);
        remember(pid, window(), Move { before, after, layout });
        let back = || Layout::for_action(Kind::NextDisplay, small, small, last_move(pid, &window()));
        assert_eq!(back().target(large), before);
        let medium = back().target([0.0, 0.0, 1600.0, 1200.0]);
        assert_eq!(medium[2..], [1600.0, 1000.0]);
        remember(pid, window(), Move { before: small, after: medium, layout: back() });
        assert_eq!(recall(pid, &window()), Some(small));
        assert_eq!(back().target(large), before);
        // An explicit maximize overrides the fit even though its frame is identical.
        remember(pid, window(), Move { before: small, after: small, layout: Layout::Maximized });
        assert_eq!(back().target(large), large);
        assert_eq!(recall(pid, &window()), Some(before));
    }

    #[test]
    fn display_size_respects_resizing_and_other_windows() {
        let pid = -11;
        let [(_, small), (_, large)] = SCREENS;
        let before = [1440.0, 0.0, 1750.0, 700.0];
        let after = [0.0, 80.0, 1438.0, 700.0];
        let layout = Layout::for_action(Kind::PreviousDisplay, before, large, None);
        remember(pid, test_window(pid), Move { before, after, layout });
        let next = |id, frame| Layout::for_action(Kind::NextDisplay, frame, small, last_move(pid, &test_window(id))).size(large);
        assert_eq!(next(pid, after), [1750.0, 700.0]);
        assert_eq!(next(-12, after), [1438.0, 700.0]);
        assert_eq!(next(pid, [0.0, 50.0, 1438.0, 700.0]), [1750.0, 700.0]);
        assert_eq!(next(pid, [0.0, 50.0, 1000.0, 700.0]), [1000.0, 700.0]);
        recall(pid, &test_window(pid));
    }

    #[test]
    fn going_back() {
        let window = test_window;
        let remember = |pid, window, before| remember(pid, window, Move { before, after: SCREENS[0].1, layout: Layout::Maximized });
        let (first, second) = ([10.0, 20.0, 800.0, 600.0], [0.0, 25.0, 720.0, 805.0]);
        assert_eq!(recall(-7, &window(-7)), None);
        remember(-7, window(-7), first);
        remember(-7, window(-7), second);
        remember(-7, window(-7), second);
        remember(-8, window(-8), [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(recall(-7, &window(-7)), Some(second));
        assert_eq!(recall(-7, &window(-7)), Some(first));
        assert_eq!(recall(-7, &window(-7)), None);
        assert_eq!(recall(-8, &window(-8)), Some([1.0, 2.0, 3.0, 4.0]));
        for step in 0..PLACES_KEPT + 5 {
            remember(-9, window(-9), [step as f64, 0.0, 100.0, 100.0]);
        }
        for step in (5..PLACES_KEPT + 5).rev() {
            assert_eq!(recall(-9, &window(-9)), Some([step as f64, 0.0, 100.0, 100.0]));
        }
        assert_eq!(recall(-9, &window(-9)), None);
    }

    #[test]
    fn controls() {
        let commands = crate::index::COMMANDS.iter().filter_map(|command| match command.action {
            crate::index::Action::Window(at) => Some(at),
            _ => None,
        });
        assert!(commands.eq(0..CONTROLS.len()));
        for (at, control) in CONTROLS.iter().enumerate() {
            assert!(control.hotkey.is_empty() || crate::hotkey::parse(control.hotkey).is_some(), "{}", control.id);
            for other in &CONTROLS[..at] {
                assert!(other.id != control.id && other.key != control.key && (control.hotkey.is_empty() || other.hotkey != control.hotkey), "{}", control.id);
            }
        }
    }
}
