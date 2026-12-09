//! `vela --bench [gap in ms]`: measures the speed goals on this machine. The
//! window flickers on screen while it runs.
//!
//! Keys and hotkey presses are paced with an idle gap (16 ms unless given),
//! because a CPU woken from idle is several times slower than one kept busy
//! by a tight loop, and real input always arrives after an idle gap.

use crate::index::{Entry, Index, Kind};
use crate::ui;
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

pub fn run(start: Instant, gap: Option<u64>) {
    println!("{:<34} {:.1?}", "start -> window built, index loaded", start.elapsed());
    let t = Instant::now();
    ui::warm();
    println!("{:<34} {:.1?}", "warm-up after that", t.elapsed());

    let real = Index::load();
    report(&format!("search, {} real entries", real.entries.len()), Duration::from_micros(100), search(&real, 500));

    let words = ["Studio", "Pro", "Note", "Mail", "Code", "Player", "Chat", "Sync", "Draw", "Desk", "Cloud", "Term", "Zen", "Flow"];
    let name = |i: usize| format!("{} {} {}", words[i % 14], words[i / 14 % 14], i / 196);
    let synthetic = Index::with((0..10_000).map(|i| Entry::new(name(i), "", Kind::App(String::new()))).collect());
    report("search, 10000 synthetic entries", Duration::from_millis(1), search(&synthetic, 20));

    let gap = Duration::from_millis(gap.unwrap_or(16));
    let rounds = (8000 / gap.as_millis().max(1) as usize / keystrokes().count()).clamp(2, 9);

    // Typed for real: key-down events sent to the window, as the system does.
    ui::show();
    let (mut first, mut frames, mut mistyped) = (Vec::new(), Vec::new(), 0);
    for round in 0..rounds {
        for query in QUERIES {
            for key in query.chars() {
                std::thread::sleep(gap);
                let t = Instant::now();
                ui::press(key.encode_utf8(&mut [0; 4]));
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
        std::thread::sleep(gap);
        let t = Instant::now();
        ui::present();
        visible.push(t.elapsed());
        ui::focus();
        ui::flush();
        ready.push(t.elapsed());
    }
    report("hotkey -> window on screen", Duration::from_millis(5), visible);
    report("hotkey -> ready for typing", Duration::from_millis(5), ready);
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCreateImage(bounds: objc2_foundation::NSRect, option: u32, window: u32, image: u32) -> *mut std::ffi::c_void;
    fn CGImageDestinationCreateWithURL(url: &objc2_foundation::NSURL, kind: &objc2_foundation::NSString, count: usize, options: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CGImageDestinationAddImage(destination: *mut std::ffi::c_void, image: *mut std::ffi::c_void, properties: *const std::ffi::c_void);
    fn CGImageDestinationFinalize(destination: *mut std::ffi::c_void) -> bool;
}

/// `vela --shot file.png [query | settings] [language] [theme]`: saves a picture
/// of the launcher with `query` typed (`↓` presses the down arrow, `⌘a` Command-A), or of the
/// settings window.
pub fn shot(arguments: &[String]) {
    use objc2::{class, msg_send, runtime::AnyObject};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSURL};
    let (Some(path), subject) = (arguments.first(), arguments.get(1).map_or("", String::as_str)) else { return };
    let window = if subject == "settings" {
        crate::settings::open();
        crate::settings::window()
    } else {
        ui::show();
        let mut keys = subject.chars();
        while let Some(key) = keys.next() {
            match key {
                '↓' => ui::press("\u{f701}"),
                '⌘' => ui::press(&format!("⌘{}", keys.next().unwrap_or_default())),
                key => ui::press(key.encode_utf8(&mut [0; 4])),
            }
        }
        ui::window()
    };
    // SAFETY: plain framework calls; the process exits right after, so nothing is released.
    unsafe {
        let run_loop: *mut AnyObject = msg_send![class!(NSRunLoop), currentRunLoop];
        let until: *mut AnyObject = msg_send![class!(NSDate), dateWithTimeIntervalSinceNow: 0.7f64];
        let _: () = msg_send![run_loop, runUntilDate: until];
        let null = NSRect::new(NSPoint::new(f64::INFINITY, f64::INFINITY), NSSize::new(0.0, 0.0));
        let image = CGWindowListCreateImage(null, 1 << 3, window as u32, 1 << 3);
        let file = CGImageDestinationCreateWithURL(&NSURL::fileURLWithPath(&NSString::from_str(path)), &NSString::from_str("public.png"), 1, std::ptr::null());
        if image.is_null() || file.is_null() {
            return eprintln!("could not capture the window");
        }
        CGImageDestinationAddImage(file, image, std::ptr::null());
        CGImageDestinationFinalize(file);
    }
}
