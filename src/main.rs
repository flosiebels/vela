//! Vela: a small, fast, private launcher for macOS.
//!
//! One process, no network code. Press the hotkey, type, hit Return.

mod bench;
mod calc;
mod config;
mod fuzzy;
mod hotkey;
mod index;
mod lang;
mod settings;
mod ui;

use lang::t;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use std::os::fd::AsRawFd;
use std::time::Instant;

unsafe extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
    fn signal(signal: i32, handler: usize) -> usize;
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
}

fn main() {
    let start = Instant::now();
    // SAFETY: plain C call. 0x21 is QOS_CLASS_USER_INTERACTIVE: after an idle gap
    // the main thread must wake on a fast core, or every keystroke costs 4x more.
    unsafe { pthread_set_qos_class_self_np(0x21, 0) };
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let mode = arguments.first().map_or("", String::as_str);
    let Some(mtm) = MainThreadMarker::new() else { return };
    if mode == "--icon" {
        return bench::icon(arguments.get(1).map_or("icon.png", String::as_str));
    }
    let first_run = !config::dir().join("settings").exists();
    config::load();

    // One instance only: hold an exclusive lock for as long as the process lives.
    let _ = std::fs::create_dir_all(config::dir());
    let lock = std::fs::File::create(config::dir().join("lock")).ok();
    // SAFETY: flock on an fd we own; 2 | 4 is LOCK_EX | LOCK_NB.
    if mode.is_empty() && lock.as_ref().is_some_and(|file| unsafe { flock(file.as_raw_fd(), 2 | 4) } != 0) {
        return eprintln!("vela is already running");
    }
    if mode == "--shot" {
        // vela --shot file.png [query or "settings"] [language] [theme]: a picture of a window, for checking the design.
        config::adjust(|config| {
            config.language = arguments.get(3).cloned().unwrap_or_default();
            config.theme = arguments.get(4).and_then(|theme| theme.parse().ok()).unwrap_or(0);
        });
    }
    lang::choose(&config::get().language);

    // AppKit needs ~50 ms to connect to the window server; scan apps meanwhile.
    let index = std::thread::spawn(index::Index::load);
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory); // no Dock icon, no menu bar
    ui::init(mtm, index);
    match mode {
        "--bench" => return bench::run(start, arguments.get(1).and_then(|gap| gap.parse().ok())),
        "--shot" => return bench::shot(&arguments[1..]),
        _ => {}
    }

    let listening = hotkey::set(&config::get().hotkey);
    if mode == "--startup" {
        return println!("ready in {:.1?}", start.elapsed()); // for timing cold starts
    }
    // SAFETY: SIGCHLD (20) set to SIG_IGN (1), so that commands Vela starts are reaped.
    unsafe { signal(20, 1) };
    ui::warm();
    settings::status_item();
    settings::watch_reopen(&app);
    if first_run {
        // Nothing else would show that Vela started, or which key brings it up.
        config::update(|_| ());
        settings::open();
    }
    if !listening {
        // Another app holds the hotkey: let the user pick a different one right away.
        settings::open();
        settings::note(t("That shortcut is not available."));
    }
    app.run();
}
