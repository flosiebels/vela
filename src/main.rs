//! Vela: a small, fast, private launcher for macOS.
//!
//! One process. Press the hotkey, type, hit Return. GPUI draws the windows;
//! Vela itself never opens a connection.

mod access;
mod art;
mod bench;
mod calc;
mod clipboard;
mod config;
mod files;
mod fuzzy;
mod hotkey;
mod index;
mod lang;
mod learn;
mod native;
mod settings;
mod ui;

use lang::t;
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
    let mode = arguments.first().cloned().unwrap_or_default();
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
    if mode == "--apps" {
        if let Some(language) = arguments.get(2) {
            config::adjust(|config| config.language = language.clone());
        }
    }
    lang::choose(&config::get().language);
    if mode == "--apps" {
        // vela --apps text [language]: what the index finds for it, and what a calculation comes to.
        let began = Instant::now();
        let (index, mut hits) = (index::Index::load(), Vec::new());
        println!("index read in {:.1?}", began.elapsed());
        let asked = Instant::now();
        index.search(arguments.get(1).map_or("", String::as_str), &mut hits);
        let took = asked.elapsed();
        for (score, entry) in hits.iter().take(12) {
            let entry = &index.entries[*entry as usize];
            let kind = match &entry.kind {
                index::Kind::App(path) => path.as_str(),
                index::Kind::Command(_) => "command",
                index::Kind::Pane { id, .. } => id.as_str(),
                index::Kind::File(path) => path.as_str(),
            };
            println!("{score:>5}  {:<36} {kind}", entry.name);
        }
        println!("{} of {} entries in {took:.1?}; languages {:?}; calculator: {:?}", hits.len(), index.entries.len(), lang::spoken(), calc::eval(arguments.get(1).map_or("", String::as_str)));
        return;
    }
    if mode == "--files" {
        // vela --files text: what Spotlight finds for it, and how long that took.
        let (asked, found) = (Instant::now(), files::search(arguments.get(1).map_or("", String::as_str)));
        found.iter().for_each(|file| println!("{:<40} {:<50} {}", file.name, file.folder, file.kind));
        return println!("{} files in {:.1?}", found.len(), asked.elapsed());
    }
    if config::get().clipboard {
        clipboard::load();
    }

    // GPUI needs a while to connect to the window server and the GPU; scan apps meanwhile.
    let index = std::thread::spawn(index::Index::load);
    native::patch();
    let app = gpui::Application::new();
    // Opening Vela while it runs (from Finder, Spotlight or `open`) shows the launcher.
    app.on_reopen(|cx| native::later(cx, ui::show));
    app.run(move |cx| {
        ui::theme();
        let Some(launcher) = ui::init(cx, index) else { return cx.quit() };
        // The rest happens once GPUI is back in the run loop: AppKit calls into GPUI, which
        // must not be in the middle of something then.
        cx.spawn(async move |cx| {
            if ui::adopt(cx, launcher).is_none() {
                eprintln!("vela could not set up its window");
                std::process::exit(1);
            }
            match mode.as_str() {
                "--bench" => bench::run(cx, start, arguments.get(1).and_then(|gap| gap.parse().ok())).await,
                "--shot" => bench::shot(cx, &arguments[1..]).await,
                _ => {}
            }
            if mode == "--bench" || mode == "--shot" {
                std::process::exit(0);
            }
            let listening = hotkey::set(hotkey::LAUNCHER, &config::get().hotkey);
            if mode == "--startup" {
                println!("ready in {:.1?}", start.elapsed()); // for timing cold starts
                std::process::exit(0);
            }
            // SAFETY: SIGCHLD (20) set to SIG_IGN (1), so that commands Vela starts are reaped.
            unsafe { signal(20, 1) };
            if config::get().clipboard {
                hotkey::set(hotkey::CLIPBOARD, &config::get().clipboard_hotkey); // doing without it if another app has it
            }
            ui::warm();
            settings::status_item();
            // Looking for what Vela may do also has macOS ask about the folders it guards, the first
            // time, and wait for the answer: all of this happens beside the launcher, not before it.
            std::thread::spawn(|| {
                if config::get().clipboard {
                    access::ask_for_keys();
                }
                settings::refresh();
                access::check();
            });
            let _ = cx.update(|cx| {
                if first_run {
                    // Nothing else would show that Vela started, or which key brings it up.
                    config::update(|_| ());
                    settings::open(cx);
                } else if !config::get().asked {
                    // Once: what Vela may do on this Mac, what else it would like to, and what it does with it.
                    config::update(|config| config.asked = true);
                    settings::open_privacy(cx);
                }
                if !listening {
                    // Another app holds the hotkey: let the user pick a different one right away.
                    settings::open(cx);
                    settings::note(cx, t("That shortcut is not available."));
                }
            });
            // macOS does not say when something is copied, so the clipboard history has to look.
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                if config::get().clipboard && clipboard::poll() {
                    ui::clipboard_changed();
                }
            }
        })
        .detach();
    });
    drop(lock);
}
