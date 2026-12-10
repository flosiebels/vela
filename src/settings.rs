//! The settings window, drawn by GPUI, and the menu bar icon, which is AppKit's.
//! Neither exists until it is needed, so they cost nothing at launch.

use crate::art::{self, Sprite};
use crate::lang::{self, t};
use crate::native::{self, Native, later};
use crate::ui::{self, Palette, is_dark, palette};
use crate::index::Setting;
use crate::{access, clipboard, config, hotkey, index, update, windows};
use gpui::prelude::*;
use gpui::{
    App, Bounds, ClickEvent, Context, Div, ElementId, FocusHandle, FontWeight, Hsla, KeyDownEvent, MouseButton, PromptButton, PromptLevel, SharedString, Stateful, TitlebarOptions,
    Window, WindowBounds, WindowHandle, WindowOptions, canvas, deferred, div, img, px, size, white,
};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEventType};
use objc2_foundation::{NSObject, NSString};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

const WIDTH: f32 = 440.0; // of a card
const MARGIN: f32 = 24.0;

#[derive(Default)]
struct State {
    target: Option<Retained<Target>>,
    window: Option<WindowHandle<Settings>>,
    native: Option<Native>,
    status: Option<Retained<AnyObject>>, // the NSStatusItem
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

define_class!(
    // SAFETY: NSObject allows subclassing; Target has no ivars and no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "VelaTarget"]
    struct Target;

    /// Where the menu bar icon's menu sends its actions.
    impl Target {
        #[unsafe(method(launcher:))]
        fn launcher(&self, _sender: Option<&AnyObject>) {
            ui::show();
        }

        #[unsafe(method(clipboard:))]
        fn clipboard(&self, _sender: Option<&AnyObject>) {
            ui::toggle_clipboard();
        }

        #[unsafe(method(settings:))]
        fn settings(&self, _sender: Option<&AnyObject>) {
            ui::with_app(open);
        }
    }
);

/// The lists that can drop down from a setting.
#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Language,
    Updates,
}

/// The pages of the window.
#[derive(Clone, Copy, PartialEq)]
enum Tab {
    General,
    Search,
    Clipboard,
    Windows,
    Privacy,
}

const TABS: [Tab; 5] = [Tab::General, Tab::Search, Tab::Clipboard, Tab::Windows, Tab::Privacy];

/// Set while the settings are to open on their Privacy tab.
static PRIVACY_FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set while the settings are to open with the question for Full Disk Access on them.
static ASK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub struct Settings {
    focus: FocusHandle,
    tab: Tab,
    recording: Option<usize>, // the next key press becomes this hotkey (see `hotkey::LAUNCHER`)
    note: &'static str,       // shown under the hotkey
    menu: Option<Menu>,       // the list that is open
    icon: Option<Sprite>,
    chevron: Option<Sprite>,
    symbols: HashMap<&'static str, Option<Sprite>>, // of the window controls
    dark: bool,
    accent: Hsla,
}

/// "Open at login", which the system only offers to an app bundle (macOS 13 and later).
fn login_item() -> Option<Retained<AnyObject>> {
    // SAFETY: class and instance property getters returning objects.
    unsafe {
        let bundle: Retained<AnyObject> = msg_send![class!(NSBundle), mainBundle];
        let bundled: Option<Retained<NSString>> = msg_send![&bundle, bundleIdentifier];
        bundled.and_then(|_| msg_send![AnyClass::get(c"SMAppService")?, mainAppService])
    }
}

fn opens_at_login(item: &AnyObject) -> bool {
    let status: isize = unsafe { msg_send![item, status] };
    status == 1
}

/// The key being pressed right now, as AppKit reports it: its code and the modifiers held.
/// GPUI only tells what a key types, which changes with the keyboard layout.
fn key_pressed() -> Option<(u16, usize)> {
    let event = NSApplication::sharedApplication(MainThreadMarker::new()?).currentEvent()?;
    (event.r#type() == NSEventType::KeyDown).then(|| (event.keyCode(), event.modifierFlags().0))
}

/// Writes down `new` as the hotkey in `slot`; empty for none.
fn keep(slot: usize, new: String) {
    config::update(|config| {
        *match slot {
            hotkey::LAUNCHER => &mut config.hotkey,
            hotkey::CLIPBOARD => &mut config.clipboard_hotkey,
            slot => &mut config.window_hotkeys[slot - hotkey::WINDOWS],
        } = new
    });
}

/// Whether one of the on/off settings is on.
pub fn state(setting: Setting) -> bool {
    let config = config::get();
    match setting {
        Setting::Compact => config.compact,
        Setting::Files => config.files,
        Setting::Clipboard => config.clipboard,
        Setting::MenuIcon => config.menu_icon,
        Setting::Commands => config.commands,
        Setting::History => config.history,
        Setting::Drag => config.drag,
        Setting::Windows => config.windows,
        Setting::Login => LOGIN.load(Ordering::Relaxed) == 2,
    }
}

/// "Open at login" as the system had it when last asked: 0 not on offer, 1 off, 2 on.
static LOGIN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Asks the system what only it knows: whether Vela opens at login and whether it may press
/// keys in other apps. Both answers take a moment, so this runs in the background, at
/// launch and whenever the launcher has just been put away.
pub fn refresh() {
    LOGIN.store(login_item().map_or(0, |item| 1 + opens_at_login(&item) as u8), Ordering::Relaxed);
    access::look_for_keys();
}

/// Switches a setting on or off and has everything it touches follow. Both the
/// settings window and the launcher's commands do it this way.
pub fn set(setting: Setting, on: bool, cx: &mut App) {
    match setting {
        Setting::Compact => config::update(|config| config.compact = on),
        Setting::Files => config::update(|config| config.files = on),
        Setting::MenuIcon => config::update(|config| config.menu_icon = on),
        Setting::Commands => config::update(|config| config.commands = on),
        Setting::History => config::update(|config| config.history = on),
        Setting::Drag => config::update(|config| config.drag = on),
        Setting::Clipboard => {
            config::update(|config| config.clipboard = on);
            // Switched off, nothing is kept: what was recorded goes too.
            if on {
                clipboard::load();
                hotkey::listen(hotkey::CLIPBOARD);
                access::ask_for_keys();
            } else {
                clipboard::clear();
                hotkey::clear(hotkey::CLIPBOARD);
            }
        }
        Setting::Windows => {
            config::update(|config| config.windows = on);
            hotkey::windows(on);
            if on {
                access::ask_for_keys();
            }
        }
        Setting::Login => {
            // SAFETY: both take an optional error out-pointer and return a BOOL.
            let _: Option<bool> = login_item().map(|item| unsafe {
                if on { msg_send![&item, registerAndReturnError: std::ptr::null_mut::<*mut AnyObject>()] } else { msg_send![&item, unregisterAndReturnError: std::ptr::null_mut::<*mut AnyObject>()] }
            });
            refresh();
        }
    }
    match setting {
        Setting::Compact => ui::redraw(cx),
        Setting::MenuIcon | Setting::Login => {}
        _ => ui::reload(cx),
    }
    changed(cx);
}

pub fn set_theme(theme: u8, cx: &mut App) {
    config::update(|config| config.theme = theme);
    later(cx, ui::theme);
    changed(cx);
}

/// After a setting changed: the menu bar icon and an open settings window show it.
fn changed(cx: &mut App) {
    later(cx, status_item);
    redraw(cx);
}

/// Draws an open settings window again, for what changed without a click in it.
/// From inside the settings window this does nothing; that one draws itself again anyway.
pub fn redraw(cx: &mut App) {
    if let Some(window) = STATE.with_borrow(|state| state.window) {
        let _ = window.update(cx, |_, _, cx| cx.notify());
    }
}

/// Whether the settings window is open.
pub fn showing(cx: &mut App) -> bool {
    STATE.with_borrow(|state| state.window).is_some_and(|window| window.update(cx, |_, _, _| ()).is_ok())
}

impl Settings {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Settings {
        let focus = cx.focus_handle();
        window.focus(&focus);
        cx.observe_window_appearance(window, |this, window, cx| {
            (this.dark, this.accent, this.chevron) = (is_dark(window), native::accent(), None);
            this.symbols.clear();
            cx.notify();
        })
        .detach();
        // Back from System Settings, where a permission may have been given.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.look(cx);
            }
        })
        .detach();
        // Closed while recording: the old hotkey comes back.
        cx.on_release(|this, _| {
            if let Some(slot) = this.recording {
                hotkey::listen(slot);
            }
        })
        .detach();
        Settings {
            focus,
            tab: if PRIVACY_FIRST.swap(false, Ordering::Relaxed) { Tab::Privacy } else { Tab::General },
            recording: None,
            note: t("Click to record a new shortcut."),
            menu: None,
            icon: art::icon_sprite(64.0),
            chevron: None,
            symbols: HashMap::new(),
            dark: is_dark(window),
            accent: native::accent(),
        }
    }

    /// Asks for Full Disk Access, on a sheet of this window. macOS has no question of its own for
    /// it: a yes leads to the switch in System Settings, and to the tab here that shows how it stands.
    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let detail = t("This is needed to show you reliable search results that include all files on this Mac. macOS grants it only in System Settings.");
        let answers = [PromptButton::ok(t("Open System Settings")), PromptButton::cancel(t("Not Now"))];
        let answer = window.prompt(PromptLevel::Info, t("Vela needs Full Disk Access"), Some(detail), &answers, cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                access::open_settings(access::FULL_DISK);
                let _ = this.update(cx, |this, cx| (this.tab = Tab::Privacy, cx.notify()));
            }
        })
        .detach();
    }

    /// Ends recording with the hotkey from the settings in force.
    fn finish(&mut self, note: &'static str) {
        let Some(slot) = self.recording.take() else { return };
        self.note = match (hotkey::listen(slot), note) {
            (false, _) => t("That shortcut is not available."),
            (true, "") => t("Click to record a new shortcut."),
            (true, note) => note,
        };
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        if let Some(slot) = self.recording {
            // Every key press is the answer: make it the hotkey if it can be one.
            if let Some((code, flags)) = key_pressed() {
                let modified = flags & (1 << 17 | 1 << 18 | 1 << 19 | 1 << 20) != 0;
                match hotkey::from_event(code, flags) {
                    _ if code == 53 && !modified => self.finish(""), // Escape cancels
                    // Delete leaves the slot without a hotkey. The launcher has to have one.
                    _ if code == 51 && !modified && slot != hotkey::LAUNCHER => {
                        keep(slot, String::new());
                        self.finish("");
                    }
                    None => {} // a plain key cannot be a hotkey: keep waiting
                    Some(new) if hotkey::set(slot, &new) => {
                        keep(slot, new);
                        self.finish("");
                    }
                    Some(_) => self.finish(t("That shortcut is not available.")),
                }
            }
        } else if key == "escape" && self.menu.is_some() {
            self.menu = None;
        } else if key == "escape" || (held.platform && key == "w") {
            window.remove_window(); // there is no menu bar to provide Cmd-W
        } else {
            return;
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn set_language(&mut self, code: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if config::get().language != code {
            config::update(|config| config.language = code.into());
            lang::choose(code);
            // Every label changes, here and everywhere else.
            self.note = t("Click to record a new shortcut.");
            window.set_window_title(t("Vela Settings"));
            ui::reload(cx);
            later(cx, status_item);
        }
        cx.notify();
    }

    /// How much of getting a newer version happens unasked, as chosen from the list: the most first.
    fn set_updates(&mut self, choice: usize, _: &mut Window, cx: &mut Context<Self>) {
        let mode = update::INSTALL.saturating_sub(choice as u8);
        self.menu = None;
        if config::get().updates != mode {
            config::update(|config| config.updates = mode);
            if mode >= update::CHECK {
                self.check(cx); // what it now does unasked, it does now
            }
        }
        cx.notify();
    }

    /// Looks for a newer version now.
    fn check(&mut self, cx: &mut Context<Self>) {
        update::begin();
        ui::updating(cx, &[update::look, update::follow], false);
        cx.notify();
    }

    /// The newer versions of Vela: how much of getting one happens unasked, how it stands, and
    /// the button for what is to do next.
    fn updates(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let modes = vec![t("Install automatically"), t("Download automatically"), t("Check automatically"), t("Check manually")];
        let mode = self.dropdown(Menu::Updates, modes, (update::INSTALL - config.updates.min(update::INSTALL)) as usize, Self::set_updates, colors, cx);
        let state = update::state();
        let status: SharedString = match (state.offered(), ui::update_status(&state)) {
            (Some(version), Some(status)) if !matches!(state, update::State::Downloading(_)) => format!("{status}: Vela {version}").into(),
            (_, Some(status)) => status.into(),
            (_, None) => concat!("Vela ", env!("CARGO_PKG_VERSION")).into(),
        };
        let next = match state {
            update::State::Ready(_) => self.button("update", t("Install and Restart"), colors).on_click(|_, _, cx| ui::install(cx)),
            update::State::Found(_) => self.button("update", t("Download and Install"), colors).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                if update::claim().is_some() {
                    ui::updating(cx, &[update::download], true);
                }
                cx.notify();
            })),
            update::State::Checking | update::State::Downloading(_) => self.button("update", t("Check Now"), colors).opacity(0.4),
            _ => self.button("update", t("Check Now"), colors).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.check(cx))),
        };
        div()
            .flex()
            .flex_col()
            .items_start()
            .child(caption(t("Updates"), colors))
            .child(card(vec![row(t("New versions"), mode), row(div().text_color(colors.secondary).child(status), next)], colors))
            .child(remark(t("To look for a newer version, Vela asks GitHub which one is the latest. Nothing about you or this Mac is sent."), colors))
    }

    /// Finds out again what macOS allows Vela, without holding up the window.
    fn look(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().spawn(async { (refresh(), access::check()) }).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// A push button.
    fn button(&self, id: impl Into<ElementId>, title: impl Into<SharedString>, colors: &Palette) -> Stateful<Div> {
        let hover = colors.primary.opacity(0.14);
        div()
            .id(id)
            .h(px(24.0))
            .px(px(10.0))
            .flex()
            .flex_none()
            .items_center()
            .rounded(px(6.0))
            .bg(colors.faint)
            .border_1()
            .border_color(colors.line)
            .hover(move |style| style.bg(hover))
            .text_size(px(13.0))
            .child(title.into())
    }

    /// The button that shows a hotkey and, once clicked, takes the next key press as the new one.
    fn recorder(&self, slot: usize, colors: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let (chosen, recording) = (hotkey::chosen(slot), self.recording == Some(slot));
        let title = match (recording, chosen.is_empty()) {
            (true, _) => t("Press a shortcut…").to_string(),
            (false, true) => t("None").to_string(),
            (false, false) => hotkey::label(&chosen),
        };
        let button = self.button(("hotkey", slot), title, colors).when(chosen.is_empty() && !recording, |button| button.text_color(colors.secondary));
        button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.finish(""); // of another hotkey, should that be recording
            hotkey::clear(slot); // or pressing the current hotkey would act instead of being recorded
            (this.recording, this.note) = (Some(slot), if slot == hotkey::LAUNCHER { "" } else { t("Press ⌫ to remove the shortcut.") });
            cx.notify();
        }))
    }

    /// The switch for one of the on/off settings.
    fn switch(&self, id: &'static str, setting: Setting, cx: &mut Context<Self>) -> Stateful<Div> {
        // "Open at login" is the system's to offer, and it offers it to an app bundle only.
        let (on, usable) = (state(setting), setting != Setting::Login || LOGIN.load(Ordering::Relaxed) != 0);
        let track = if on { self.accent } else { palette(self.dark).primary.opacity(0.2) };
        let knob = div().ml(px(if on { 16.0 } else { 2.0 })).size(px(16.0)).rounded_full().bg(white()).shadow_sm();
        let switch = div().id(id).w(px(34.0)).h(px(20.0)).flex().flex_none().items_center().rounded_full().bg(track).child(knob);
        if !usable {
            return switch.opacity(0.4);
        }
        switch.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.finish(""); // a hotkey still being recorded may be one this switches off
            set(setting, !on, cx);
            cx.notify();
        }))
    }

    /// A few choices side by side, one of them chosen. `height` is that of one choice.
    fn choice(&self, id: &'static str, titles: &[&'static str], chosen: usize, height: f32, action: fn(&mut Self, usize, &mut Context<Self>), colors: &Palette, cx: &mut Context<Self>) -> Div {
        let lit = if self.dark { white().opacity(0.2) } else { white() };
        let mut row = div().flex().flex_none().p(px(2.0)).rounded(px(8.0)).bg(colors.faint).text_size(px(if height > 22.0 { 13.0 } else { 12.0 }));
        for (i, title) in titles.iter().enumerate() {
            let part = div().id((id, i)).h(px(height)).px(px(height / 2.0)).flex().items_center().rounded(px(6.0)).child(*title);
            let part = if i == chosen { part.bg(lit).shadow_sm() } else { part.text_color(colors.secondary) };
            row = row.child(part.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                action(this, i, cx);
                cx.notify();
            })));
        }
        row
    }

    /// A setting whose choices drop down in a list when it is clicked.
    fn dropdown(&mut self, menu: Menu, titles: Vec<&'static str>, chosen: usize, action: fn(&mut Self, usize, &mut Window, &mut Context<Self>), colors: &Palette, cx: &mut Context<Self>) -> Div {
        let dark = self.dark;
        if self.chevron.is_none() {
            self.chevron = art::glyph("chevron.up.chevron.down", 9.0, 12.0, dark, 0.6);
        }
        let button = self
            .button(("dropdown", menu as usize), titles.get(chosen).copied().unwrap_or_default(), colors)
            .child(div().ml(px(6.0)).size(px(12.0)).children(self.chevron.clone().map(|chevron| img(chevron).size(px(12.0)))))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.menu = if this.menu == Some(menu) { None } else { Some(menu) };
                cx.notify();
            }));
        let mut holder = div().relative().flex_none().child(button);
        if self.menu == Some(menu) {
            let accent = self.accent;
            let mut list = div()
                .absolute()
                .top(px(28.0))
                .right_0()
                .w(px(200.0))
                .py(px(5.0))
                .flex()
                .flex_col()
                .occlude()
                .rounded(px(9.0))
                .bg(colors.raised)
                .border_1()
                .border_color(colors.line)
                .shadow_lg()
                .text_size(px(13.0));
            for (i, title) in titles.into_iter().enumerate() {
                let tick = div().w(px(16.0)).flex_none().child(if i == chosen { "✓" } else { "" });
                let item = div().id(("choice", i)).mx(px(5.0)).h(px(24.0)).px(px(6.0)).flex().items_center().rounded(px(5.0)).child(tick).child(title);
                list = list.child(item.hover(move |style| style.bg(accent).text_color(white())).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        action(this, i, window, cx);
                        cx.stop_propagation();
                    }),
                ));
            }
            holder = holder.child(deferred(list));
        }
        holder
    }

    /// Shortcut, looks, and how Vela sits in the system.
    fn general(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let theme = self.choice("theme", &[t("Automatic"), t("Light"), t("Dark")], config.theme as usize, 22.0, |_, theme, cx| set_theme(theme as u8, cx), colors, cx);
        let mut languages = vec![t("System language")];
        languages.extend(lang::LANGUAGES.iter().map(|language| language.1));
        let language = lang::LANGUAGES.iter().position(|language| language.0 == config.language).map_or(0, |language| language + 1);
        let language =
            self.dropdown(Menu::Language, languages, language, |this, language, window, cx| this.set_language(if language == 0 { "" } else { lang::LANGUAGES[language - 1].0 }, window, cx), colors, cx);
        // Only something that was moved can be put back.
        let reset = self.button("reset", t("Reset position"), colors);
        let updates = update::ENABLED.then(|| self.updates(config, colors, cx));
        let reset = match config.position == config::PLACE {
            true => reset.opacity(0.4),
            false => reset.on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                ui::center(cx);
                cx.notify();
            })),
        };
        page()
            .child(div().h(px(12.0)))
            .child(card(vec![row(t("Hotkey"), self.recorder(hotkey::LAUNCHER, colors, cx))], colors))
            .child(hint(self.note, colors))
            .child(caption(t("Appearance"), colors))
            .child(card(vec![row(t("Theme"), theme), row(t("Language"), language), row(t("Compact mode"), self.switch("compact", Setting::Compact, cx))], colors))
            .child(hint(t("Shows results only once you type."), colors))
            .child(caption(t("System"), colors))
            .child(card(vec![row(t("Open at login"), self.switch("login", Setting::Login, cx)), row(t("Show icon in the menu bar"), self.switch("menu icon", Setting::MenuIcon, cx))], colors))
            .children(updates)
            .child(caption(t("Position"), colors))
            .child(card(vec![row(t("Move by dragging"), self.switch("drag", Setting::Drag, cx))], colors))
            .child(remark(t("Drag the search field to move Vela. It locks in at the edges and in the middle of the screen."), colors))
            .child(div().mt(px(12.0)).child(reset))
    }

    /// What is searched, and what is remembered about it.
    fn search(&mut self, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let forget = self.button("forget", t("Clear history"), colors).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
            index::forget();
            ui::reload(cx);
        }));
        page()
            .child(caption(t("Results"), colors))
            .child(card(vec![row(t("Search files and folders"), self.switch("files", Setting::Files, cx)), row(t("Show system commands"), self.switch("commands", Setting::Commands, cx))], colors))
            .child(caption(t("History"), colors))
            .child(card(vec![row(t("Learn from what I open"), self.switch("history", Setting::History, cx))], colors))
            .child(remark(t("Vela remembers what you open and what you typed to find it, and shows that first. ↑ in the empty search field brings back earlier searches."), colors))
            .child(div().mt(px(12.0)).child(forget))
    }

    fn clipboard(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let mut rows = vec![row(t("Keep clipboard history"), self.switch("clipboard", Setting::Clipboard, cx))];
        if config.clipboard {
            rows.push(row(t("Hotkey"), self.recorder(hotkey::CLIPBOARD, colors, cx)));
        }
        let forget = self.button("forget clips", t("Clear clipboard history"), colors).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
            clipboard::clear();
            ui::redraw(cx);
        }));
        page()
            .child(caption(t("Clipboard History"), colors))
            .child(card(rows, colors))
            .child(hint(if config.clipboard { self.note } else { "" }, colors))
            .child(remark(t("Text copied from password managers is left out. The history stays on this Mac."), colors))
            .child(div().mt(px(14.0)).child(forget))
    }

    /// The window controls, each with its shortcut.
    fn windows(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let page = page()
            .child(div().h(px(12.0)))
            .child(card(vec![row(t("Window controls"), self.switch("windows", Setting::Windows, cx))], colors))
            .child(remark(t("Arrange, minimize or close the window you are using, with a shortcut or from the search field."), colors));
        if !config.windows {
            return page;
        }
        let (dark, mut rows) = (self.dark, Vec::new());
        for (at, control) in windows::CONTROLS.iter().enumerate() {
            let symbol = self.symbols.entry(control.symbol).or_insert_with(|| art::glyph(control.symbol, 13.0, 18.0, dark, 0.75)).clone();
            let symbol = div().size(px(18.0)).flex_none().children(symbol.map(|symbol| img(symbol).size(px(18.0))));
            rows.push(row(div().flex().items_center().child(symbol).child(div().ml(px(9.0)).child(t(control.name))), self.recorder(hotkey::WINDOWS + at, colors, cx)).h(px(36.0)));
        }
        page.child(caption(t("Shortcuts"), colors)).child(card(rows, colors)).child(hint(self.note, colors))
    }

    /// What Vela may do on this Mac, and what it does with that.
    fn privacy(&mut self, config: &config::Config, colors: &Palette) -> Div {
        let heading = div()
            .flex()
            .items_center()
            .child(div().size(px(48.0)).flex_none().children(self.icon.clone().map(|icon| img(icon).size(px(48.0)))))
            .child(
                div()
                    .ml(px(12.0))
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(18.0)).font_weight(FontWeight::BOLD).child("Vela"))
                    .child(div().text_size(px(12.0)).text_color(colors.secondary).child(env!("CARGO_PKG_VERSION"))),
            );
        // Each permission: whether Vela has it, and for those only the user can give, the way to where.
        let access = |title: &'static str, id: &'static str, what: u8| match access::allowed(what) {
            true => row(title, div().text_size(px(12.0)).text_color(colors.secondary).child(t("Allowed"))),
            false => row(title, self.button(id, t("Allow…"), colors).on_click(move |_, _, _| access::open_settings(what))),
        };
        // Only pasting presses keys, and only the window controls move windows.
        let (mut rows, wanted) = (vec![access(t("Full Disk Access"), "ask disk", access::FULL_DISK)], access::wanted());
        if wanted != 0 {
            rows.push(access(t("Accessibility"), "ask keys", wanted));
        }
        let does = [
            t("Reads the names of your apps and of the panes in System Settings."),
            t("Asks Spotlight for files whose names match what you type. It opens a file only when you press Return."),
            t("Looks at the clipboard twice a second while the clipboard history is on."),
            // A release looks for newer versions of itself; a copy built from source does not even do that.
            match update::ENABLED {
                true => t("Vela connects to the internet for one thing only: to look for a newer version of itself on GitHub, and to download it. What it stores stays on this Mac: what you open, what you typed to find it and, if you keep one, your clipboard history."),
                false => t("Vela never connects to the internet. What it stores stays on this Mac: what you open, what you typed to find it and, if you keep one, your clipboard history."),
            },
        ];
        let mut list = div().w(px(WIDTH)).flex().flex_col().text_size(px(12.0)).text_color(colors.secondary);
        for text in does {
            list = list.child(div().mt(px(5.0)).w_full().flex().child(div().w(px(14.0)).flex_none().child("•")).child(div().w(px(WIDTH - 14.0)).child(text)));
        }
        let folder = self.button("folder", t("Show Vela's files in Finder"), colors).on_click(|_, _, _| {
            let folder = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&config::dir().to_string_lossy()));
            objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&folder);
        });
        page()
            .child(div().h(px(12.0)))
            .child(heading)
            .child(caption(t("Access"), colors))
            .child(card(rows, colors))
            .child(remark(t("Full Disk Access lets Vela find every file on this Mac. macOS grants it only in System Settings; Vela has to be reopened afterwards."), colors))
            .child(remark(t("Accessibility lets Vela paste a clipboard entry into the app you are using. Without it, the entry is only copied."), colors))
            .children(config.windows.then(|| remark(t("Accessibility also lets the window controls move, resize and close the window you are using. Vela never reads what a window shows."), colors)))
            .child(caption(t("What Vela does"), colors))
            .child(list)
            .child(div().mt(px(16.0)).flex().child(folder).child(self.button("quit", t("Quit Vela"), colors).ml(px(8.0)).on_click(|_, _, cx| cx.quit())))
    }
}

/// What a tab shows, from the top down.
fn page() -> Div {
    div().w(px(WIDTH)).flex().flex_col().items_start()
}

/// A setting: its name on the left, its control on the right.
fn row(title: impl IntoElement, control: impl IntoElement) -> Div {
    div().h(px(40.0)).pl(px(14.0)).pr(px(12.0)).flex().items_center().justify_between().text_size(px(13.0)).child(title).child(control)
}

/// Settings that belong together, on a card of their own with hairlines between them.
fn card(rows: Vec<Div>, colors: &Palette) -> Div {
    let mut card = div().w(px(WIDTH)).flex().flex_col().rounded(px(10.0)).bg(colors.raised).border_1().border_color(colors.line);
    for (i, row) in rows.into_iter().enumerate() {
        if i > 0 {
            card = card.child(div().mx(px(14.0)).h(px(1.0)).bg(colors.line));
        }
        card = card.child(row);
    }
    card
}

/// The name of a group of settings, above its card.
fn caption(text: &'static str, colors: &Palette) -> Div {
    div().mt(px(16.0)).mb(px(6.0)).ml(px(2.0)).text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(colors.secondary).child(text)
}

/// A sentence or two of explanation, as wide as a card.
fn remark(text: &'static str, colors: &Palette) -> Div {
    div().mt(px(6.0)).ml(px(2.0)).w(px(WIDTH - 4.0)).text_size(px(12.0)).text_color(colors.secondary).child(text)
}

/// A remark under a card.
fn hint(text: &'static str, colors: &Palette) -> Div {
    div().mt(px(6.0)).ml(px(2.0)).min_h(px(14.0)).text_size(px(11.0)).text_color(colors.secondary).child(text)
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (colors, config) = (palette(self.dark), config::get().clone());
        let chosen = TABS.iter().position(|tab| *tab == self.tab).unwrap_or(0);
        let bar = self.choice(
            "tab",
            &[t("General"), t("Search"), t("Clipboard"), t("Windows"), t("Privacy")],
            chosen,
            24.0,
            |this, tab, cx| {
                this.finish("");
                (this.tab, this.menu) = (TABS[tab], None);
                this.look(cx);
            },
            &colors,
            cx,
        );
        let page = match self.tab {
            Tab::General => self.general(&config, &colors, cx),
            Tab::Search => self.search(&colors, cx),
            Tab::Clipboard => self.clipboard(&config, &colors, cx),
            Tab::Windows => self.windows(&config, &colors, cx),
            Tab::Privacy => self.privacy(&config, &colors),
        };

        // How tall everything above came out, which is how tall the window has to be.
        let fit = canvas(
            |bounds, window, _| {
                let height = bounds.top() + px(MARGIN);
                if (window.viewport_size().height - height).abs() > px(0.5) {
                    window.resize(size(px(WIDTH + 2.0 * MARGIN), height));
                }
            },
            |_, _, _, _| (),
        )
        .h(px(0.0));

        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .bg(colors.window)
            .text_color(colors.primary)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.menu.take().is_some() {
                        cx.notify(); // a click anywhere else closes an open list
                    }
                }),
            )
            // The title bar is the window's own, to drag it by; the tabs come below it, where clicks are the content's.
            .child(div().h(px(30.0)).w_full().flex().flex_none().items_center().justify_center().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).text_color(colors.secondary).child(t("Vela Settings")))
            .child(div().h(px(40.0)).flex().flex_none().items_center().child(bar))
            .child(page)
            .child(fit)
    }
}

/// Opens the settings and asks, on them, for Full Disk Access.
pub fn ask(cx: &mut App) {
    let asked = STATE.with_borrow(|state| state.window).and_then(|window| window.update(cx, |this, window, cx| this.ask(window, cx)).ok());
    ASK.store(asked.is_none(), Ordering::Relaxed); // a window still to be opened asks once it is there
    open(cx);
}

/// Opens the settings on the tab that says what Vela may do and does.
pub fn open_privacy(cx: &mut App) {
    PRIVACY_FIRST.store(true, Ordering::Relaxed);
    let shown = STATE.with_borrow(|state| state.window).and_then(|window| window.update(cx, |this, _, cx| (this.tab = Tab::Privacy, cx.notify())).ok());
    if shown.is_some() {
        PRIVACY_FIRST.store(false, Ordering::Relaxed);
    }
    open(cx);
}

/// Opens the settings window, or brings it to the front if it is open.
pub fn open(cx: &mut App) {
    let open = STATE.with_borrow(|state| state.window).filter(|window| window.update(cx, |_, _, _| ()).is_ok());
    if open.is_some() {
        return later(cx, raise);
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(WIDTH + 2.0 * MARGIN), px(520.0)), cx))),
        titlebar: Some(TitlebarOptions { title: Some(t("Vela Settings").into()), appears_transparent: true, traffic_light_position: None }),
        focus: false,
        show: false, // until it has its size
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let Ok(window) = cx.open_window(options, |window, cx| cx.new(|cx| Settings::new(window, cx))) else { return };
    STATE.with_borrow_mut(|state| (state.window, state.native) = (Some(window), None));
    cx.spawn(async move |cx| {
        let Some(native) = window.update(cx, |_, window, _| native::view(window)).ok().flatten().and_then(|view| native::adopt(view, 0.0)) else { return };
        native.window.setMovableByWindowBackground(true);
        native::flush(&native); // lays the window out, which tells how tall it has to be
        cx.background_executor().timer(Duration::from_millis(2)).await; // GPUI resizes it a moment later
        native::flush(&native);
        STATE.with_borrow_mut(|state| state.native = Some(native.clone()));
        if native::UNSEEN.load(Ordering::Relaxed) {
            native.window.setFrameOrigin(ui::FAR);
            return native.window.orderFrontRegardless();
        }
        native.window.center();
        raise();
        if ASK.swap(false, Ordering::Relaxed) {
            let _ = window.update(cx, |this, window, cx| this.ask(window, cx));
        }
    })
    .detach();
}

/// Brings the settings window to the front and gives it the keyboard.
fn raise() {
    let (Some(native), Some(mtm)) = (STATE.with_borrow(|state| state.native.clone()), MainThreadMarker::new()) else { return };
    #[allow(deprecated)] // `activate` needs macOS 14
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    native.window.makeKeyAndOrderFront(None);
}

/// Shows a message under the hotkey of the open settings window.
pub fn note(cx: &mut App, message: &'static str) {
    if let Some(window) = STATE.with_borrow(|state| state.window) {
        let _ = window.update(cx, |this, _, cx| {
            this.note = message;
            cx.notify();
        });
    }
}

/// Screenshot hook: draws the settings window now. GPUI itself only draws windows that can be seen.
pub fn flush() {
    if let Some(native) = STATE.with_borrow(|state| state.native.clone()) {
        native::flush(&native);
    }
}

/// The number of the settings window in the window server, for screenshots.
pub fn window() -> isize {
    STATE.with_borrow(|state| state.native.as_ref().map_or(0, |native| native.window.windowNumber()))
}

/// Creates, replaces or removes the menu bar icon, according to the settings.
pub fn status_item() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let target = STATE.with_borrow_mut(|state| state.target.get_or_insert_with(|| unsafe { msg_send![Target::alloc(mtm), init] }).clone());
    let text = |text: &str| NSString::from_str(text);
    // SAFETY: NSStatusBar, NSStatusItem, NSMenu and NSMenuItem messages with the argument types of their declarations.
    unsafe {
        let bar: Retained<AnyObject> = msg_send![class!(NSStatusBar), systemStatusBar];
        if let Some(old) = STATE.with_borrow_mut(|state| state.status.take()) {
            let _: () = msg_send![&bar, removeStatusItem: &*old];
        }
        if !config::get().menu_icon {
            return;
        }
        let item: Retained<AnyObject> = msg_send![&bar, statusItemWithLength: -2.0f64]; // square
        let button: Option<Retained<AnyObject>> = msg_send![&item, button];
        if let Some(button) = button {
            match art::mark_image(18.0) {
                Some(sail) => {
                    let _: () = msg_send![&button, setImage: &*sail];
                }
                None => {
                    let _: () = msg_send![&button, setTitle: &*text("V")];
                }
            }
        }
        let allocated: Allocated<AnyObject> = msg_send![class!(NSMenu), alloc];
        let menu: Retained<AnyObject> = msg_send![allocated, initWithTitle: &*text("Vela")];
        let add = |title: &str, action: Sel, key: &str, to: &AnyObject| {
            let entry: Retained<AnyObject> = msg_send![&menu, addItemWithTitle: &*text(title), action: action, keyEquivalent: &*text(key)];
            let _: () = msg_send![&entry, setTarget: to];
        };
        add(t("Open"), sel!(launcher:), "", &target);
        if config::get().clipboard {
            add(t("Clipboard History"), sel!(clipboard:), "", &target);
        }
        add(t("Settings…"), sel!(settings:), ",", &target);
        let separator: Retained<AnyObject> = msg_send![class!(NSMenuItem), separatorItem];
        let _: () = msg_send![&menu, addItem: &*separator];
        add(t("Quit"), sel!(terminate:), "q", &NSApplication::sharedApplication(mtm));
        let _: () = msg_send![&item, setMenu: &*menu];
        STATE.with_borrow_mut(|state| state.status = Some(item));
    }
}
