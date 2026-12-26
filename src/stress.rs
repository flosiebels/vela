//! --stress floods the real event queue from another thread and reports how late the main thread answers.
//! The panel stays all but transparent, deaf to the mouse and without focus, so the Mac remains usable.

use crate::bench::Keyboard;
use crate::{native, ui};
use gpui::{AsyncApp, BackgroundExecutor};
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{MainThreadMarker, class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEvent, NSEventType, NSScreen};
use objc2_foundation::NSPoint;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    fn proc_pid_rusage(pid: i32, flavor: i32, usage: *mut u64) -> i32;
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
}

#[derive(Clone, Copy, Default)]
struct Usage {
    cpu: f64,     // ms
    energy: f64,  // mJ
    wakeups: u64,
    memory: f64,  // MB
}

fn usage() -> Usage {
    let (mut words, mut scale) = ([0u64; 64], [0u32; 2]);
    // SAFETY: rusage_info_v6 is a 16-byte UUID and 57 counters, which the buffer holds.
    unsafe {
        proc_pid_rusage(std::process::id() as i32, 6, words.as_mut_ptr());
        mach_timebase_info(&mut scale);
    }
    Usage {
        cpu: (words[2] + words[3]) as f64 * scale[0] as f64 / scale[1] as f64 / 1e6,
        energy: words[42] as f64 / 1e6,
        wakeups: words[4] + words[5],
        memory: words[9] as f64 / 1048576.0,
    }
}

extern "C" fn reply(context: *mut c_void) {
    // SAFETY: the sender that Probe boxed for this call alone.
    let _ = unsafe { Box::from_raw(context.cast::<mpsc::Sender<()>>()) }.send(());
}

// Ask the main thread for an answer again and again, like anything else that needs it.
struct Probe(Arc<AtomicBool>, std::thread::JoinHandle<Vec<Duration>>);

impl Probe {
    fn start() -> Probe {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        Probe(stop, std::thread::spawn(move || {
            let mut late = Vec::new();
            while !stopped.load(Ordering::Relaxed) {
                let (sender, answer) = mpsc::channel::<()>();
                let asked = Instant::now();
                // SAFETY: libdispatch calls `reply` once with the box it is handed.
                unsafe { dispatch_async_f(&raw const _dispatch_main_q, Box::into_raw(Box::new(sender)).cast(), reply) };
                let _ = answer.recv();
                late.push(asked.elapsed());
                std::thread::sleep(Duration::from_millis(1));
            }
            late
        }))
    }

    // Joining before the last answer is in would keep the main thread from giving it.
    async fn stop(self, wait: &BackgroundExecutor) -> Vec<Duration> {
        self.0.store(true, Ordering::Relaxed);
        while !self.1.is_finished() {
            wait.timer(Duration::from_millis(1)).await;
        }
        let mut late = self.1.join().unwrap_or_default();
        late.sort_unstable();
        late
    }
}

fn ghost() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let (Some(window), Some(screen)) = (NSApplication::sharedApplication(mtm).windowWithWindowNumber(ui::window()), NSScreen::mainScreen(mtm)) else { return };
    window.setAlphaValue(0.01);
    window.setIgnoresMouseEvents(true);
    window.setFrameOrigin(NSPoint::new(screen.frame().origin.x + 200.0, screen.frame().origin.y + 200.0));
    became_key();
}

fn became_key() {
    let window = MainThreadMarker::new().and_then(|mtm| NSApplication::sharedApplication(mtm).windowWithWindowNumber(ui::window()));
    if let Some(window) = window {
        // SAFETY: a notification GPUI's window answers itself, without looking at the argument.
        let _: () = unsafe { msg_send![&window, windowDidBecomeKey: std::ptr::null::<AnyObject>()] };
    }
}

// AppKit drops keys from the queue for a panel without focus. Hand them over as it does for a focused one.
extern "C-unwind" fn deliver(app: &AnyObject, _: Sel, event: &NSEvent) {
    // SAFETY: NSApplication's and NSWindow's own methods, called with the event at hand.
    unsafe {
        let window: *mut AnyObject = if event.r#type() == NSEventType::KeyDown { msg_send![app, windowWithWindowNumber: event.windowNumber()] } else { std::ptr::null_mut() };
        if window.is_null() {
            let _: () = msg_send![super(app, class!(NSApplication)), sendEvent: event];
        } else {
            let _: () = msg_send![window, sendEvent: event];
        }
    }
}

// GPUI presents more often while its window is key. Say so without taking the keyboard from anyone.
extern "C-unwind" fn focused(window: &AnyObject, _: Sel) -> Bool {
    // SAFETY: a getter without arguments.
    unsafe { msg_send![window, isVisible] }
}

fn listen() {
    // SAFETY: each function has the signature of the method it is added as.
    unsafe {
        let method: Imp = std::mem::transmute(deliver as extern "C-unwind" fn(&AnyObject, Sel, &NSEvent));
        if let Some(class) = AnyClass::get(c"GPUIApplication") {
            objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, sel!(sendEvent:), method, c"v@:@".as_ptr());
        }
        let method: Imp = std::mem::transmute(focused as extern "C-unwind" fn(&AnyObject, Sel) -> Bool);
        if let Some(class) = AnyClass::get(c"GPUIPanel") {
            objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, sel!(isKeyWindow), method, c"B@:".as_ptr());
        }
    }
}

// CPU seconds that Spotlight's daemons have used. Searches cost more there than here.
fn spotlight() -> f64 {
    let output = std::process::Command::new("/bin/ps").args(["-axo", "time=,comm="]).output();
    let listed = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned()).unwrap_or_default();
    listed.lines().filter_map(|line| line.trim().split_once(' ')).filter(|(_, name)| name.ends_with("/mds") || name.ends_with("/mds_stores"))
        .map(|(time, _)| time.split(':').fold(0.0, |sum, part| sum * 60.0 + part.parse::<f64>().unwrap_or(0.0))).sum()
}

// Post from another thread, as the window server does, without waiting for the app.
fn flood(keys: String, gap: Duration) -> std::thread::JoinHandle<Instant> {
    let (window, keyboard) = (ui::window(), Keyboard::new());
    std::thread::spawn(move || {
        let start = Instant::now();
        for (i, key) in keys.chars().enumerate() {
            if let Some(wait) = (gap * i as u32).checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
            objc2::rc::autoreleasepool(|_| {
                let Some(event) = keyboard.event(key, window) else { return };
                // SAFETY: postEvent:atStart: may be sent from any thread.
                unsafe {
                    let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
                    let _: () = msg_send![app, postEvent: &*event as &NSEvent, atStart: false];
                }
            });
        }
        Instant::now()
    })
}

struct Phase(&'static str, Instant, Usage, u64, Probe);

impl Phase {
    fn start(name: &'static str) -> Phase {
        Phase(name, Instant::now(), usage(), ui::FRAMES.load(Ordering::Relaxed), Probe::start())
    }

    async fn end(self, wait: &BackgroundExecutor, note: &str) {
        let (before, after, took, frames) = (self.2, usage(), self.1.elapsed(), ui::FRAMES.load(Ordering::Relaxed) - self.3);
        let late = self.4.stop(wait).await;
        let pick = |q: f64| late.get(((late.len().max(1) - 1) as f64 * q) as usize).copied().unwrap_or_default();
        println!(
            "{:<26} {:>6.2} s  late p50 {:>9.1?} p99 {:>9.1?} max {:>9.1?}  {frames:>5} frames  cpu {:>8.1} ms  energy {:>8.1} mJ  {:>7.1} wakeups/s  {:>6.1} MB  {note}",
            self.0, took.as_secs_f64(), pick(0.5), pick(0.99), pick(1.0), after.cpu - before.cpu, after.energy - before.energy, (after.wakeups - before.wakeups) as f64 / took.as_secs_f64(), after.memory,
        );
    }
}

// Letters, corrections and arrows, ending in a word that tells whether all of it arrived.
fn mashing(count: usize) -> String {
    let words = ["safari", "term⌫⌫⌫⌫", "notes", "↓↓↓↑", "⌫⌫⌫⌫⌫⌫⌫⌫⌫⌫⌫", "sys", "tem", "⌫⌫⌫⌫⌫⌫"];
    let mut keys: String = words.iter().flat_map(|word| word.chars()).cycle().take(count).collect();
    keys.extend(std::iter::repeat_n('⌫', 40));
    keys + "done"
}

/// --stress [rate] [bursts] [rest] sends that many keys per second, then so many bursts of 2000 at once,
/// and measures the seconds of rest before and after.
pub async fn run(cx: &mut AsyncApp, rate: u32, bursts: usize, idle: u64) {
    native::UNSEEN.store(true, Ordering::Relaxed);
    listen();
    ui::warm();
    let wait = cx.background_executor().clone();
    // Let the icons and the first index check finish.
    wait.timer(Duration::from_secs(2)).await;
    let rest = async |name, seconds| {
        let phase = Phase::start(name);
        phase.4.0.store(true, Ordering::Relaxed); // The probe would wake the app itself.
        wait.timer(Duration::from_secs(seconds)).await;
        phase.end(&wait, "").await;
    };
    rest("hidden", idle).await;
    ui::present();
    ghost();
    wait.timer(Duration::from_millis(1500)).await;
    rest("open, nothing typed", idle).await;

    let held = [("keys held down", rate as usize * 3, Duration::from_secs(1) / rate)];
    for (name, count, gap) in held.into_iter().chain(std::iter::repeat_n(("2000 keys at once", 2000, Duration::ZERO), bursts)) {
        let phase = Phase::start(name);
        let sent = flood(mashing(count), gap);
        while !sent.is_finished() {
            wait.timer(Duration::from_millis(2)).await;
        }
        let sent = sent.join().unwrap_or_else(|_| Instant::now());
        let limit = Instant::now() + Duration::from_secs(3);
        while ui::text() != "done" && Instant::now() < limit {
            wait.timer(Duration::from_millis(1)).await;
        }
        let behind = sent.elapsed();
        wait.timer(Duration::from_millis(50)).await;
        let arrived = ui::clear();
        phase.end(&wait, &format!("caught up {behind:.1?} after the last key{}", if arrived == "done" { String::new() } else { format!(", KEYS LOST: {arrived:?}") })).await;
        wait.timer(Duration::from_millis(500)).await;
    }

    let before = wait.spawn(async { spotlight() }).await;
    let phase = Phase::start("typing five searches");
    for word in ["safari", "notes", "rechnung", "mail", "project folder"] {
        let sent = flood(word.into(), Duration::from_millis(130));
        while !sent.is_finished() {
            wait.timer(Duration::from_millis(10)).await;
        }
        wait.timer(Duration::from_millis(700)).await;
        ui::clear();
    }
    let after = wait.spawn(async { spotlight() }).await;
    phase.end(&wait, &format!("Spotlight's daemons {:.2} s", after - before)).await;

    let phase = Phase::start("300 times open and shut");
    let mut slowest = Duration::ZERO;
    for _ in 0..300 {
        let t = Instant::now();
        ui::hide();
        ui::present();
        ghost();
        slowest = slowest.max(t.elapsed());
        wait.timer(Duration::from_millis(5)).await;
    }
    phase.end(&wait, &format!("slowest {slowest:.1?}")).await;
    ui::hide();
    // AppKit can be wrong about the keyboard. GPUI's own answer to that never returns.
    became_key();
    wait.timer(Duration::from_millis(1500)).await;
    rest("hidden again", idle).await;
}
