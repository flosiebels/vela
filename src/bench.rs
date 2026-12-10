//! `vela --bench [gap in ms]`: measures the speed goals on this machine. The
//! window flickers on screen while it runs, unless VELA_UNSEEN is set.
//!
//! Keys and hotkey presses are paced with an idle gap (16 ms unless given),
//! because a CPU woken from idle is several times slower than one kept busy
//! by a tight loop, and real input always arrives after an idle gap.

use crate::index::{Entry, Index, Kind};
use crate::ui;
use gpui::AsyncApp;
use objc2_app_kit::NSEventModifierFlags;
use std::time::{Duration, Instant};

const QUERIES: &[&str] = &["safari", "term", "vsc", "chrome", "xcode", "einst", "calc", "sleep", "notion", "zzzz", "12*(3+4)"];

fn report(name: &str, goal: Duration, mut times: Vec<Duration>) {
    times.sort_unstable();
    let pick = |q: f64| times[((times.len() - 1) as f64 * q) as usize];
    let verdict = if pick(0.99) < goal { "PASS" } else { "FAIL" };
    println!("{name:<34} p50 {:>10.1?}  p99 {:>10.1?}  max {:>10.1?}  goal p99 < {goal:?}  {verdict}", pick(0.5), pick(0.99), pick(1.0));
}

/// Every prefix of every query: what typing them key by key searches for.
fn keystrokes() -> impl Iterator<Item = &'static str> {
    QUERIES.iter().flat_map(|q| (1..=q.len()).map(move |n| &q[..n]))
}

fn search(index: &Index, rounds: usize) -> Vec<Duration> {
    let mut hits = Vec::new();
    let mut times = Vec::new();
    for _ in 0..rounds {
        for query in keystrokes() {
            let t = Instant::now();
            index.search(std::hint::black_box(query), &mut hits);
            times.push(t.elapsed());
        }
    }
    times
}

/// A key event for each character that the current keyboard layout can type with one key,
/// alone or with Shift: GPUI works out what a key types from its code, as the system does.
struct Keyboard(Vec<(String, u16, bool)>);

impl Keyboard {
    fn new() -> Keyboard {
        Keyboard((0..51).flat_map(|code| [false, true].map(|shift| (crate::hotkey::typed(code, shift), code, shift))).collect())
    }

    /// Presses the key that types `character`. False if no single key does.
    fn press(&self, character: char) -> bool {
        let text = character.to_string();
        let named = [('↑', 126, "\u{f700}"), ('↓', 125, "\u{f701}"), ('←', 123, "\u{f702}"), ('→', 124, "\u{f703}"), ('⌫', 51, "\u{7f}"), ('↵', 36, "\r")];
        if let Some((_, code, characters)) = named.iter().find(|key| key.0 == character) {
            ui::press(characters, *code, NSEventModifierFlags::empty());
            return true;
        }
        let (code, flags) = match character {
            ' ' => (49, NSEventModifierFlags::empty()),
            _ => match self.0.iter().find(|key| key.0 == text) {
                Some((_, code, shift)) => (*code, if *shift { NSEventModifierFlags::Shift } else { NSEventModifierFlags::empty() }),
                None => return false,
            },
        };
        ui::press(&text, code, flags);
        true
    }

    /// Presses Command and the key that types `character`.
    fn command(&self, character: char) {
        if let Some((text, code, _)) = self.0.iter().find(|key| !key.2 && key.0 == character.to_string()) {
            ui::press(text, *code, NSEventModifierFlags::Command);
        }
    }
}

pub async fn run(cx: &mut AsyncApp, start: Instant, gap: Option<u64>) {
    // With VELA_UNSEEN set the window stays where no screen is and never takes the keyboard:
    // nothing flickers, but taking the keyboard, which costs the most, is not measured.
    let unseen = std::env::var_os("VELA_UNSEEN").is_some();
    crate::native::UNSEEN.store(unseen, std::sync::atomic::Ordering::Relaxed);
    println!("{:<34} {:.1?}", "start -> window built, index loaded", start.elapsed());
    let t = Instant::now();
    ui::warm();
    println!("{:<34} {:.1?}", "warm-up after that", t.elapsed());

    let real = Index::load();
    report(&format!("search, {} real entries", real.entries.len()), Duration::from_micros(100), search(&real, 500));

    let words = ["Studio", "Pro", "Note", "Mail", "Code", "Player", "Chat", "Sync", "Draw", "Desk", "Cloud", "Term", "Zen", "Flow"];
    let name = |i: usize| format!("{} {} {}", words[i % 14], words[i / 14 % 14], i / 196);
    let synthetic = Index::with((0..10_000).map(|i| Entry::new(name(i), &[], Kind::App(String::new()))).collect());
    report("search, 10000 synthetic entries", Duration::from_millis(1), search(&synthetic, 20));

    let gap = Duration::from_millis(gap.unwrap_or(16));
    let rounds = (8000 / gap.as_millis().max(1) as usize / keystrokes().count()).clamp(2, 9);
    let (keyboard, wait) = (Keyboard::new(), cx.background_executor().clone());

    // Typed for real: key-down events sent to the window, as the system does.
    ui::show();
    let (mut first, mut frames, mut mistyped) = (Vec::new(), Vec::new(), 0);
    for round in 0..rounds {
        for query in QUERIES {
            for key in query.chars() {
                wait.timer(gap).await;
                let t = Instant::now();
                keyboard.press(key);
                ui::flush();
                if round == 0 { &mut first } else { &mut frames }.push(t.elapsed());
            }
            mistyped += (ui::clear() != *query) as u32;
            ui::flush();
        }
    }
    report("keystroke -> frame, first time", Duration::from_millis(2), first);
    report("keystroke -> frame", Duration::from_millis(2), frames);
    if mistyped > 0 {
        println!("  warning: {mistyped} queries did not arrive as typed");
    }

    let (mut visible, mut ready) = (Vec::new(), Vec::new());
    for _ in 0..50 {
        ui::hide();
        ui::flush();
        wait.timer(gap).await;
        let t = Instant::now();
        ui::present();
        visible.push(t.elapsed());
        ui::focus();
        ui::flush();
        ready.push(t.elapsed());
    }
    report("hotkey -> window on screen", Duration::from_millis(5), visible);
    if !unseen {
        report("hotkey -> ready for typing", Duration::from_millis(5), ready);
    }
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCreateImage(bounds: objc2_foundation::NSRect, option: u32, window: u32, image: u32) -> *mut std::ffi::c_void;
    fn CGWindowListCreateImageFromArray(bounds: objc2_foundation::NSRect, windows: *const std::ffi::c_void, image: u32) -> *mut std::ffi::c_void;
    fn CFArrayCreate(allocator: *const std::ffi::c_void, values: *const *const std::ffi::c_void, count: isize, callbacks: *const std::ffi::c_void) -> *const std::ffi::c_void;
    fn CGImageDestinationCreateWithURL(url: &objc2_foundation::NSURL, kind: &objc2_foundation::NSString, count: usize, options: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CGImageDestinationAddImage(destination: *mut std::ffi::c_void, image: *mut std::ffi::c_void, properties: *const std::ffi::c_void);
    fn CGImageDestinationFinalize(destination: *mut std::ffi::c_void) -> bool;
}

/// `vela --shot file.png [query | settings] [language] [theme] [backdrop.jpg]`: saves a picture
/// of the launcher with `query` typed (`↑ ↓ ← → ⌫ ↵` press those keys, `…` waits a second, `⌘a` Command-A; after
/// `clipboard:` it is typed into the clipboard history), or of the settings window.
pub async fn shot(cx: &mut AsyncApp, arguments: &[String]) {
    use objc2::{class, msg_send, runtime::AnyObject};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
    let (Some(path), subject) = (arguments.first(), arguments.get(1).map_or("", String::as_str)) else { return };
    let wait = cx.background_executor().clone();
    // Both windows are shown where no screen is, and neither takes the keyboard. With VELA_SEEN
    // set they appear on screen instead: only there does the system render glass exactly.
    let seen = std::env::var_os("VELA_SEEN").is_some();
    crate::native::UNSEEN.store(!seen, std::sync::atomic::Ordering::Relaxed);
    let window = if let Some(clicks) = subject.strip_prefix("settings") {
        let _ = cx.update(crate::settings::open);
        wait.timer(Duration::from_millis(300)).await;
        let window = crate::settings::window();
        // "settings@380,277@k101,1835008@s200" clicks that point, counted from the window's top left
        // corner, then presses the key with code 101 while holding the modifiers with those flags,
        // then scrolls the page 200 points down.
        for step in clicks.split('@').skip(1) {
            let mut numbers = step.trim_start_matches(['k', 's']).split(',').filter_map(|n| n.parse::<f64>().ok());
            let (a, b) = (numbers.next().unwrap_or(0.0), numbers.next().unwrap_or(0.0));
            match step.chars().next() {
                Some('k') => key(window, a as u16, b as usize),
                Some('s') => _ = cx.update(|cx| crate::settings::scroll(cx, a as f32)),
                _ => click(window, a, b),
            }
            wait.timer(Duration::from_millis(100)).await;
            crate::settings::flush(); // what a click hits is what was last drawn
        }
        window
    } else {
        // "clipboard:text" types into the clipboard history instead of the search.
        let clipboard = subject.strip_prefix("clipboard:");
        if clipboard.is_some() {
            ui::show_clipboard();
        }
        ui::present();
        let (keyboard, mut keys) = (Keyboard::new(), clipboard.unwrap_or(subject).chars());
        while let Some(key) = keys.next() {
            match key {
                '⌘' => keyboard.command(keys.next().unwrap_or_default()),
                '…' => {
                    // A pause, long enough for Spotlight to answer.
                    ui::flush();
                    wait.timer(Duration::from_millis(900)).await;
                }
                key if keyboard.press(key) => {}
                key => eprintln!("no key types {key:?}"),
            }
        }
        ui::flush();
        ui::window()
    };
    wait.timer(Duration::from_millis(700)).await;
    ui::flush(); // app icons arrive during the first second
    // SAFETY: plain framework calls; the process exits right after, so nothing is released.
    unsafe {
        // The window alone, or with a picture as fifth argument, the window in front of that
        // picture, which shows how translucent it is.
        let null = NSRect::new(NSPoint::new(f64::INFINITY, f64::INFINITY), NSSize::new(0.0, 0.0)); // "all of it"
        let image;
        if let Some(picture) = arguments.get(4) {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let shown: *mut AnyObject = msg_send![app, windowWithWindowNumber: window];
            let (frame, level): (NSRect, isize) = (msg_send![shown, frame], msg_send![shown, level]);
            let margin = 48.0;
            let around = NSRect::new(NSPoint::new(frame.origin.x - margin, frame.origin.y - margin), NSSize::new(frame.size.width + 2.0 * margin, frame.size.height + 2.0 * margin));
            let backdrop: *mut AnyObject = msg_send![class!(NSWindow), alloc];
            let backdrop: *mut AnyObject = msg_send![backdrop, initWithContentRect: around, styleMask: 0usize, backing: 2usize, defer: false];
            let image_file: *mut AnyObject = msg_send![class!(NSImage), alloc];
            let image_file: *mut AnyObject = msg_send![image_file, initWithContentsOfFile: &*NSString::from_str(picture)];
            let view: *mut AnyObject = msg_send![class!(NSImageView), imageViewWithImage: image_file];
            let _: () = msg_send![view, setImageScaling: 1usize]; // fill, whatever the proportions
            let _: () = msg_send![backdrop, setContentView: view];
            let _: () = msg_send![backdrop, setLevel: level];
            let _: () = msg_send![backdrop, orderWindow: -1isize, relativeTo: window];
            wait.timer(Duration::from_millis(500)).await;
            // Just these two windows, put together the way the screen would show them.
            let number: isize = msg_send![backdrop, windowNumber];
            let both = [window as usize as *const std::ffi::c_void, number as usize as *const std::ffi::c_void];
            image = CGWindowListCreateImageFromArray(null, CFArrayCreate(std::ptr::null(), both.as_ptr(), 2, std::ptr::null()), 1 << 3);
        } else {
            image = CGWindowListCreateImage(null, 1 << 3, window as u32, 1 << 3);
        }
        if image.is_null() || !save(image, path) {
            eprintln!("could not capture the window");
        }
    }
}

/// Screenshot hook: a click at (`x`, `y`) from the top left corner of the window numbered `window`.
fn click(window: isize, x: f64, y: f64) {
    use objc2::{MainThreadMarker, msg_send};
    use objc2_app_kit::{NSApplication, NSEvent, NSEventType};
    let Some(window) = MainThreadMarker::new().and_then(|mtm| NSApplication::sharedApplication(mtm).windowWithWindowNumber(window)) else { return };
    let at = objc2_foundation::NSPoint::new(x, window.frame().size.height - y);
    for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
        // SAFETY: NSEvent's constructor for mouse events, with the argument types of its declaration.
        let event: Option<objc2::rc::Retained<NSEvent>> = unsafe {
            msg_send![objc2::class!(NSEvent), mouseEventWithType: kind, location: at, modifierFlags: 0usize, timestamp: 0.0f64, windowNumber: window.windowNumber(),
                context: std::ptr::null::<objc2::runtime::AnyObject>(), eventNumber: 0isize, clickCount: 1isize, pressure: 1.0f32]
        };
        if let Some(event) = event {
            window.sendEvent(&event);
        }
    }
}

/// Screenshot hook: a key press for the window numbered `window`, put in the application's
/// event queue so that it arrives the way a real one does.
fn key(window: isize, code: u16, flags: usize) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSEvent, NSEventType};
    let Some(mtm) = MainThreadMarker::new() else { return };
    let none = objc2_foundation::ns_string!("");
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, objc2_foundation::NSPoint::ZERO, NSEventModifierFlags(flags), 0.0, window, None, none, none, false, code,
    );
    if let Some(event) = event {
        NSApplication::sharedApplication(mtm).postEvent_atStart(&event, true);
    }
}

/// `vela --icon file.png`: saves the app icon, 1024 pixels wide, for `bundle.sh`.
pub fn icon(path: &str) {
    picture(crate::art::icon(512.0), path);
}

/// `vela --backdrop file.png width height x y`: saves what is behind the icons in the window of
/// Vela.dmg, at two pixels per point, for `dmg.sh`, which says how large it is and where its arrow is.
pub fn backdrop(arguments: &[String]) {
    let numbers: Vec<f64> = arguments.iter().skip(1).filter_map(|number| number.parse().ok()).collect();
    match (arguments.first(), &numbers[..]) {
        (Some(path), &[width, height, x, y]) => picture(crate::art::backdrop(width, height, x, y), path),
        _ => eprintln!("vela --backdrop file.png width height x y"),
    }
}

fn picture(image: Option<crate::art::Image>, path: &str) {
    match image {
        // SAFETY: `image` is a CGImage that lives until the end of this function.
        Some(image) if unsafe { save(objc2_core_foundation::CFRetained::as_ptr(&image).as_ptr().cast(), path) } => {}
        _ => eprintln!("could not draw {path}"),
    }
}

/// Writes a CGImage to a PNG file.
unsafe fn save(image: *mut std::ffi::c_void, path: &str) -> bool {
    use objc2_foundation::{NSString, NSURL};
    // SAFETY: plain ImageIO calls on a valid image; the process exits right after, so nothing is released.
    unsafe {
        let file = CGImageDestinationCreateWithURL(&NSURL::fileURLWithPath(&NSString::from_str(path)), &NSString::from_str("public.png"), 1, std::ptr::null());
        if file.is_null() {
            return false;
        }
        CGImageDestinationAddImage(file, image, std::ptr::null());
        CGImageDestinationFinalize(file)
    }
}
