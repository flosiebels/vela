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
mod storage;
mod stress;
mod ui;
mod update;
mod windows;

use lang::t;
use std::os::fd::AsRawFd;
use std::time::Instant;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *mut std::ffi::c_void);
}

unsafe extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
    fn signal(signal: i32, handler: usize) -> usize;
    fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// Drop the timer entirely while recording is disabled or paused. Keep saves
// independent so cancelling the timer doesn't interrupt an accepted copy.
fn monitor_clipboard(cx: &mut gpui::App) {
    thread_local! {
        static TIMER: std::cell::RefCell<Option<gpui::Task<()>>> = const { std::cell::RefCell::new(None) };
    }
    let active = config::get().recording() && !config::preview();
    let timer = active.then(|| cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(clipboard::pause()).await;
            take_copy(cx);
        }
    }));
    TIMER.with_borrow_mut(|current| *current = timer);
}

/// Add what was copied since the last look. Call from outside GPUI, like all of ui.
fn take_copy(cx: &gpui::AsyncApp) {
    let Some(change) = clipboard::poll() else { return };
    let save = change.saved;
    ui::clipboard_changed(Some(change));
    if save {
        cx.spawn(async move |cx| {
            let failed = clipboard::disk_error();
            cx.background_executor().spawn(async { clipboard::flush() }).await;
            if failed != clipboard::disk_error() {
                let _ = cx.update(|cx| {
                    settings::redraw(cx);
                    ui::redraw();
                });
            }
        }).detach();
    }
}

fn main() {
    let start = Instant::now();
    // SAFETY: plain C call. 0x21 is QOS_CLASS_USER_INTERACTIVE: after an idle gap
    // the main thread must wake on a fast core, or every keystroke costs 4x more.
    unsafe { pthread_set_qos_class_self_np(0x21, 0) };
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    let arguments: Vec<_> = args.collect();
    let arg = arguments.first().map(String::as_str);
    let updated = mode == "--updated";
    let exclusive = match mode.as_str() {
        "--icon" => return bench::icon(arg.unwrap_or("icon.png")),
        "--backdrop" => return bench::backdrop(&arguments),
        "--update" => arg == Some("watch"),
        "--shot" | "--apps" | "--files" | "--window" | "--bench" | "--stress" | "--startup" => false,
        _ => true,
    };
    if updated {
        update::arrive();
    }
    config::load(match mode.as_str() {
        "--shot" => config::Profile::Preview,
        "--test-instance" => config::Profile::Test,
        "" if cfg!(debug_assertions) => config::Profile::Test,
        _ => config::Profile::Standard,
    });
    let test_instance = config::test_instance();
    let first_run = exclusive && !test_instance && !config::dir().join("settings").exists();
    let lock = if exclusive {
        let _ = std::fs::create_dir_all(config::dir());
        std::fs::File::create(config::dir().join("lock")).ok()
    } else {
        None
    };
    // SAFETY: We own the fd. Only a replacement process waits for the previous instance to exit.
    if lock.as_ref().is_some_and(|file| unsafe { flock(file.as_raw_fd(), if updated { 2 } else { 2 | 4 }) } != 0) {
        return eprintln!("{} is already running", config::name());
    }
    if mode == "--shot" {
        config::adjust(|config| {
            config.language = arguments.get(2).cloned().unwrap_or_default();
            config.theme = arguments.get(3).and_then(|theme| theme.parse().ok()).unwrap_or(0);
        });
        update::pose();
    }
    if mode == "--apps" && let Some(language) = arguments.get(1) {
        config::adjust(|config| config.language = language.clone());
    }
    lang::choose(&config::get().language);
    let text = arg.unwrap_or_default();
    if mode == "--apps" {
        let began = Instant::now();
        let (mut index, mut hits) = (index::Index::load(), Vec::new());
        index.add(index.learned_files()());
        println!("index read in {:.1?}", began.elapsed());
        let asked = Instant::now();
        index.search(text, &mut hits);
        let took = asked.elapsed();
        for hit in hits.iter().take(12) {
            let entry = &index.entries[hit.entry as usize];
            let kind = if matches!(entry.kind, index::Kind::Command(_)) { "command" } else { entry.id() };
            println!("{:>7.2} uses  {:>5}  {:<36} {kind}", hit.usage, hit.score, entry.name);
        }
        println!("{} of {} entries in {took:.1?}; languages {:?}; calculator: {:?}", hits.len(), index.entries.len(), lang::spoken(), calc::eval(text, lang::code() == "en"));
        return;
    }
    if mode == "--files" {
        use files::Pass;
        files::warm();
        let query = files::Query::new(text);
        let taste = std::collections::HashMap::new();
        let began = Instant::now();
        let (quick, more, took) = std::thread::scope(|scope| {
            let quick = scope.spawn(|| (files::search(&query, Pass::Quick, &taste), began.elapsed()));
            let first = files::search(&query, Pass::First, &taste).0;
            println!("first pass      {:>2} files after {:>8.1?}", first.len(), began.elapsed());
            let ((quick, more), took) = quick.join().unwrap();
            (files::merge(first, quick), more, took)
        });
        println!("starting so     {:>2} files after {took:>8.1?}{}", quick.len(), if more { ", of more than Spotlight looked at" } else { "" });
        let (began, again) = (Instant::now(), files::search(&query, Pass::Quick, &taste).0.len());
        println!("  asked again   {again:>2} files in    {:>8.1?}", began.elapsed());
        let (began, rest) = (Instant::now(), files::search(&query, if more { Pass::Recent } else { Pass::Full }, &taste).0);
        println!("{} {:>2} files in    {:>8.1?}", if more { "changed lately " } else { "anywhere in it " }, rest.len(), began.elapsed());
        if arguments.len() > 1 {
            files::merge(quick, rest).iter().for_each(|file| println!("    {:<40} {:<50} {}", file.name, file.folder, file.kind));
        }
        return;
    }
    if mode == "--update" {
        return update::try_out(arg);
    }
    if mode == "--window" {
        return windows::try_out(arg, arguments.get(1).and_then(|pid| pid.parse().ok()));
    }
    if config::get().clipboard && !matches!(mode.as_str(), "--bench" | "--stress") {
        clipboard::load();
    }

    // Overlap indexing with GPUI startup.
    let index = std::thread::spawn(index::Index::load);
    native::patch();
    let app = gpui::Application::new();
    app.on_reopen(|cx| native::later(cx, ui::show));
    app.run(move |cx| {
        cx.on_app_quit(|_| {
            clipboard::flush();
            std::future::ready(())
        }).detach();
        ui::theme();
        let Some(launcher) = ui::init(cx, index) else { return cx.quit() };
        // Wait for the run loop before making reentrant AppKit calls.
        cx.spawn(async move |cx| {
            if ui::adopt(cx, launcher).is_none() {
                eprintln!("vela could not set up its window");
                std::process::exit(1);
            }
            match mode.as_str() {
                "--bench" => bench::run(cx, start, arguments.first().and_then(|gap| gap.parse().ok())).await,
                "--stress" => {
                    let number = |at: usize| arguments.get(at).and_then(|number| number.parse().ok());
                    stress::run(cx, number(0).unwrap_or(200).max(1), number(1).unwrap_or(1) as usize, number(2).unwrap_or(4) as u64).await;
                }
                "--shot" => bench::shot(cx, &arguments).await,
                _ => {}
            }
            if matches!(mode.as_str(), "--bench" | "--stress" | "--shot") {
                std::process::exit(0);
            }
            let listening = hotkey::set(hotkey::LAUNCHER, &config::get().hotkeys[hotkey::LAUNCHER]);
            if test_instance {
                eprintln!("Vela Test — Option+Space {}", if listening { "ready" } else { "already in use" });
            }
            if mode == "--startup" {
                println!("ready in {:.1?}", start.elapsed());
                std::process::exit(0);
            }
            // SAFETY: SIGCHLD (20) set to SIG_IGN (1), so that commands Vela starts are reaped.
            unsafe { signal(20, 1) };
            if config::get().clipboard {
                hotkey::listen(hotkey::CLIPBOARD);
            }
            if config::get().windows {
                hotkey::windows(true);
            }
            ui::warm();
            settings::status_item();
            std::thread::spawn(|| {
                settings::refresh_login();
                if config::get().files {
                    files::warm();
                }
            });
            let _ = cx.update(|cx| {
                monitor_clipboard(cx);
                if first_run {
                    config::save();
                    settings::open(cx);
                }
                if !listening {
                    settings::open(cx);
                    settings::note(cx, t("hotkey.unavailable"));
                }
            });
            if !update::enabled() {
                return;
            }
            let mut told = update::changes();
            std::thread::spawn(update::watch);
            loop {
                if update::due() {
                    // Only a pending automatic restart needs to wait for windows to close.
                    cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                    if update::due() && !ui::visible() && !cx.update(settings::showing).unwrap_or(true) && update::install() {
                        let _ = cx.update(|cx| cx.quit());
                        return;
                    }
                } else {
                    update::wait_for_change(told).await;
                }
                let revision = update::changes();
                if told != revision {
                    told = revision;
                    ui::update_changed(cx);
                }
            }
        })
        .detach();
    });
    drop(lock);
}
