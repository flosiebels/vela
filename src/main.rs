//! Vela: a small, fast, private launcher for macOS.
//!
//! One process. Press the hotkey, type, hit Return. GPUI draws the windows;
//! Vela itself never opens a connection. A release looks for newer versions of
//! itself, which it has macOS's `curl` do (see `update`); nothing else goes out.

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
mod update;
mod windows;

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
    let mut mode = arguments.first().cloned().unwrap_or_default();
    // Started by the version before this one, which put this one in its place and is on its
    // way out (see `update::install`): from here on a start like any other, once that one is gone.
    let updated = mode == "--updated";
    if updated {
        mode.clear();
        update::arrive();
    }
    // Anything else it is started with, by a slip or by the system, starts it as nothing would:
    // as the one Vela there is, which a second one makes way for.
    if !["--icon", "--backdrop", "--shot", "--apps", "--files", "--update", "--window", "--bench", "--startup"].contains(&mode.as_str()) {
        mode.clear();
    }
    if mode == "--icon" {
        return bench::icon(arguments.get(1).map_or("icon.png", String::as_str));
    }
    if mode == "--backdrop" {
        return bench::backdrop(&arguments[1..]);
    }
    let first_run = !config::dir().join("settings").exists();
    config::load();

    // One instance only: hold an exclusive lock for as long as the process lives.
    let _ = std::fs::create_dir_all(config::dir());
    let lock = std::fs::File::create(config::dir().join("lock")).ok();
    // SAFETY: flock on an fd we own; 2 | 4 is LOCK_EX | LOCK_NB. Without LOCK_NB it waits for the lock.
    // `--update watch` does what a running Vela does with the update it fetches, in the same
    // folder: one of the two at a time.
    let watching = mode == "--update" && arguments.get(1).is_some_and(|what| what == "watch");
    if (mode.is_empty() || watching) && lock.as_ref().is_some_and(|file| unsafe { flock(file.as_raw_fd(), if updated { 2 } else { 2 | 4 }) } != 0) {
        return eprintln!("vela is already running");
    }
    if mode == "--shot" {
        // vela --shot file.png [query or "settings"] [language] [theme]: a picture of a window, for checking the design.
        config::adjust(|config| {
            config.language = arguments.get(3).cloned().unwrap_or_default();
            config.theme = arguments.get(4).and_then(|theme| theme.parse().ok()).unwrap_or(0);
        });
        update::restore(); // a newer version waiting to be installed is in the picture
        update::pose(); // or whatever else the picture is to show of one
    }
    if mode == "--apps" {
        if let Some(language) = arguments.get(2) {
            config::adjust(|config| config.language = language.clone());
        }
    }
    lang::choose(&config::get().language);
    if mode == "--apps" {
        // vela --apps text [language]: what the index finds for it, what a calculation comes to, and
        // whether Vela has Full Disk Access (which it has as the app it is opened as, not as a command).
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
        println!("{} of {} entries in {took:.1?}; languages {:?}; calculator: {:?}", hits.len(), index.entries.len(), lang::spoken(), calc::eval(arguments.get(1).map_or("", String::as_str), lang::code() == "en"));
        println!("Full Disk Access: {}", if access::missing() { "missing" } else { "allowed" });
        return;
    }
    if mode == "--files" {
        // vela --files text [list]: what Spotlight finds for it in each way of asking, as the launcher
        // asks (the first two side by side), and how long each answer took.
        use files::Pass;
        let text = arguments.get(1).map_or("", String::as_str);
        files::warm();
        let taste = std::collections::HashMap::new();
        let began = Instant::now();
        let (quick, more, took) = std::thread::scope(|scope| {
            let quick = scope.spawn(|| (files::search(text, Pass::Quick, &taste), began.elapsed()));
            let used = files::search(text, Pass::Used, &taste).0;
            println!("opened lately   {:>2} files after {:>8.1?}", used.len(), began.elapsed());
            let ((quick, more), took) = quick.join().unwrap();
            (files::merge(used, quick), more, took)
        });
        println!("starting so     {:>2} files after {took:>8.1?}{}", quick.len(), if more { ", of more than Spotlight looked at" } else { "" });
        let (began, again) = (Instant::now(), files::search(text, Pass::Quick, &taste).0.len());
        println!("  asked again   {again:>2} files in    {:>8.1?}", began.elapsed());
        let (began, rest) = (Instant::now(), files::search(text, if more { Pass::Recent } else { Pass::Full }, &taste).0);
        println!("{} {:>2} files in    {:>8.1?}", if more { "changed lately " } else { "anywhere in it " }, rest.len(), began.elapsed());
        if arguments.len() > 2 {
            files::merge(quick, rest).iter().for_each(|file| println!("    {:<40} {:<50} {}", file.name, file.folder, file.kind));
        }
        return;
    }
    if mode == "--update" {
        // vela --update [Vela.zip | watch]: what Vela knows about newer versions of itself, an archive taken for one, or what it would do about them unasked.
        return update::try_out(arguments.get(1).map(String::as_str));
    }
    if mode == "--window" {
        // vela --window [control [pid]]: where the window in front is and where each control would put it, or one of them done to it.
        return windows::try_out(arguments.get(1).map(String::as_str), arguments.get(2).and_then(|pid| pid.parse().ok()));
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
                hotkey::listen(hotkey::CLIPBOARD); // doing without it if another app has it
            }
            if config::get().windows {
                hotkey::windows(true);
            }
            ui::warm();
            settings::status_item();
            // What only macOS knows takes it a moment to say: asked beside the launcher, not before it.
            std::thread::spawn(|| {
                access::ask_for_keys(); // if the clipboard history or the window controls have use for them
                settings::refresh();
                if config::get().files {
                    files::warm();
                }
                access::check();
            });
            std::thread::spawn(update::watch); // for as long as Vela runs
            let _ = cx.update(|cx| {
                // Once, the first time Vela starts: it asks for Full Disk Access, which macOS lets only
                // the user switch on. With it already on, there is nothing to ask. From then on the
                // launcher's first row says what is missing (see `ui::Row::Access`).
                let ask = !config::get().asked && !access::look_for_disk();
                if first_run || !config::get().asked {
                    config::update(|config| config.asked = true);
                }
                if ask {
                    settings::ask(cx);
                } else if first_run {
                    // Nothing else would show that Vela started, or which key brings it up.
                    settings::open(cx);
                }
                if !listening {
                    // Another app holds the hotkey: let the user pick a different one right away.
                    settings::open(cx);
                    settings::note(cx, t("That shortcut is not available."));
                }
            });
            // macOS does not say when something is copied, so the clipboard history has to look.
            let mut told = update::changes();
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                if config::get().clipboard && clipboard::poll() {
                    ui::clipboard_changed();
                }
                // Neither does the thread that looks for newer versions say what it found.
                if told != update::changes() {
                    told = update::changes();
                    ui::update_changed(cx);
                }
                // A newer version that is to be installed unasked: when no window of Vela's is in use.
                if update::due() && !ui::visible() && !cx.update(settings::showing).unwrap_or(true) && update::install() {
                    let _ = cx.update(|cx| cx.quit());
                }
            }
        })
        .detach();
    });
    drop(lock);
}
