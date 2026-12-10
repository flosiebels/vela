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
    App, Bounds, ClickEvent, Context, Corner, Div, ElementId, FocusHandle, FontWeight, Hsla, KeyDownEvent, MouseButton, PromptButton, PromptLevel, ScrollHandle, SharedString, Stateful,
    TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions, anchored, canvas, deferred, div, fill, img, point, px, rgb, size, transparent_black, white,
};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEventType};
use objc2_foundation::{NSObject, NSString};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

// Layout, in points.
const SIDE: f32 = 192.0; // the tabs, down the left: room for the longest name of one, "Área de transferência"
const WIDTH: f32 = 460.0; // of a card
const MARGIN: f32 = 24.0; // around a page
const TOP: f32 = 36.0; // above a page and above the tabs: the window's title bar lies there, and the clicks are its
const GAP: f32 = 20.0; // between cards
const HEIGHT: f32 = 540.0; // of the window: a page with more to it than that scrolls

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
    Appearance,
    Search,
    Clipboard,
    Windows,
    Privacy,
}

const TABS: [Tab; 6] = [Tab::General, Tab::Appearance, Tab::Search, Tab::Clipboard, Tab::Windows, Tab::Privacy];

impl Tab {
    /// Its name, and the symbol and color of its icon: a tile like those System Settings gives its pages.
    fn look(self) -> (&'static str, &'static str, u32) {
        match self {
            Tab::General => (t("General"), "gearshape.fill", 0x8e8e93),
            Tab::Appearance => (t("Appearance"), "paintbrush.fill", 0x5e5ce6),
            Tab::Search => (t("Search"), "magnifyingglass", 0x0a84ff),
            Tab::Clipboard => (t("Clipboard"), "doc.on.clipboard.fill", 0xff9500),
            Tab::Windows => (t("Windows"), "macwindow", 0x34c759),
            Tab::Privacy => (t("Privacy"), "hand.raised.fill", 0x0a84ff),
        }
    }
}

/// Set while the settings are to open on their Privacy tab.
static PRIVACY_FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set while the settings are to open with the question for Full Disk Access on them.
static ASK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub struct Settings {
    focus: FocusHandle,
    tab: Tab,
    scroll: ScrollHandle,     // how far its page is scrolled
    recording: Option<usize>, // the next key press becomes this hotkey (see `hotkey::LAUNCHER`)
    note: &'static str,       // how recording a hotkey goes, said under its card; mostly nothing
    about: usize,             // the hotkey it is about
    warn: bool,               // it says that something went wrong
    menu: Option<Menu>,       // the list that is open
    chevron: Option<Sprite>,
    symbols: HashMap<&'static str, Option<Sprite>>, // of the window controls
    tiles: HashMap<&'static str, Option<Sprite>>,   // the icons of the tabs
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
            } else if this.recording.is_some() {
                // Left while a shortcut was to be pressed: none will be now, and the one from before is in force again.
                this.finish(false);
                cx.notify();
            }
        })
        .detach();
        let own = window.window_handle().window_id();
        // Closed while recording: the old hotkey comes back. And closed at all, Vela is no longer
        // the app to be in front, unless the launcher is showing: looked at once the window is gone.
        cx.on_release(move |this, cx| {
            if let Some(slot) = this.recording {
                hotkey::listen(slot);
            }
            // What the window was drawn with goes with it, not only when the next one opens.
            STATE.with_borrow_mut(|state| {
                if state.window.is_some_and(|open| open.window_id() == own) {
                    (state.window, state.native) = (None, None);
                }
            });
            cx.spawn(async move |cx| {
                if !ui::visible() && !cx.update(showing).unwrap_or(true) {
                    native::step_back();
                }
            })
            .detach();
        })
        .detach();
        Settings {
            focus,
            tab: if PRIVACY_FIRST.swap(false, Ordering::Relaxed) { Tab::Privacy } else { Tab::General },
            scroll: ScrollHandle::new(),
            recording: None,
            note: "",
            about: hotkey::LAUNCHER,
            warn: false,
            menu: None,
            chevron: None,
            symbols: HashMap::new(),
            tiles: HashMap::new(),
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
                let _ = this.update(cx, |this, cx| this.show(Tab::Privacy, cx));
            }
        })
        .detach();
    }

    /// Turns to another page, from its top.
    fn show(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.finish(false);
        (self.tab, self.menu) = (tab, None);
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        self.look(cx);
        cx.notify();
    }

    /// Ends recording with the hotkey from the settings in force. `failed` if what was pressed cannot be one.
    fn finish(&mut self, failed: bool) {
        let Some(slot) = self.recording.take() else { return };
        self.warn = !hotkey::listen(slot) || failed;
        self.note = if self.warn { t("That shortcut is not available.") } else { "" };
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        if let Some(slot) = self.recording {
            // Every key press is the answer: make it the hotkey if it can be one.
            if let Some((code, flags)) = key_pressed() {
                let modified = flags & (1 << 17 | 1 << 18 | 1 << 19 | 1 << 20) != 0;
                match hotkey::from_event(code, flags) {
                    _ if code == 53 && !modified => self.finish(false), // Escape cancels
                    // Delete leaves the slot without a hotkey. The launcher has to have one.
                    _ if code == 51 && !modified && slot != hotkey::LAUNCHER => {
                        keep(slot, String::new());
                        self.finish(false);
                    }
                    None => {} // a plain key cannot be a hotkey: keep waiting
                    // One that another row has is not to be had, also while that row's section is switched off.
                    Some(new) if !hotkey::taken(slot, &new) && hotkey::set(slot, &new) => {
                        keep(slot, new);
                        self.finish(false);
                    }
                    Some(_) => self.finish(true),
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
            (self.note, self.warn) = ("", false);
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

    /// The newer versions of Vela: how it stands with one, with the button for what is to do
    /// next, and how much of getting one happens unasked.
    fn updates(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        use update::State;
        let modes = vec![t("Install automatically"), t("Download automatically"), t("Check automatically"), t("Check manually")];
        let chosen = (update::INSTALL - config.updates.min(update::INSTALL)) as usize;
        let about = [
            t("Vela downloads and installs them on its own, while none of its windows is open."),
            t("Vela downloads them on its own. They wait at the top of the results until you press ↵."),
            t("Vela only looks for them. One it finds waits at the top of the results, and ↵ downloads and installs it."),
            t("Vela connects to nothing until you tell it to look."),
        ][chosen];
        let mode = self.dropdown(Menu::Updates, modes, chosen, Self::set_updates, colors, cx);

        let (state, held) = (update::state(), update::held());
        let named = |text: &str, version: &str| SharedString::from(text.replace("{}", version));
        let headline = match &state {
            State::Idle => concat!("Vela ", env!("CARGO_PKG_VERSION")).into(),
            State::Checking => t("Checking…").into(),
            State::Current => named(t("Vela {} is up to date"), update::VERSION),
            State::Failed => t("GitHub did not answer").into(),
            State::Found(version) if held => named(t("Vela {} could not be downloaded"), version),
            State::Found(version) => named(t("Vela {} is available"), version),
            State::Downloading(version) => named(t("Downloading Vela {}…"), version),
            State::Ready(version) => named(t("Vela {} is ready to install"), version),
        };
        // Under it, what else there is to know: when GitHub last answered, or what Vela does next
        // without being asked, and where to read what a version brings.
        let checked = || update::checked().map(|at| named(t("Last checked: {}"), &clipboard::stamp(at)));
        let again = |from: u8| (config.updates >= from).then(|| SharedString::from(t("Vela will try again by itself.")));
        let (note, news) = match &state {
            State::Current => (checked(), update::updated().then_some(update::VERSION.to_string())),
            State::Checking => (checked(), None),
            State::Failed => (again(update::CHECK).or_else(checked), None),
            State::Found(version) if held => (again(update::DOWNLOAD).filter(|_| update::retried()), Some(version.clone())),
            State::Found(version) => (Some(named(t("You have Vela {}"), update::VERSION)), Some(version.clone())),
            State::Ready(version) => (update::due().then(|| t("Installs by itself once this window is closed.").into()), Some(version.clone())),
            State::Idle | State::Downloading(_) => (None, None),
        };
        // Side by side where both fit, and a sentence too long for the row breaks like any other.
        let mut detail = div().flex().flex_wrap().gap_x(px(6.0)).children(note.map(|note| div().min_w_0().child(note)));
        if let Some(version) = news {
            let link = div().id("news").text_color(self.accent).hover(|style| style.opacity(0.7)).child(t("What’s New"));
            detail = detail.child(link.on_click(move |_, _, _| update::open_notes(&version)));
        }
        let next = match state {
            State::Ready(_) => self.button("update", t("Install and Restart"), colors).on_click(|_, _, cx| ui::install(cx)).into_any_element(),
            State::Found(_) => self
                .button("update", t("Download and Install"), colors)
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    if update::claim().is_some() {
                        ui::updating(cx, &[update::download], true);
                    }
                    cx.notify();
                }))
                .into_any_element(),
            State::Checking => face(t("Check Now"), colors).opacity(0.4).into_any_element(), // it is doing so
            State::Downloading(_) => div().into_any_element(),
            _ => self.button("update", t("Check Now"), colors).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.check(cx))).into_any_element(),
        };
        // As tall as it gets, whatever it says: the card does not twitch while Vela looks.
        let status = detailed(headline, detail, next, colors).min_h(px(56.0));
        section(t("Updates"), card(vec![status, detailed(t("New versions"), about, mode, colors)], colors), colors)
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
        face(title, colors).id(id).hover(move |style| style.bg(hover))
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
            this.finish(false); // of another hotkey, should that be recording
            hotkey::clear(slot); // or pressing the current hotkey would act instead of being recorded
            (this.recording, this.about, this.warn) = (Some(slot), slot, false);
            this.note = if slot == hotkey::LAUNCHER { "" } else { t("Press ⌫ to remove the shortcut.") };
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
            this.finish(false); // a hotkey still being recorded may be one this switches off
            set(setting, !on, cx);
            cx.notify();
        }))
    }

    /// A few choices side by side, one of them chosen.
    fn choice(&self, id: &'static str, titles: &[&'static str], chosen: usize, action: fn(&mut Self, usize, &mut Context<Self>), colors: &Palette, cx: &mut Context<Self>) -> Div {
        let lit = if self.dark { white().opacity(0.2) } else { white() };
        let mut row = div().flex().flex_none().p(px(2.0)).rounded(px(8.0)).bg(colors.faint).text_size(px(12.0));
        for (i, title) in titles.iter().enumerate() {
            let part = div().id((id, i)).h(px(22.0)).px(px(11.0)).flex().items_center().rounded(px(6.0)).child(*title);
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
            // Under the button, its right edge on the button's; moved up as far as it takes to fit in the window.
            let fitted = anchored().anchor(Corner::TopRight).snap_to_window_with_margin(px(8.0)).child(list);
            holder = holder.child(div().absolute().top(px(28.0)).right_0().child(deferred(fitted)));
        }
        holder
    }

    /// A card, and under it how recording one of its hotkeys goes, if that is what `here` says the
    /// note is about. The note stands in the gap to whatever comes next, which is a little wider
    /// for it: nothing moves when it comes and goes.
    fn noted(&self, card: Div, here: bool, colors: &Palette) -> Div {
        let color = if self.warn { rgb(if self.dark { 0xff6961 } else { 0xd70015 }).into() } else { colors.secondary };
        let note = div().absolute().top(px(3.0)).left(px(2.0)).whitespace_nowrap().text_size(px(11.0)).text_color(color).child(if here { self.note } else { "" });
        div().flex().flex_col().child(card).child(div().relative().h(px(6.0)).child(note))
    }

    /// The launcher's hotkey, and how Vela sits in the system.
    fn general(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let mut languages = vec![t("System language")];
        languages.extend(lang::LANGUAGES.iter().map(|language| language.1));
        let language = lang::LANGUAGES.iter().position(|language| language.0 == config.language).map_or(0, |language| language + 1);
        let language =
            self.dropdown(Menu::Language, languages, language, |this, language, window, cx| this.set_language(if language == 0 { "" } else { lang::LANGUAGES[language - 1].0 }, window, cx), colors, cx);
        let updates = update::ENABLED.then(|| self.updates(config, colors, cx));
        let system = vec![row(t("Open at login"), self.switch("login", Setting::Login, cx)), row(t("Menu bar icon"), self.switch("menu icon", Setting::MenuIcon, cx)), row(t("Language"), language)];
        page()
            .child(self.noted(card(vec![row(t("Hotkey"), self.recorder(hotkey::LAUNCHER, colors, cx))], colors), self.about == hotkey::LAUNCHER, colors))
            .child(card(system, colors))
            .children(updates)
            .child(self.button("quit", t("Quit Vela"), colors).on_click(|_, _, cx| cx.quit()))
    }

    /// How the launcher looks, and where it is.
    fn appearance(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let theme = self.choice("theme", &[t("Automatic"), t("Light"), t("Dark")], config.theme as usize, |_, theme, cx| set_theme(theme as u8, cx), colors, cx);
        let layouts = div().flex().gap(px(16.0)).child(self.layout(true, config.compact, colors, cx)).child(self.layout(false, !config.compact, colors, cx));
        // Only something that was moved can be put back.
        let reset = self.button("reset", t("Reset position"), colors);
        let reset = match config.position == config::PLACE {
            true => reset.opacity(0.4),
            false => reset.on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                ui::center(cx);
                cx.notify();
            })),
        };
        let drag = detailed(t("Move by dragging"), t("Drag the search field. It snaps to the edges and the middle of the screen."), self.switch("drag", Setting::Drag, cx), colors);
        page().child(card(vec![row(t("Theme"), theme)], colors)).child(layouts).child(card(vec![drag], colors)).child(reset)
    }

    /// One of the two ways the launcher opens, as a picture of it to pick: only its search field,
    /// or with results under it from the start.
    fn layout(&self, compact: bool, chosen: bool, colors: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let (title, detail) = if compact { (t("Compact"), t("Shows results only once you type.")) } else { (t("Expanded"), t("Always shows results.")) };
        let ring = if chosen { self.accent } else { transparent_black() };
        let picture = div().h(px(124.0)).flex().items_start().justify_center().rounded(px(10.0)).bg(colors.faint).border_2().border_color(ring).child(small(!compact, colors));
        div()
            .id(("layout", compact as usize))
            .w(px((WIDTH - 16.0) / 2.0))
            .flex()
            .flex_col()
            .child(picture)
            .child(div().mt(px(8.0)).ml(px(2.0)).text_size(px(13.0)).when(chosen, |title| title.font_weight(FontWeight::MEDIUM)).child(title))
            .child(div().ml(px(2.0)).text_size(px(11.0)).text_color(colors.secondary).child(detail))
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                if state(Setting::Compact) != compact {
                    set(Setting::Compact, compact, cx);
                }
                cx.notify();
            }))
    }

    /// What is searched, and what is remembered about it.
    fn search(&mut self, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let forget = self.button("forget", t("Clear history"), colors).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
            index::forget();
            ui::reload(cx);
        }));
        let commands = format!("{}, {}, {} …", t("Sleep"), t("Restart"), t("Empty Trash"));
        let results = vec![row(t("Files and folders"), self.switch("files", Setting::Files, cx)), detailed(t("System commands"), commands, self.switch("commands", Setting::Commands, cx), colors)];
        let learn = t("Shows what you use most first. ↑ in the empty search field brings back earlier searches.");
        page().child(card(results, colors)).child(card(vec![detailed(t("Learn from what I open"), learn, self.switch("history", Setting::History, cx), colors)], colors)).child(forget)
    }

    fn clipboard(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let mut rows = vec![detailed(t("Clipboard history"), t("Keeps the last 200 texts you copied. Text from password managers is left out."), self.switch("clipboard", Setting::Clipboard, cx), colors)];
        if config.clipboard {
            rows.push(row(t("Hotkey"), self.recorder(hotkey::CLIPBOARD, colors, cx)));
        }
        let forget = self.button("forget clips", t("Clear clipboard history"), colors).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
            clipboard::clear();
            ui::redraw(cx);
        }));
        page().child(self.noted(card(rows, colors), self.about == hotkey::CLIPBOARD, colors)).child(forget)
    }

    /// The window controls, each with its shortcut.
    fn windows(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let what = t("Arrange, minimize or close the window you are using, with a shortcut or from the search field.");
        let page = page().child(card(vec![detailed(t("Window controls"), what, self.switch("windows", Setting::Windows, cx), colors)], colors));
        if !config.windows {
            return page;
        }
        let (dark, mut rows) = (self.dark, Vec::new());
        for (at, control) in windows::CONTROLS.iter().enumerate() {
            let symbol = self.symbols.entry(control.symbol).or_insert_with(|| art::glyph(control.symbol, 13.0, 18.0, dark, 0.75)).clone();
            let symbol = div().size(px(18.0)).flex_none().children(symbol.map(|symbol| img(symbol).size(px(18.0))));
            rows.push(row(div().flex().items_center().child(symbol).child(div().ml(px(9.0)).child(t(control.name))), self.recorder(hotkey::WINDOWS + at, colors, cx)).h(px(36.0)));
        }
        page.child(self.noted(card(rows, colors), self.about >= hotkey::WINDOWS, colors))
    }

    /// What macOS lets Vela do, and where everything Vela comes to know goes: out to the internet,
    /// into its folder on this Mac, or nowhere.
    fn privacy(&mut self, config: &config::Config, colors: &Palette) -> Div {
        let quiet = |text: &'static str| div().flex_none().text_size(px(12.0)).text_color(colors.secondary).child(text);
        let on = |on: bool| quiet(if on { t("On") } else { t("Off") });
        // Each permission: that Vela has it, or what it is for and the way to where only the user can give it.
        let access = |title: &'static str, id: &'static str, what: u8, why: String| match access::allowed(what) {
            true => row(title, quiet(t("Allowed"))),
            false => detailed(title, why, self.button(id, t("Allow…"), colors).on_click(move |_, _, _| access::open_settings(what)), colors),
        };
        // Only pasting presses keys, and only the window controls move windows.
        let (mut allowed, wanted) = (vec![access(t("Full Disk Access"), "ask disk", access::FULL_DISK, format!("{}. {}", t("Needed for reliable results that include all your files"), t("Reopen Vela after allowing it.")))], access::wanted());
        if wanted != 0 {
            let pasting = config.clipboard.then(|| t("Lets Vela paste a clipboard entry into the app you are using."));
            let moving = config.windows.then(|| t("Lets the window controls move, resize and close the window you are using. Vela never reads what a window shows."));
            allowed.push(access(t("Accessibility"), "ask keys", wanted, [pasting, moving].into_iter().flatten().collect::<Vec<_>>().join(" ")));
        }
        // A release looks for newer versions of itself, and that is all; a copy built from source does not even do that.
        let nothing = t("No analytics, no crash reports, no account.");
        let sent = match update::ENABLED {
            true => {
                let when = match config.updates >= update::CHECK {
                    true => t("Vela asks GitHub for the latest version when it starts and every 15 minutes, and downloads it from there."),
                    false => t("Vela asks GitHub for the latest version only when you tell it to, and downloads it from there."),
                };
                let seen = t("GitHub sees your IP address, as any website does. Nothing else about you or this Mac is sent.");
                vec![detailed(t("Updates"), format!("{when} {seen}"), div(), colors), detailed(t("Nothing else"), nothing, div(), colors)]
            }
            false => vec![detailed(t("Nothing"), format!("{} {nothing}", t("This copy of Vela never connects to the internet.")), div(), colors)],
        };
        let folder = self.button("folder", t("Show in Finder"), colors).on_click(|_, _, _| {
            let folder = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&config::dir().to_string_lossy()));
            objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&folder);
        });
        let stored = vec![
            detailed(t("Search history"), t("What you open and what you typed to find it."), on(config.history), colors),
            detailed(t("Clipboard history"), t("Keeps the last 200 texts you copied. Text from password managers is left out."), on(config.clipboard), colors),
            row(quiet("~/Library/Application Support/Vela"), folder),
        ];
        // What Vela looks at to do its work, and keeps none of.
        let read = vec![
            row(t("Apps"), quiet(t("Names and icons"))),
            row(t("Files"), quiet(t("Names and folders, from Spotlight"))),
            row(t("Clipboard"), quiet(t("Twice a second, while its history is on"))),
            row(t("Windows"), quiet(t("Position and size, never what they show"))),
        ];
        page()
            .child(section(t("Permissions"), card(allowed, colors), colors))
            .child(section(t("Sent over the internet"), card(sent, colors), colors))
            .child(section(t("Stored on this Mac"), card(stored, colors), colors))
            .child(section(t("Read on this Mac"), card(read, colors), colors))
    }
}

/// What a tab shows, from the top down.
fn page() -> Div {
    div().w(px(WIDTH)).flex().flex_col().items_start().gap(px(GAP))
}

/// A setting: its name on the left, its control on the right.
fn row(title: impl IntoElement, control: impl IntoElement) -> Div {
    div().h(px(40.0)).pl(px(14.0)).pr(px(12.0)).flex().items_center().justify_between().text_size(px(13.0)).child(title).child(control)
}

/// What a push button looks like. By itself it is one that cannot be pushed for now.
fn face(title: impl Into<SharedString>, colors: &Palette) -> Div {
    div().h(px(24.0)).px(px(10.0)).flex().flex_none().items_center().rounded(px(6.0)).bg(colors.faint).border_1().border_color(colors.line).text_size(px(13.0)).child(title.into())
}

/// A setting with a sentence under its name, for what the name alone does not say.
fn detailed(title: impl Into<SharedString>, detail: impl IntoElement, control: impl IntoElement, colors: &Palette) -> Div {
    let detail = div().mt(px(1.0)).text_size(px(12.0)).line_height(px(17.0)).text_color(colors.secondary).child(detail);
    let text = div().flex_1().min_w_0().flex().flex_col().child(div().line_height(px(18.0)).child(title.into())).child(detail);
    div().py(px(9.0)).pl(px(14.0)).pr(px(12.0)).flex().items_center().text_size(px(13.0)).child(text).child(div().ml(px(14.0)).flex_none().child(control))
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

/// A card under the name of what is on it.
fn section(title: &'static str, card: Div, colors: &Palette) -> Div {
    let title = div().mb(px(6.0)).ml(px(2.0)).text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(colors.secondary).child(title);
    div().flex().flex_col().child(title).child(card)
}

/// The launcher in small, in the colors it has: its search field, and if `expanded`, results under it.
fn small(expanded: bool, colors: &Palette) -> Div {
    let bar = |width: f32, height: f32, color: Hsla| div().w(px(width)).h(px(height)).flex_none().rounded(px(height / 2.0)).bg(color);
    let lens = div().size(px(7.0)).flex_none().rounded_full().border_1().border_color(colors.secondary);
    let field = div().h(px(20.0)).px(px(7.0)).flex().items_center().child(lens).child(bar(64.0, 4.0, colors.quiet).ml(px(6.0)));
    let window = div().mt(px(14.0)).w(px(176.0)).flex().flex_none().flex_col().rounded(px(6.0)).bg(colors.window).border_1().border_color(colors.line).shadow_md().child(field);
    if !expanded {
        return window;
    }
    // A few results, the first of them selected: an icon, a name and what kind of thing it is.
    let mut list = div().p(px(3.0)).flex().flex_col();
    for (at, (tint, name, kind)) in [(0x0a84ff, 48.0, 26.0), (0xff9500, 66.0, 26.0), (0x34c759, 40.0, 34.0), (0x8e8e93, 58.0, 26.0)].into_iter().enumerate() {
        let result = div()
            .h(px(14.0))
            .px(px(4.0))
            .flex()
            .items_center()
            .rounded(px(3.0))
            .when(at == 0, |result| result.bg(colors.faint))
            .child(div().size(px(8.0)).flex_none().rounded(px(2.0)).bg(rgb(tint)))
            .child(bar(name, 4.0, colors.primary.opacity(0.5)).ml(px(5.0)))
            .child(div().flex_1())
            .child(bar(kind, 3.0, colors.quiet));
        list = list.child(result);
    }
    let footer = div().h(px(10.0)).px(px(7.0)).flex().items_center().justify_end().child(bar(16.0, 3.0, colors.quiet)).child(bar(16.0, 3.0, colors.quiet).ml(px(5.0)));
    window.child(div().h(px(1.0)).bg(colors.line)).child(list).child(div().h(px(1.0)).bg(colors.line)).child(footer)
}

impl Render for Settings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (colors, config) = (palette(self.dark), config::get().clone());
        let page = match self.tab {
            Tab::General => self.general(&config, &colors, cx),
            Tab::Appearance => self.appearance(&config, &colors, cx),
            Tab::Search => self.search(&colors, cx),
            Tab::Clipboard => self.clipboard(&config, &colors, cx),
            Tab::Windows => self.windows(&config, &colors, cx),
            Tab::Privacy => self.privacy(&config, &colors),
        };

        // The tabs, down the left, and under them which Vela this is.
        let (lit, hover) = (colors.primary.opacity(0.1), colors.primary.opacity(0.05));
        let mut side = div().w(px(SIDE)).h_full().pt(px(TOP + 10.0)).px(px(10.0)).flex().flex_none().flex_col().bg(colors.faint.opacity(0.5)).border_r_1().border_color(colors.line).text_size(px(13.0));
        for (at, tab) in TABS.into_iter().enumerate() {
            let (title, symbol, color) = tab.look();
            let tile = self.tiles.entry(symbol).or_insert_with(|| art::tile(symbol, color, 22.0)).clone();
            let tile = div().size(px(22.0)).flex_none().children(tile.map(|tile| img(tile).size(px(22.0))));
            let item = div().id(("tab", at)).h(px(30.0)).mb(px(2.0)).px(px(6.0)).flex().flex_none().items_center().rounded(px(7.0)).child(tile).child(div().ml(px(7.0)).min_w_0().truncate().child(title));
            let item = if tab == self.tab { item.bg(lit) } else { item.hover(move |style| style.bg(hover)) };
            side = side.child(item.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show(tab, cx))));
        }
        let side = side.child(div().flex_1()).child(div().mb(px(14.0)).ml(px(8.0)).text_size(px(11.0)).text_color(colors.quiet).child(concat!("Vela ", env!("CARGO_PKG_VERSION"))));

        // The page, which scrolls if it is taller than the window, and then shows how far.
        let scrolling = div().id("page").size_full().overflow_y_scroll().track_scroll(&self.scroll).child(div().pt(px(TOP)).pb(px(MARGIN)).px(px(MARGIN)).child(page));
        let (scroll, thumb) = (self.scroll.clone(), colors.primary.opacity(0.22));
        let bar = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                // Asked while drawing: only now is it known how tall the page came out.
                let (more, view) = (f32::from(scroll.max_offset().height), f32::from(bounds.size.height));
                if more > 0.5 {
                    let length = (view * view / (view + more)).max(32.0);
                    let top = 4.0 + (view - length - 8.0) * (-f32::from(scroll.offset().y) / more).clamp(0.0, 1.0);
                    window.paint_quad(fill(Bounds::new(point(bounds.right() - px(7.0), bounds.top() + px(top)), size(px(4.0), px(length))), thumb).corner_radii(px(2.0)));
                }
            },
        )
        .absolute()
        .top_0()
        .right_0()
        .w(px(10.0))
        .h_full();

        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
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
            .child(side)
            .child(div().relative().flex_1().h_full().child(scrolling).child(bar))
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
    let shown = STATE.with_borrow(|state| state.window).and_then(|window| window.update(cx, |this, _, cx| this.show(Tab::Privacy, cx)).ok());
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
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(SIDE + WIDTH + 2.0 * MARGIN), px(HEIGHT)), cx))),
        titlebar: Some(TitlebarOptions { title: Some(t("Vela Settings").into()), appears_transparent: true, traffic_light_position: None }),
        focus: false,
        show: false, // until it is drawn
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let Ok(window) = cx.open_window(options, |window, cx| cx.new(|cx| Settings::new(window, cx))) else { return };
    STATE.with_borrow_mut(|state| (state.window, state.native) = (Some(window), None));
    cx.spawn(async move |cx| {
        let Some(native) = window.update(cx, |_, window, _| native::view(window)).ok().flatten().and_then(|view| native::adopt(view, 0.0)) else { return };
        native.window.setMovableByWindowBackground(true);
        native::flush(&native); // drawn before it is seen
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

/// Says under the launcher's hotkey, in the open settings window, that something is wrong with it.
pub fn note(cx: &mut App, message: &'static str) {
    if let Some(window) = STATE.with_borrow(|state| state.window) {
        let _ = window.update(cx, |this, _, cx| {
            (this.note, this.about, this.warn) = (message, hotkey::LAUNCHER, true);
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

/// Screenshot hook: scrolls the page of the settings window `by` points down from its top.
pub fn scroll(cx: &mut App, by: f32) {
    if let Some(window) = STATE.with_borrow(|state| state.window) {
        let _ = window.update(cx, |this, _, cx| {
            this.scroll.set_offset(point(px(0.0), px(-by)));
            cx.notify();
        });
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
