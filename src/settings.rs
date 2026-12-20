use crate::art::{self, Sprite};
use crate::lang::{self, t};
use crate::native::{self, Native, later};
use crate::ui::{self, Palette, is_dark, palette};
use crate::index::Setting;
use crate::{access, clipboard, config, hotkey, learn, update, windows};
use gpui::prelude::*;
use gpui::{
    App, Bounds, ClickEvent, Context, Corner, Div, ElementId, FocusHandle, FontWeight, Hsla, KeyDownEvent, MouseButton, ScrollHandle, SharedString, Stateful,
    TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions, anchored, canvas, deferred, div, fill, img, point, px, rgb, size, transparent_black, white,
};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSEventType, NSWorkspace};
use objc2_foundation::{NSObject, NSString};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

const SIDE: f32 = 192.0;
const WIDTH: f32 = 460.0;
const MARGIN: f32 = 24.0;
const TOP: f32 = 64.0;
const GAP: f32 = 20.0;
const HEIGHT: f32 = 580.0;

#[derive(Default)]
struct State {
    target: Option<Retained<Target>>,
    window: Option<WindowHandle<Settings>>,
    native: Option<Native>,
    status: Option<Retained<AnyObject>>,
    first_tab: Option<Tab>,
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

    impl Target {
        #[unsafe(method(launcher:))]
        fn launcher(&self, _sender: Option<&AnyObject>) {
            ui::show();
        }

        #[unsafe(method(clipboard:))]
        fn clipboard(&self, _sender: Option<&AnyObject>) {
            ui::toggle_clipboard();
        }

        #[unsafe(method(pauseClipboard:))]
        fn pause_clipboard(&self, _sender: Option<&AnyObject>) {
            ui::with_app(toggle_recording);
        }

        #[unsafe(method(settings:))]
        fn settings(&self, _sender: Option<&AnyObject>) {
            ui::with_app(open);
        }
    }
);

#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Language,
    Updates,
}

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
    fn look(self) -> (&'static str, &'static str) {
        match self {
            Tab::General => (t("settings.tab.general.title"), "gearshape"),
            Tab::Appearance => (t("settings.tab.appearance.title"), "circle.lefthalf.filled"),
            Tab::Search => (t("settings.tab.search.title"), "magnifyingglass"),
            Tab::Clipboard => (t("settings.tab.clipboard.title"), "doc.on.clipboard"),
            Tab::Windows => (t("settings.tab.windows.title"), "macwindow"),
            Tab::Privacy => (t("settings.tab.privacy.title"), "hand.raised"),
        }
    }
}

pub struct Settings {
    focus: FocusHandle,
    tab: Tab,
    scroll: ScrollHandle,
    recording: Option<usize>,
    note: &'static str,
    about: usize,
    warn: bool,
    menu: Option<Menu>,
    chevron: Option<Sprite>,
    symbols: HashMap<&'static str, Option<Sprite>>,
    logo: Option<Sprite>,
    dark: bool,
    accent: Hsla,
}

// SMAppService requires a bundle and macOS 13 or later.
fn login_item() -> Option<Retained<AnyObject>> {
    if config::test_instance() || config::preview() {
        return None;
    }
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

// Record the physical key code independently of the keyboard layout.
fn key_pressed() -> Option<(u16, usize)> {
    let event = NSApplication::sharedApplication(MainThreadMarker::new()?).currentEvent()?;
    (event.r#type() == NSEventType::KeyDown).then(|| (event.keyCode(), event.modifierFlags().0))
}

pub fn state(setting: Setting) -> bool {
    let config = config::get();
    match setting {
        Setting::Compact => config.compact,
        Setting::Files => config.files,
        Setting::Clipboard => config.clipboard,
        Setting::ClipboardSave => config.clipboard_save,
        Setting::ClipboardPaste => config.clipboard_paste,
        Setting::MenuIcon => config.menu_icon,
        Setting::Commands => config.commands,
        Setting::History => config.history,
        Setting::RememberQueries => config.remember_queries,
        Setting::Drag => config.drag,
        Setting::Windows => config.windows,
        Setting::Login => LOGIN.load(Ordering::Relaxed) == 2,
    }
}

// 0 unavailable, 1 disabled, 2 enabled.
static LOGIN: AtomicU8 = AtomicU8::new(0);

pub fn refresh_login() {
    LOGIN.store(login_item().map_or(0, |item| 1 + opens_at_login(&item) as u8), Ordering::Relaxed);
}

pub fn set(setting: Setting, on: bool, cx: &mut App) {
    match setting {
        Setting::Compact => config::update(|config| config.compact = on),
        Setting::Files => {
            config::update(|config| config.files = on);
            if on && !config::preview() {
                cx.background_executor().spawn(async {
                    if config::get().files {
                        crate::files::warm();
                    }
                }).detach();
            }
        }
        Setting::MenuIcon => config::update(|config| config.menu_icon = on),
        Setting::Commands => config::update(|config| config.commands = on),
        Setting::History => config::update(|config| config.history = on),
        Setting::RememberQueries => config::update(|config| config.remember_queries = on),
        Setting::Drag => config::update(|config| config.drag = on),
        Setting::Clipboard => {
            config::update(|config| {
                config.clipboard = on;
                config.clipboard_save = false;
                config.clipboard_paste = false;
                config.clipboard_paused = false;
            });
            if on {
                clipboard::load();
                hotkey::listen(hotkey::CLIPBOARD);
            } else {
                clipboard::clear();
                hotkey::clear(hotkey::CLIPBOARD);
            }
            crate::monitor_clipboard(cx);
        }
        Setting::ClipboardSave => {
            config::update(|config| config.clipboard_save = on && config.clipboard);
            if !on {
                clipboard::forget_saved();
            }
            // Copies made before this setting changed keep their previous scope.
            clipboard::skip_current();
        }
        Setting::ClipboardPaste => config::update(|config| config.clipboard_paste = on && config.clipboard),
        Setting::Windows => {
            config::update(|config| config.windows = on);
            hotkey::windows(on);
        }
        Setting::Login => {
            // SAFETY: both take an optional error out-pointer and return a BOOL.
            let _: Option<bool> = login_item().map(|item| unsafe {
                if on { msg_send![&item, registerAndReturnError: std::ptr::null_mut::<*mut AnyObject>()] } else { msg_send![&item, unregisterAndReturnError: std::ptr::null_mut::<*mut AnyObject>()] }
            });
            refresh_login();
        }
    }
    if setting == Setting::ClipboardPaste && on {
        cx.spawn(async move |cx| {
            cx.background_executor().spawn(async { access::look_for_keys() }).await;
            let _ = cx.update(redraw);
        }).detach();
    }
    match setting {
        Setting::Compact | Setting::ClipboardSave | Setting::ClipboardPaste | Setting::Drag => ui::redraw(cx),
        Setting::MenuIcon | Setting::Login => {}
        _ => ui::reconfigure(setting, cx),
    }
    changed(cx);
}

pub fn toggle_recording(cx: &mut App) {
    if !config::get().clipboard {
        return;
    }
    config::update(|config| config.clipboard_paused = !config.clipboard_paused);
    clipboard::skip_current();
    crate::monitor_clipboard(cx);
    ui::redraw(cx);
    changed(cx);
}

pub fn recording_action(paused: bool) -> &'static str {
    if paused { t("action.resume") } else { t("action.pause") }
}

pub fn settings_warning() -> &'static str {
    if config::read_failed() { t("settings.read_failed") } else { t("settings.save_failed") }
}

pub fn history_warning() -> &'static str {
    if clipboard::read_failed() { t("settings.clipboard.read_failed") } else { t("settings.history.disk_error") }
}

pub fn set_theme(theme: u8, cx: &mut App) {
    config::update(|config| config.theme = theme);
    later(cx, ui::theme);
    changed(cx);
}

fn changed(cx: &mut App) {
    later(cx, status_item);
    redraw(cx);
}

fn with_window(cx: &mut App, f: impl FnOnce(&mut Settings, &mut Window, &mut Context<Settings>)) -> bool {
    STATE.with_borrow(|state| state.window).is_some_and(|window| window.update(cx, f).is_ok())
}

pub fn redraw(cx: &mut App) {
    with_window(cx, |_, _, cx| cx.notify());
}

pub fn showing(cx: &mut App) -> bool {
    with_window(cx, |_, _, _| ())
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
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.look(cx);
            } else if this.recording.is_some() {
                this.finish(false);
                cx.notify();
            }
        })
        .detach();
        let own = window.window_handle().window_id();
        cx.on_release(move |this, cx| {
            if let Some(slot) = this.recording {
                hotkey::listen(slot);
            }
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
            tab: STATE.with_borrow_mut(|state| state.first_tab.take()).unwrap_or(Tab::General),
            scroll: ScrollHandle::new(),
            recording: None,
            note: "",
            about: hotkey::LAUNCHER,
            warn: false,
            menu: None,
            chevron: None,
            symbols: HashMap::new(),
            logo: art::icon_sprite(36.0),
            dark: is_dark(window),
            accent: native::accent(),
        }
    }

    fn show(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.finish(false);
        (self.tab, self.menu) = (tab, None);
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        self.look(cx);
        cx.notify();
    }

    fn finish(&mut self, failed: bool) {
        let Some(slot) = self.recording.take() else { return };
        self.warn = !hotkey::listen(slot) || failed;
        self.note = if self.warn { t("hotkey.unavailable") } else { "" };
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        if let Some(slot) = self.recording {
            if let Some((code, flags)) = key_pressed() {
                let modified = flags & (1 << 17 | 1 << 18 | 1 << 19 | 1 << 20) != 0;
                match hotkey::from_event(code, flags) {
                    _ if code == 53 && !modified => self.finish(false),
                    // The launcher must always have a shortcut.
                    _ if code == 51 && !modified && slot != hotkey::LAUNCHER => {
                        config::update(|config| config.hotkeys[slot].clear());
                        self.finish(false);
                    }
                    None => {}
                    Some(new) if !hotkey::taken(slot, &new) && hotkey::set(slot, &new) => {
                        config::update(|config| config.hotkeys[slot] = new);
                        self.finish(false);
                    }
                    Some(_) => self.finish(true),
                }
            }
        } else if key == "escape" && self.menu.is_some() {
            self.menu = None;
        } else if key == "escape" || (held.platform && key == "w") {
            window.remove_window();
        } else {
            return;
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn set_language(&mut self, choice: usize, window: &mut Window, cx: &mut Context<Self>) {
        let code = if choice == 0 { "" } else { lang::LANGUAGES[choice - 1].0 };
        if config::get().language != code {
            config::update(|config| config.language = code.into());
            lang::choose(code);
            (self.note, self.warn) = ("", false);
            window.set_window_title(t("settings.window.title"));
            ui::reload(cx);
            later(cx, status_item);
        }
        cx.notify();
    }

    fn set_updates(&mut self, choice: usize, _: &mut Window, cx: &mut Context<Self>) {
        let mode = update::INSTALL.saturating_sub(choice as u8);
        if config::get().updates != mode {
            config::update(|config| config.updates = mode);
            update::mode_changed();
            if mode >= update::CHECK {
                self.check(cx);
            }
        }
        cx.notify();
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        update::begin();
        ui::updating(cx, &[update::look, update::follow], false);
        cx.notify();
    }

    fn updates(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        use update::State;
        let modes = vec![t("updates.mode.install.title"), t("updates.mode.download.title"), t("updates.mode.check.title"), t("updates.mode.manual.title")];
        let chosen = (update::INSTALL - config.updates.min(update::INSTALL)) as usize;
        let about = [
            t("updates.mode.install.description"),
            t("updates.mode.download.description"),
            t("updates.mode.check.description"),
            t("updates.mode.manual.description"),
        ][chosen];
        let mode = self.dropdown(Menu::Updates, modes, chosen, Self::set_updates, colors, cx);

        let (state, held) = (update::state(), update::held());
        let named = |text: &str, version: &str| SharedString::from(text.replace("{}", version));
        let headline = match &state {
            State::Idle => update::LABEL.into(),
            State::Checking => t("updates.status.checking").into(),
            State::Current => named(t("updates.version.current"), update::VERSION),
            State::Failed => t("updates.github_unavailable").into(),
            State::Found(version) if held => named(t("updates.version.download_failed"), version),
            State::Found(version) => named(t("updates.version.available"), version),
            State::Downloading(version) => named(t("updates.version.downloading"), version),
            State::Ready(version) => named(t("updates.version.ready"), version),
        };
        let checked = || update::checked().map(|at| named(t("updates.last_checked"), &clipboard::DateFormat::new().stamp(at)));
        let again = |from: u8| (config.updates >= from).then(|| SharedString::from(t("updates.retry")));
        let (note, news) = match &state {
            State::Current => (checked(), update::updated().then_some(update::VERSION.to_string())),
            State::Checking => (checked(), None),
            State::Failed => (again(update::CHECK).or_else(checked), None),
            State::Found(version) if held => (again(update::DOWNLOAD).filter(|_| update::retried()), Some(version.clone())),
            State::Found(version) => (Some(named(t("updates.version.installed"), update::VERSION)), Some(version.clone())),
            State::Ready(version) => (update::due().then(|| t("updates.install_on_close").into()), Some(version.clone())),
            State::Idle | State::Downloading(_) => (None, None),
        };
        let mut detail = div().flex().flex_wrap().gap_x(px(6.0)).children(note.map(|note| div().min_w_0().child(note)));
        if let Some(version) = news {
            let link = div().id("news").text_color(self.accent).hover(|style| style.opacity(0.7)).child(t("updates.action.whats_new"));
            detail = detail.child(link.on_click(move |_, _, _| update::open_notes(&version)));
        }
        let next = match state {
            State::Ready(_) => self.button("update", t("updates.action.install"), colors).on_click(|_, _, cx| ui::install(cx)).into_any_element(),
            State::Found(_) => self
                .button("update", t("updates.action.download"), colors)
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    if update::claim() {
                        ui::updating(cx, &[update::download], true);
                    }
                    cx.notify();
                }))
                .into_any_element(),
            State::Checking => face(t("updates.action.check"), colors).opacity(0.4).into_any_element(),
            State::Downloading(_) => div().into_any_element(),
            _ => self.button("update", t("updates.action.check"), colors).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.check(cx))).into_any_element(),
        };
        // Reserve height so the card stays put during checks.
        let status = detailed(headline, detail, next, colors).min_h(px(56.0));
        section(t("updates.title"), card(vec![status, detailed(t("updates.mode.title"), about, mode, colors)], colors), colors)
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        let tab = self.tab;
        if config::preview() || !matches!(tab, Tab::General | Tab::Clipboard | Tab::Privacy) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().spawn(async move {
                if tab == Tab::General {
                    refresh_login();
                } else {
                    access::look_for_keys();
                    if tab == Tab::Privacy && config::get().windows {
                        access::look_for_windows();
                    }
                }
            }).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn button(&self, id: impl Into<ElementId>, title: impl Into<SharedString>, colors: &Palette) -> Stateful<Div> {
        let hover = colors.primary.opacity(0.14);
        face(title, colors).id(id).hover(move |style| style.bg(hover))
    }

    fn recorder(&self, slot: usize, colors: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let (chosen, recording) = (hotkey::chosen(slot), self.recording == Some(slot));
        if slot == hotkey::LAUNCHER && config::test_instance() {
            return face(hotkey::label(&chosen), colors).id(("hotkey", slot));
        }
        let title = match (recording, chosen.is_empty()) {
            (true, _) => t("hotkey.record").to_string(),
            (false, true) => t("hotkey.none").to_string(),
            (false, false) => hotkey::label(&chosen),
        };
        let button = self.button(("hotkey", slot), title, colors)
            .when(chosen.is_empty() && !recording, |button| button.text_color(colors.secondary))
            .when(recording, |button| button.border_color(colors.highlight).bg(colors.selection));
        button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.finish(false);
            hotkey::clear(slot);
            (this.recording, this.about, this.warn) = (Some(slot), slot, false);
            this.note = if slot == hotkey::LAUNCHER { "" } else { t("hotkey.remove") };
            cx.notify();
        }))
    }

    fn switch(&self, id: &'static str, setting: Setting, cx: &mut Context<Self>) -> Stateful<Div> {
        let (on, usable) = (state(setting), setting != Setting::Login || LOGIN.load(Ordering::Relaxed) != 0);
        let track = if on { self.accent } else if self.dark { white().opacity(0.2) } else { gpui::black().opacity(0.2) };
        let knob = div().ml(px(if on { 16.0 } else { 2.0 })).size(px(16.0)).rounded_full().bg(white()).shadow_sm();
        let switch = div().id(id).w(px(34.0)).h(px(20.0)).flex().flex_none().items_center().rounded_full().bg(track).child(knob);
        if !usable {
            return switch.opacity(0.4);
        }
        switch.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.finish(false);
            set(setting, !on, cx);
            cx.notify();
        }))
    }

    fn themes(&self, chosen: u8, widgets: bool, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let lit = if self.dark { white().opacity(0.2) } else { white() };
        let mut row = div().flex().flex_none().p(px(2.0)).rounded(px(8.0)).bg(colors.faint).text_size(px(12.0));
        let (id, titles) = if widgets {
            ("widget theme", [t("widget.live"), t("widget.glass"), t("widget.minimal")])
        } else {
            ("theme", [t("theme.automatic"), t("theme.light"), t("theme.dark")])
        };
        for (i, title) in titles.into_iter().enumerate() {
            let part = div().id((id, i)).cursor_pointer().h(px(22.0)).px(px(11.0)).flex().items_center().rounded(px(6.0)).child(title);
            let part = if i == chosen as usize { part.bg(lit).shadow_sm() } else { part.text_color(colors.secondary) };
            row = row.child(part.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                if widgets {
                    config::update(|c| c.widget_theme = config::WidgetTheme::ALL[i]);
                    ui::redraw(cx);
                } else {
                    set_theme(i as u8, cx);
                }
                cx.notify();
            })));
        }
        row
    }

    fn accents(&self, chosen: Option<config::WidgetAccent>, colors: &Palette, cx: &mut Context<Self>) -> Div {
        use config::WidgetAccent::*;
        let set = |i, cx: &mut Context<Self>| {
            config::update(|c| c.widget_accent = i);
            ui::redraw(cx);
            cx.notify();
        };
        let auto = self.button("widget default", t("theme.automatic"), colors)
            .when(chosen.is_none(), |d| d.bg(colors.selection).text_color(colors.highlight))
            .on_click(cx.listener(move |_, _, _, cx| set(None, cx)));
        let mut choices = div().flex().items_center().gap(px(5.0)).child(auto);
        for (i, &(_, light, dark)) in config::ACCENTS.iter().enumerate() {
            let color = rgb(if self.dark { dark } else { light });
            let swatch = div().id(("accent", i)).cursor_pointer().size(px(24.0)).rounded_full().p(px(2.0))
                .border_2().border_color(if chosen == Some(Preset(i)) { color.into() } else { transparent_black() })
                .child(div().size_full().rounded_full().bg(color))
                .on_click(cx.listener(move |_, _, _, cx| set(Some(Preset(i)), cx)));
            choices = choices.child(swatch);
        }
        if let Some(Custom(value)) = chosen {
            choices = choices.child(div().size(px(24.0)).rounded_full().p(px(2.0))
                .border_2().border_color(crate::color::readable(value, self.dark))
                .child(div().size_full().rounded_full().border_1().border_color(colors.line).bg(rgb(value))));
        }
        choices
    }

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
                        this.menu = None;
                        action(this, i, window, cx);
                        cx.stop_propagation();
                    }),
                ));
            }
            let fitted = anchored().anchor(Corner::TopRight).snap_to_window_with_margin(px(8.0)).child(list);
            holder = holder.child(div().absolute().top(px(28.0)).right_0().child(deferred(fitted)));
        }
        holder
    }

    fn noted(&self, card: Div, here: bool, colors: &Palette) -> Div {
        let color = if self.warn { colors.warning } else { colors.secondary };
        let note = div().absolute().top(px(3.0)).left(px(2.0)).whitespace_nowrap().text_size(px(11.0)).text_color(color).child(if here { self.note } else { "" });
        div().flex().flex_col().child(card).child(div().relative().h(px(6.0)).child(note))
    }

    fn general(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let languages = std::iter::once(t("settings.general.system_language")).chain(lang::LANGUAGES.iter().map(|language| language.1)).collect();
        let language = lang::LANGUAGES.iter().position(|language| language.0 == config.language).map_or(0, |language| language + 1);
        let language = self.dropdown(Menu::Language, languages, language, Self::set_language, colors, cx);
        let updates = update::enabled().then(|| self.updates(config, colors, cx));
        let system = vec![row(t("settings.general.open_at_login"), self.switch("login", Setting::Login, cx)), row(t("settings.general.menu_bar_icon"), self.switch("menu icon", Setting::MenuIcon, cx)), row(t("settings.general.language"), language)];
        page()
            .child(self.noted(card(vec![row(t("hotkey.title"), self.recorder(hotkey::LAUNCHER, colors, cx))], colors), self.about == hotkey::LAUNCHER, colors))
            .child(card(system, colors))
            .children(updates)
            .child(self.button("quit", t("settings.general.quit"), colors).on_click(|_, _, cx| cx.quit()))
    }

    fn appearance(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let theme = self.themes(config.theme, false, colors, cx);
        let style = self.themes(config.widget_theme as u8, true, colors, cx);
        let accent = self.accents(config.widget_accent, colors, cx);
        let widgets = card(vec![row(t("widget.title"), style), row(t("widget.accent"), accent)], colors);
        let layouts = div().flex().gap(px(16.0)).child(self.layout(true, config.compact, colors, cx)).child(self.layout(false, !config.compact, colors, cx));
        let reset = self.button("reset", t("settings.appearance.reset_position"), colors);
        let reset = match config.position == config::PLACE {
            true => reset.opacity(0.4),
            false => reset.on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                ui::center(cx);
                cx.notify();
            })),
        };
        let drag = detailed(t("settings.appearance.drag.title"), t("settings.appearance.drag.description"), self.switch("drag", Setting::Drag, cx), colors);
        page().child(card(vec![row(t("theme.title"), theme)], colors)).child(layouts).child(widgets).child(card(vec![drag], colors)).child(reset)
    }

    fn layout(&self, compact: bool, chosen: bool, colors: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let (title, detail) = if compact { (t("settings.appearance.compact.title"), t("settings.appearance.compact.description")) } else { (t("settings.appearance.expanded.title"), t("settings.appearance.expanded.description")) };
        let ring = if chosen { self.accent } else { transparent_black() };
        let picture = div().h(px(124.0)).flex().items_center().justify_center().rounded(px(13.0)).bg(if chosen { colors.selection } else { colors.faint }).border_2().border_color(ring).child(small(!compact, colors));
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

    fn search(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let forget = self.button("forget", t("settings.search.clear_history"), colors).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
            learn::forget();
            ui::reconfigure(Setting::History, cx);
            cx.notify();
        }));
        let commands = format!("{}, {}, {} …", t("command.system.sleep"), t("command.system.restart"), t("command.system.empty_trash"));
        let files = self.switch("files", Setting::Files, cx);
        let files = if config.files {
            detailed(t("settings.search.files"), t("settings.search.files.description"), files, colors)
        } else {
            row(t("settings.search.files"), files)
        };
        let results = vec![files, detailed(t("settings.search.system_commands"), commands, self.switch("commands", Setting::Commands, cx), colors)];
        let detail = if config.history { t("settings.search.learn.description") } else { t("settings.search.learn.paused") };
        let mut history = vec![detailed(t("settings.search.learn.title"), detail, self.switch("history", Setting::History, cx), colors)];
        if config.history {
            history.push(detailed(t("settings.search.queries.title"), t("settings.search.queries.description"), self.switch("remember queries", Setting::RememberQueries, cx), colors));
        }
        page().child(card(results, colors)).child(card(history, colors)).child(forget)
            .when(learn::disk_error(), |page| page.child(div().text_size(px(13.0)).text_color(colors.warning).child(t("settings.history.disk_error"))))
    }

    fn clipboard(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let mut rows = vec![detailed(t("settings.clipboard.history.title"), t("settings.clipboard.history.description"), self.switch("clipboard", Setting::Clipboard, cx), colors)];
        if config.clipboard {
            rows.push(row(t("hotkey.title"), self.recorder(hotkey::CLIPBOARD, colors, cx)));
            let detail = if clipboard::read_failed() {
                history_warning()
            } else if config.clipboard_save {
                t("settings.clipboard.save.description")
            } else {
                t("settings.clipboard.memory.description")
            };
            rows.push(detailed(t("settings.clipboard.save.title"), detail, self.switch("save clips", Setting::ClipboardSave, cx), colors));
            let needs_access = config.clipboard_paste && !access::allowed(access::KEYS);
            let detail = if needs_access { t("settings.clipboard.paste.description") } else { t("settings.clipboard.paste.behavior") };
            let paste = div().flex().gap(px(10.0)).items_center()
                .when(needs_access, |row| row.child(self.button("paste access", t("settings.tab.privacy.title"), colors)
                    .on_click(cx.listener(|this, _, _, cx| this.show(Tab::Privacy, cx)))))
                .child(self.switch("paste", Setting::ClipboardPaste, cx));
            rows.push(detailed(t("settings.clipboard.paste.title"), detail, paste, colors));
        }
        let mut page = page().child(self.noted(card(rows, colors), self.about == hotkey::CLIPBOARD, colors));
        if config.clipboard || clipboard::disk_error() {
            let mut actions = div().flex().flex_wrap().gap(px(10.0));
            if config.clipboard {
                let pause = self.button("pause", recording_action(config.clipboard_paused), colors)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        toggle_recording(cx);
                        cx.notify();
                    }));
                actions = actions.child(pause);
            }
            let forget = self.button("forget clips", t("settings.clipboard.clear_history"), colors).on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                clipboard::clear();
                later(cx, || ui::clipboard_changed(None));
                cx.notify();
            }));
            page = page.child(actions.child(forget));
        }
        page
            .when(config.clipboard_paused, |page| page.child(div().text_size(px(13.0)).text_color(colors.secondary).child(t("launcher.clipboard.paused"))))
            .when(clipboard::disk_error() && !(config.clipboard && clipboard::read_failed()), |page| page.child(div().text_size(px(13.0)).text_color(colors.warning).child(history_warning())))
    }

    fn windows(&mut self, config: &config::Config, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let what = t("settings.windows.controls.description");
        let page = page().child(card(vec![detailed(t("settings.windows.controls.title"), what, self.switch("windows", Setting::Windows, cx), colors)], colors));
        if !config.windows {
            return page;
        }
        let (dark, mut rows) = (self.dark, Vec::new());
        for (at, control) in windows::CONTROLS.iter().enumerate() {
            let symbol = self.symbols.entry(control.symbol).or_insert_with(|| art::glyph(control.symbol, 13.0, 18.0, dark, 0.75)).clone();
            let symbol = div().size(px(18.0)).flex_none().children(symbol.map(|symbol| img(symbol).size(px(18.0))));
            rows.push(row(div().flex().items_center().child(symbol).child(div().ml(px(9.0)).child(t(control.key))), self.recorder(hotkey::WINDOWS + at, colors, cx)).h(px(36.0)));
        }
        page.child(self.noted(card(rows, colors), self.about >= hotkey::WINDOWS, colors))
    }

    fn privacy(&mut self, config: &config::Config, colors: &Palette) -> Div {
        let quiet = |text: &'static str| div().flex_none().text_size(px(12.0)).text_color(colors.secondary).child(text);
        let status = |title: &'static str, detail: &'static str| row(title, quiet(detail)).h(px(32.0));
        let learning_state = |enabled: bool| if !enabled { t("state.off") } else if config.history { t("state.on") } else { t("state.paused") };
        let (mut allowed, wanted) = (Vec::new(), access::wanted());
        if config.files {
            let disk = self.button("disk settings", t("action.open_system_settings"), colors)
                .on_click(|_, _, _| access::disk_settings());
            allowed.push(detailed(t("permission.disk.title"), t("permission.disk.description"), disk, colors));
        }
        if wanted != 0 {
            let title = t("permission.accessibility.title");
            if access::allowed(wanted) {
                allowed.push(row(title, quiet(t("permission.allowed"))));
            } else {
                let pasting = config.clipboard_paste.then(|| t("permission.accessibility.paste"));
                let moving = config.windows.then(|| t("permission.accessibility.windows"));
                let detail = [pasting, moving].into_iter().flatten().collect::<Vec<_>>().join(" ");
                let request = self.button("ask keys", t("permission.allow"), colors)
                    .on_click(|_, _, _| access::request_accessibility());
                allowed.push(detailed(title, detail, request, colors));
            }
        }
        let nothing = t("settings.privacy.sent.no_analytics");
        let mut sent = match update::enabled() {
            true => {
                let when = match config.updates >= update::CHECK {
                    true => t("settings.privacy.sent.automatic_updates"),
                    false => t("settings.privacy.sent.manual_updates"),
                };
                let seen = t("settings.privacy.sent.github");
                vec![detailed(t("updates.title"), format!("{when} {seen}"), div(), colors)]
            }
            false => Vec::new(),
        };
        sent.push(detailed(t("widget.title"), t("widget.privacy"), div(), colors));
        sent.push(detailed(t("settings.privacy.sent.nothing_else"), nothing, div(), colors));
        let folder = self.button("folder", t("action.show_in_finder"), colors).on_click(|_, _, _| {
            if config::preview() {
                return;
            }
            let folder = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&config::dir().to_string_lossy()));
            objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&folder);
        });
        let storage = if !config.clipboard {
            t("state.off")
        } else if config.clipboard_save && !clipboard::read_failed() {
            t("settings.privacy.clipboard.disk")
        } else {
            t("settings.privacy.clipboard.memory")
        };
        let recording = if !config.clipboard { t("state.off") } else if config.clipboard_paused { t("state.paused") } else { t("settings.privacy.read.clipboard.description") };
        let learning = if config.history { t("settings.privacy.search_history.description") } else { t("settings.search.learn.paused") };
        let stored = vec![
            detailed(t("settings.privacy.search_history.title"), learning, quiet(learning_state(true)), colors),
            status(t("settings.search.queries.title"), learning_state(config.remember_queries)),
            status(t("settings.clipboard.history.title"), storage),
            row(quiet(if config::test_instance() { "~/Library/Application Support/Vela Test" } else { "~/Library/Application Support/Vela" }), folder),
        ];
        let read = vec![
            status(t("settings.privacy.read.apps.title"), t("settings.privacy.read.apps.description")),
            status(t("settings.privacy.read.files.title"), if config.files { t("settings.privacy.read.files.description") } else { t("state.off") }),
            status(t("settings.privacy.read.clipboard.title"), recording),
            status(t("windows.title"), if config.windows { t("settings.privacy.read.windows.description") } else { t("state.off") }),
        ];
        page()
            .children((!allowed.is_empty()).then(|| section(t("settings.privacy.permissions.title"), card(allowed, colors), colors)))
            .child(section(t("settings.privacy.sent.title"), card(sent, colors), colors))
            .child(section(t("settings.privacy.stored.title"), card(stored, colors), colors))
            .when(learn::disk_error() || clipboard::disk_error(), |page| page.child(div().text_size(px(13.0)).text_color(colors.warning).child(history_warning())))
            .child(section(t("settings.privacy.read.title"), card(read, colors), colors))
    }
}

fn page() -> Div {
    div().w(px(WIDTH)).flex().flex_col().items_start().gap(px(GAP))
}

fn line() -> Div {
    div().pl(px(14.0)).pr(px(12.0)).flex().items_center().text_size(px(13.0))
}

fn row(title: impl IntoElement, control: impl IntoElement) -> Div {
    line().h(px(44.0)).justify_between().child(title).child(control)
}

fn face(title: impl Into<SharedString>, colors: &Palette) -> Div {
    div().h(px(26.0)).px(px(10.0)).flex().flex_none().items_center().rounded(px(8.0)).bg(colors.faint).border_1().border_color(colors.line).text_size(px(13.0)).child(title.into())
}

fn detailed(title: impl Into<SharedString>, detail: impl IntoElement, control: impl IntoElement, colors: &Palette) -> Div {
    let detail = div().mt(px(1.0)).text_size(px(12.0)).line_height(px(17.0)).text_color(colors.secondary).child(detail);
    let text = div().flex_1().min_w_0().flex().flex_col().child(div().line_height(px(18.0)).child(title.into())).child(detail);
    line().py(px(9.0)).child(text).child(div().ml(px(14.0)).flex_none().child(control))
}

fn card(rows: Vec<Div>, colors: &Palette) -> Div {
    let mut card = div().w(px(WIDTH)).flex().flex_col().rounded(px(13.0)).bg(colors.raised).border_1().border_color(colors.line);
    for (i, row) in rows.into_iter().enumerate() {
        if i > 0 {
            card = card.child(div().mx(px(14.0)).h(px(1.0)).bg(colors.line));
        }
        card = card.child(row);
    }
    card
}

fn section(title: &'static str, card: Div, colors: &Palette) -> Div {
    let title = div().mb(px(6.0)).ml(px(2.0)).text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(colors.secondary).child(title);
    div().flex().flex_col().child(title).child(card)
}

fn small(expanded: bool, colors: &Palette) -> Div {
    let bar = |width: f32, height: f32, color: Hsla| div().w(px(width)).h(px(height)).flex_none().rounded(px(height / 2.0)).bg(color);
    let lens = div().size(px(7.0)).flex_none().rounded_full().border_1().border_color(colors.secondary);
    let field = div().h(px(20.0)).px(px(7.0)).flex().items_center().child(lens).child(bar(64.0, 4.0, colors.quiet).ml(px(6.0)));
    let window = div().w(px(176.0)).flex().flex_none().flex_col().rounded(px(6.0)).bg(colors.glass).border_1().border_color(colors.line).shadow_md().child(field);
    if !expanded {
        return window;
    }
    let mut list = div().p(px(3.0)).flex().flex_col();
    for (at, (tint, name, kind)) in [(0x0a84ff, 48.0, 26.0), (0xff9500, 66.0, 26.0), (0x34c759, 40.0, 34.0), (0x8e8e93, 58.0, 26.0)].into_iter().enumerate() {
        let result = div()
            .h(px(14.0))
            .px(px(4.0))
            .flex()
            .items_center()
            .rounded(px(3.0))
            .when(at == 0, |result| result.bg(colors.primary.opacity(0.1)))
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
        let solid = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency();
        let (colors, config) = (palette(self.dark, self.accent, solid), config::get().clone());
        let page = match self.tab {
            Tab::General => self.general(&config, &colors, cx),
            Tab::Appearance => self.appearance(&config, &colors, cx),
            Tab::Search => self.search(&config, &colors, cx),
            Tab::Clipboard => self.clipboard(&config, &colors, cx),
            Tab::Windows => self.windows(&config, &colors, cx),
            Tab::Privacy => self.privacy(&config, &colors),
        };

        let (dark, hover) = (self.dark, colors.faint);
        let brand = div().flex().items_center().ml(px(4.0)).mb(px(20.0)).gap(px(8.0))
            .children(self.logo.clone().map(|logo| img(logo).size(px(36.0))))
            .child(div().text_size(px(17.0)).font_weight(FontWeight::SEMIBOLD).child(config::name()));
        let mut side = div().w(px(SIDE)).h_full().pt(px(44.0)).px(px(12.0)).flex().flex_none().flex_col().bg(colors.glass)
            .border_r_1().border_color(colors.line).text_size(px(13.0)).child(brand);
        for (at, tab) in TABS.into_iter().enumerate() {
            let (title, symbol) = tab.look();
            let icon = self.symbols.entry(symbol).or_insert_with(|| art::glyph(symbol, 14.0, 20.0, dark, 0.82)).clone();
            let icon = div().size(px(20.0)).flex_none().children(icon.map(|icon| img(icon).size(px(20.0))));
            let label = div().ml(px(8.0)).flex_1().min_w_0().line_height(px(16.0)).child(title);
            let item = div().id(("tab", at)).min_h(px(36.0)).mb(px(3.0)).px(px(9.0)).py(px(4.0)).flex().flex_none().items_center().rounded(px(10.0)).child(icon).child(label);
            let item = if tab == self.tab { item.bg(colors.selection).font_weight(FontWeight::SEMIBOLD) } else { item.hover(move |style| style.bg(hover)) };
            side = side.child(item.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show(tab, cx))));
        }
        let side = side.child(div().flex_1()).child(div().mb(px(14.0)).ml(px(8.0)).text_size(px(11.0)).text_color(colors.quiet).child(update::LABEL));

        let title = div().h(px(TOP)).flex_none().pl(px(MARGIN)).pt(px(12.0)).flex().items_center().text_size(px(17.0)).font_weight(FontWeight::SEMIBOLD).child(self.tab.look().0);
        let content = div().pb(px(MARGIN)).px(px(MARGIN))
            .when(config::save_failed(), |body| body.child(div().mb(px(12.0)).text_size(px(13.0)).text_color(colors.warning).child(settings_warning())))
            .child(page);
        let scrolling = div().id("page").size_full().overflow_y_scroll().track_scroll(&self.scroll).child(content);
        let (scroll, thumb) = (self.scroll.clone(), colors.primary.opacity(0.22));
        let bar = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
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
            .text_color(colors.primary)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.menu.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(side)
            .child(div().flex().flex_col().flex_1().h_full().bg(colors.window).child(title).child(div().relative().flex_1().min_h_0().child(scrolling).child(bar)))
    }
}

fn open_tab(tab: Tab, cx: &mut App) {
    if !with_window(cx, |this, _, cx| this.show(tab, cx)) {
        STATE.with_borrow_mut(|state| state.first_tab = Some(tab));
    }
    open(cx);
}

pub fn open_privacy(cx: &mut App) {
    open_tab(Tab::Privacy, cx);
}

pub fn open_clipboard(cx: &mut App) {
    open_tab(Tab::Clipboard, cx);
}

pub fn open(cx: &mut App) {
    if showing(cx) {
        return later(cx, raise);
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(SIDE + WIDTH + 2.0 * MARGIN), px(HEIGHT)), cx))),
        titlebar: Some(TitlebarOptions { title: Some(t("settings.window.title").into()), appears_transparent: true, traffic_light_position: None }),
        window_background: WindowBackgroundAppearance::Transparent,
        focus: false,
        show: false,
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let Ok(window) = cx.open_window(options, |window, cx| cx.new(|cx| Settings::new(window, cx))) else { return };
    STATE.with_borrow_mut(|state| (state.window, state.native) = (Some(window), None));
    cx.spawn(async move |cx| {
        let Some(native) = window.update(cx, |_, window, _| native::view(window)).ok().flatten().and_then(|view| native::adopt(view, 0.0)) else { return };
        native.window.setMovableByWindowBackground(true);
        native::flush(&native);
        STATE.with_borrow_mut(|state| state.native = Some(native.clone()));
        if native::UNSEEN.load(Ordering::Relaxed) {
            native.window.setFrameOrigin(ui::FAR);
            return native.window.orderFrontRegardless();
        }
        native.window.center();
        raise();
    })
    .detach();
}

fn raise() {
    let (Some(native), Some(mtm)) = (STATE.with_borrow(|state| state.native.clone()), MainThreadMarker::new()) else { return };
    #[allow(deprecated)] // `activate` needs macOS 14
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    native.window.makeKeyAndOrderFront(None);
}

pub fn note(cx: &mut App, message: &'static str) {
    with_window(cx, |this, _, cx| {
        (this.note, this.about, this.warn) = (message, hotkey::LAUNCHER, true);
        cx.notify();
    });
}

pub fn flush() {
    if let Some(native) = STATE.with_borrow(|state| state.native.clone()) {
        native::flush(&native);
    }
}

pub fn scroll(cx: &mut App, by: f32) {
    with_window(cx, |this, _, cx| {
        this.scroll.set_offset(point(px(0.0), px(-by)));
        cx.notify();
    });
}

pub fn window() -> isize {
    STATE.with_borrow(|state| state.native.as_ref().map_or(0, |native| native.window.windowNumber()))
}

pub fn status_item() {
    if config::preview() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else { return };
    let target = STATE.with_borrow_mut(|state| state.target.get_or_insert_with(|| unsafe { msg_send![Target::alloc(mtm), init] }).clone());
    let text = NSString::from_str;
    // SAFETY: NSStatusBar, NSStatusItem, NSMenu and NSMenuItem messages with the argument types of their declarations.
    unsafe {
        let bar: Retained<AnyObject> = msg_send![class!(NSStatusBar), systemStatusBar];
        if let Some(old) = STATE.with_borrow_mut(|state| state.status.take()) {
            let _: () = msg_send![&bar, removeStatusItem: &*old];
        }
        if !config::get().menu_icon {
            return;
        }
        let item: Retained<AnyObject> = msg_send![&bar, statusItemWithLength: -2.0f64];
        let button: Option<Retained<AnyObject>> = msg_send![&item, button];
        if let Some(button) = button {
            let name = text(config::name());
            let _: () = msg_send![&button, setToolTip: &*name];
            let _: () = msg_send![&button, setAccessibilityLabel: &*name];
            if let Some(sail) = art::mark_image(18.0, config::test_instance()) {
                let _: () = msg_send![&button, setImage: &*sail];
            } else {
                let _: () = msg_send![&button, setTitle: &*text(if config::test_instance() { "Ⓥ" } else { "V" })];
            }
        }
        let allocated: Allocated<AnyObject> = msg_send![class!(NSMenu), alloc];
        let menu: Retained<AnyObject> = msg_send![allocated, initWithTitle: &*text("Vela")];
        let add = |title: &str, action: Sel, key: &str, to: &AnyObject| {
            let entry: Retained<AnyObject> = msg_send![&menu, addItemWithTitle: &*text(title), action: action, keyEquivalent: &*text(key)];
            let _: () = msg_send![&entry, setTarget: to];
        };
        add(t("action.open"), sel!(launcher:), "", &target);
        if config::get().clipboard {
            add(t("command.clipboard_history"), sel!(clipboard:), "", &target);
            let action = if config::get().clipboard_paused { t("menu.resume_clipboard") } else { t("menu.pause_clipboard") };
            add(action, sel!(pauseClipboard:), "", &target);
        }
        add(t("menu.settings"), sel!(settings:), ",", &target);
        let separator: Retained<AnyObject> = msg_send![class!(NSMenuItem), separatorItem];
        let _: () = msg_send![&menu, addItem: &*separator];
        add(t("command.quit"), sel!(terminate:), "q", &NSApplication::sharedApplication(mtm));
        let _: () = msg_send![&item, setMenu: &*menu];
        STATE.with_borrow_mut(|state| state.status = Some(item));
    }
}
