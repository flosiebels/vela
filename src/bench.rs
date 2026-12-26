//! --bench [gap_ms] simulates typing after idle gaps. VELA_UNSEEN skips focus timing.

use crate::index::{Entry, Index, Kind, Setting};
use crate::{clipboard, ui};
use gpui::AsyncApp;
use objc2::{MainThreadMarker, class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSApplication, NSEvent, NSEventModifierFlags, NSEventType};
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSURL};
use std::ffi::c_void;
use std::time::{Duration, Instant};

const QUERIES: &[&str] = &["safari", "term", "vsc", "chrome", "xcode", "einst", "calc", "sleep", "notion", "zzzz", "12*(3+4)"];

fn report(name: &str, goal: Duration, mut times: Vec<Duration>) {
    times.sort_unstable();
    let pick = |q: f64| times[((times.len() - 1) as f64 * q) as usize];
    let verdict = if pick(0.99) < goal { "PASS" } else { "FAIL" };
    println!("{name:<34} p50 {:>10.1?}  p99 {:>10.1?}  max {:>10.1?}  goal p99 < {goal:?}  {verdict}", pick(0.5), pick(0.99), pick(1.0));
}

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

fn clipboard_search() -> Vec<Duration> {
    // Measure filtering separately from capture, with no system clipboard access.
    let prefix = "Sample · Text 123 ".repeat(100);
    let clips: Vec<_> = (0..200).map(|i| clipboard::Clip::new(format!("{prefix} project {i}"), i)).collect();
    let (mut results, mut times) = (Vec::new(), Vec::new());
    for _ in 0..250 {
        for query in ["", "Sample", "project 18", "absent"] {
            let t = Instant::now();
            clipboard::search(&clips, std::hint::black_box(query), &mut results);
            times.push(t.elapsed());
            std::hint::black_box(&results);
        }
    }
    times
}

pub struct Keyboard(Vec<(String, u16, bool)>);

impl Keyboard {
    pub fn new() -> Keyboard {
        Keyboard((0..51).flat_map(|code| [false, true].map(|shift| (crate::hotkey::typed(code, shift), code, shift))).collect())
    }

    fn key(&self, character: char) -> Option<(String, u16, NSEventModifierFlags)> {
        let text = character.to_string();
        let named = [('↑', 126, "\u{f700}"), ('↓', 125, "\u{f701}"), ('←', 123, "\u{f702}"), ('→', 124, "\u{f703}"), ('⌫', 51, "\u{7f}"), ('↵', 36, "\r"), (' ', 49, " ")];
        if let Some((_, code, characters)) = named.iter().find(|key| key.0 == character) {
            return Some((characters.to_string(), *code, NSEventModifierFlags::empty()));
        }
        let (_, code, shift) = self.0.iter().find(|key| key.0 == text)?;
        Some((text, *code, if *shift { NSEventModifierFlags::Shift } else { NSEventModifierFlags::empty() }))
    }

    fn press(&self, character: char) -> bool {
        self.key(character).map(|(text, code, flags)| ui::press(&text, code, flags)).is_some()
    }

    pub fn event(&self, character: char, window: isize) -> Option<Retained<NSEvent>> {
        self.key(character).and_then(|(text, code, flags)| ui::key_event(&text, code, flags, window))
    }

    fn command(&self, character: char, shift: bool) {
        let mut flags = NSEventModifierFlags::Command;
        if shift {
            flags |= NSEventModifierFlags::Shift;
        }
        if character == '⌫' {
            ui::press("\u{7f}", 51, flags);
        } else if let Some((text, code, _)) = self.0.iter().find(|key| !key.2 && key.0 == character.to_string()) {
            ui::press(text, *code, flags);
        }
    }
}

pub async fn run(cx: &mut AsyncApp, start: Instant, gap: Option<u64>) {
    let unseen = std::env::var_os("VELA_UNSEEN").is_some();
    crate::native::UNSEEN.store(unseen, std::sync::atomic::Ordering::Relaxed);
    println!("{:<34} {:.1?}", "start -> window built, index loaded", start.elapsed());
    let t = Instant::now();
    ui::warm();
    println!("{:<34} {:.1?}", "warm-up after that", t.elapsed());

    let t = Instant::now();
    let mut real = Index::load();
    println!("{:<34} {:.1?}", "rebuild app and command index", t.elapsed());
    report(&format!("search, {} real entries", real.entries.len()), Duration::from_micros(100), search(&real, 500));
    // Rebuild command entries with the current preferences, without changing settings.
    let times = (0..100).map(|_| {
        let t = Instant::now();
        real.reconfigure(Setting::Commands);
        t.elapsed()
    }).collect();
    report("refresh command index", Duration::from_millis(2), times);

    let words = ["Studio", "Pro", "Note", "Mail", "Code", "Player", "Chat", "Sync", "Draw", "Desk", "Cloud", "Term", "Zen", "Flow"];
    let name = |i: usize| format!("{} {} {}", words[i % 14], words[i / 14 % 14], i / 196);
    let synthetic = Index::with((0..10_000).map(|i| Entry::new(name(i), &[], Kind::App(String::new()))).collect());
    report("search, 10000 synthetic entries", Duration::from_millis(1), search(&synthetic, 20));
    report("search, 200 synthetic clips", Duration::from_micros(500), clipboard_search());

    let gap = Duration::from_millis(gap.unwrap_or(16));
    let rounds = (8000 / gap.as_millis().max(1) as usize / keystrokes().count()).clamp(2, 9);
    let (keyboard, wait) = (Keyboard::new(), cx.background_executor().clone());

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
    fn CGWindowListCreateImage(bounds: NSRect, option: u32, window: u32, image: u32) -> *mut CGImage;
    fn CGWindowListCreateImageFromArray(bounds: NSRect, windows: *const c_void, image: u32) -> *mut CGImage;
    fn CFArrayCreate(allocator: *const c_void, values: *const *const c_void, count: isize, callbacks: *const c_void) -> *const c_void;
    fn CGImageDestinationCreateWithURL(url: &NSURL, kind: &NSString, count: usize, options: *const c_void) -> *mut c_void;
    fn CGImageDestinationAddImage(destination: *mut c_void, image: *mut c_void, properties: *const c_void);
    fn CGImageDestinationFinalize(destination: *mut c_void) -> bool;
}

/// --shot file.png [query|settings] [language] [theme] [backdrop.jpg]. VELA_SEEN shows the window.
pub async fn shot(cx: &mut AsyncApp, arguments: &[String]) {
    let (Some(path), subject) = (arguments.first(), arguments.get(1).map_or("", String::as_str)) else { return };
    let wait = cx.background_executor().clone();
    let seen = std::env::var_os("VELA_SEEN").is_some();
    crate::native::UNSEEN.store(!seen, std::sync::atomic::Ordering::Relaxed);
    let window = if let Some(clicks) = subject.strip_prefix("settings") {
        let _ = cx.update(crate::settings::open);
        wait.timer(Duration::from_millis(300)).await;
        let window = crate::settings::window();
        // settings@380,277@k101,1835008@s200 clicks, sends a key with modifiers, then scrolls.
        for step in clicks.split('@').skip(1) {
            let mut numbers = step.trim_start_matches(['k', 's']).split(',').filter_map(|n| n.parse::<f64>().ok());
            let (a, b) = (numbers.next().unwrap_or(0.0), numbers.next().unwrap_or(0.0));
            match step.chars().next() {
                Some('k') => key(window, a as u16, b as usize),
                Some('s') => _ = cx.update(|cx| crate::settings::scroll(cx, a as f32)),
                _ => click(window, a, b),
            }
            wait.timer(Duration::from_millis(100)).await;
            crate::settings::flush();
        }
        window
    } else {
        // Prefix queries with clipboard: to search history. … waits and ⌘ modifies the next key.
        let clipboard = subject.strip_prefix("clipboard:");
        if clipboard.is_some() {
            ui::show_clipboard();
        }
        ui::present();
        let (keyboard, mut keys) = (Keyboard::new(), clipboard.unwrap_or(subject).chars());
        while let Some(key) = keys.next() {
            match key {
                '⌘' => {
                    let key = keys.next().unwrap_or_default();
                    keyboard.command(if key == '⇧' { keys.next().unwrap_or_default() } else { key }, key == '⇧');
                }
                '…' => {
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
    ui::flush();
    if window <= 0 || MainThreadMarker::new().and_then(|mtm| NSApplication::sharedApplication(mtm).windowWithWindowNumber(window)).is_none() {
        return eprintln!("preview window unavailable");
    }
    // SAFETY: plain framework calls; the process exits right after, so nothing is released.
    unsafe {
        let null = NSRect::new(NSPoint::new(f64::INFINITY, f64::INFINITY), NSSize::new(0.0, 0.0));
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
            let _: () = msg_send![view, setImageScaling: 1usize];
            let _: () = msg_send![backdrop, setContentView: view];
            let _: () = msg_send![backdrop, setLevel: level];
            let _: () = msg_send![backdrop, orderWindow: -1isize, relativeTo: window];
            wait.timer(Duration::from_millis(500)).await;
            let number: isize = msg_send![backdrop, windowNumber];
            let both = [window as usize as *const c_void, number as usize as *const c_void];
            image = CGWindowListCreateImageFromArray(null, CFArrayCreate(std::ptr::null(), both.as_ptr(), 2, std::ptr::null()), 1 << 3);
        } else {
            image = CGWindowListCreateImage(null, 1 << 3, window as u32, 1 << 3);
        }
        picture(image.as_ref().and_then(crate::art::preview), path);
    }
}

fn click(window: isize, x: f64, y: f64) {
    let Some(window) = MainThreadMarker::new().and_then(|mtm| NSApplication::sharedApplication(mtm).windowWithWindowNumber(window)) else { return };
    let at = NSPoint::new(x, window.frame().size.height - y);
    for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
        // SAFETY: NSEvent's constructor for mouse events, with the argument types of its declaration.
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![class!(NSEvent), mouseEventWithType: kind, location: at, modifierFlags: 0usize, timestamp: 0.0f64, windowNumber: window.windowNumber(),
                context: std::ptr::null::<AnyObject>(), eventNumber: 0isize, clickCount: 1isize, pressure: 1.0f32]
        };
        if let Some(event) = event {
            window.sendEvent(&event);
        }
    }
}

fn key(window: isize, code: u16, flags: usize) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let none = objc2_foundation::ns_string!("");
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags(flags), 0.0, window, None, none, none, false, code,
    );
    if let Some(event) = event {
        NSApplication::sharedApplication(mtm).postEvent_atStart(&event, true);
    }
}

pub fn icon(path: &str) {
    picture(crate::art::icon(512.0), path);
}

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
        _ => eprintln!("could not save image"),
    }
}

unsafe fn save(image: *mut c_void, path: &str) -> bool {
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
