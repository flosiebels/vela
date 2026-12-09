//! The settings window and the menu bar icon, both made of stock AppKit
//! controls. Neither exists until it is needed, so they cost nothing at launch.

use crate::lang::{self, t};
use crate::{config, hotkey, index, ui};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSBackingStoreType, NSEvent, NSEventModifierFlags, NSEventType, NSView, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSArray, NSObject, NSPoint, NSRect, NSSize, NSString};
use std::cell::RefCell;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

/// The controls whose state is read back.
#[derive(Clone)]
struct Controls {
    hotkey: Retained<NSView>,
    note: Retained<NSView>,
    theme: Retained<NSView>,
    language: Retained<NSView>,
    login: Retained<NSView>,
    menu_icon: Retained<NSView>,
    commands: Retained<NSView>,
    history: Retained<NSView>,
}

#[derive(Default)]
struct State {
    target: Option<Retained<Target>>,
    window: Option<Retained<Window>>,
    controls: Option<Controls>,
    status: Option<Retained<AnyObject>>, // the NSStatusItem
    recording: bool,                     // the next key press becomes the hotkey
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

    /// Where every control and menu item sends its action.
    impl Target {
        #[unsafe(method(record:))]
        fn record(&self, _sender: Option<&AnyObject>) {
            hotkey::clear(); // or pressing the current hotkey would open Vela instead
            STATE.with_borrow_mut(|state| state.recording = true);
            show_hotkey(t("Press a shortcut…"), "");
        }

        #[unsafe(method(changed:))]
        fn changed(&self, _sender: Option<&AnyObject>) {
            apply();
        }

        #[unsafe(method(forget:))]
        fn forget(&self, _sender: Option<&AnyObject>) {
            index::forget();
            ui::reload();
        }

        #[unsafe(method(rebuild))]
        fn rebuild(&self) {
            open();
        }

        #[unsafe(method(launcher:))]
        fn launcher(&self, _sender: Option<&AnyObject>) {
            ui::show();
        }

        #[unsafe(method(settings:))]
        fn settings(&self, _sender: Option<&AnyObject>) {
            open();
        }

        /// Opening Vela while it runs (from Finder, Spotlight or `open`) shows the launcher.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            ui::show();
            false
        }
    }
);

define_class!(
    // SAFETY: NSWindow allows subclassing; Window has no ivars and no Drop.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "VelaSettings"]
    struct Window;

    impl Window {
        /// While a hotkey is being recorded, every key press is the answer.
        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            let key = event.r#type() == NSEventType::KeyDown;
            if key && recording() {
                capture(event);
            } else if key && event.keyCode() == 53 {
                self.close(); // Escape
            } else {
                let _: () = unsafe { msg_send![super(self), sendEvent: event] };
            }
        }

        /// Command shortcuts arrive here first. There is no menu bar to provide Cmd-W.
        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            let close = event.modifierFlags().contains(NSEventModifierFlags::Command)
                && event.charactersIgnoringModifiers().is_some_and(|key| key.to_string() == "w");
            if recording() {
                capture(event);
                true
            } else if close {
                self.close();
                true
            } else {
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }
        }

        #[unsafe(method(close))]
        fn close_window(&self) {
            if recording() {
                finish(""); // the old hotkey comes back
            }
            let _: () = unsafe { msg_send![super(self), close] };
        }
    }
);

fn recording() -> bool {
    STATE.with_borrow(|state| state.recording)
}

fn text(text: &str) -> Retained<NSString> {
    NSString::from_str(text)
}

/// Shows `title` on the hotkey button and `note` beneath it.
fn show_hotkey(title: &str, note: &str) {
    if let Some(controls) = STATE.with_borrow(|state| state.controls.clone()) {
        // SAFETY: NSButton and NSTextField setters taking a string.
        unsafe {
            let _: () = msg_send![&controls.hotkey, setTitle: &*text(title)];
            let _: () = msg_send![&controls.note, setStringValue: &*text(note)];
        }
    }
}

/// A key was pressed while recording: make it the hotkey if it can be one.
fn capture(event: &NSEvent) {
    let (code, flags) = (event.keyCode(), event.modifierFlags().0);
    let modified = flags & (1 << 17 | 1 << 18 | 1 << 19 | 1 << 20) != 0;
    match hotkey::from_event(code, flags) {
        _ if code == 53 && !modified => finish(""), // Escape cancels
        None => {}                                  // a plain key cannot be a hotkey: keep waiting
        Some(new) if hotkey::set(&new) => {
            config::update(|config| config.hotkey = new);
            finish("");
        }
        Some(_) => finish(t("That shortcut is not available.")),
    }
}

/// Ends recording with the hotkey from the settings in force.
fn finish(note: &str) {
    STATE.with_borrow_mut(|state| state.recording = false);
    let current = config::get().hotkey.clone();
    let note = match (hotkey::set(&current), note) {
        (false, _) => t("That shortcut is not available."),
        (true, "") => t("Click to record a new shortcut."),
        (true, note) => note,
    };
    show_hotkey(&hotkey::label(&current), note);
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

fn chosen_state(button: &NSView) -> isize {
    // SAFETY: NSButton's state is an NSInteger.
    unsafe { msg_send![button, state] }
}

/// Reads every control, saves the settings and puts them into effect.
fn apply() {
    let Some(controls) = STATE.with_borrow(|state| state.controls.clone()) else { return };
    // SAFETY: NSPopUpButton and NSButton state getters, both NSInteger.
    let chosen = |popup: &NSView| -> isize { unsafe { msg_send![popup, indexOfSelectedItem] } };
    let checked = |button: &NSView| chosen_state(button) == 1;
    let before = config::get().clone();
    let language = match chosen(&controls.language) {
        0 => "",
        language => lang::LANGUAGES[language as usize - 1].0,
    };
    config::update(|config| {
        config.theme = chosen(&controls.theme) as u8;
        config.language = language.into();
        config.menu_icon = checked(&controls.menu_icon);
        config.commands = checked(&controls.commands);
        config.history = checked(&controls.history);
    });
    let now = config::get().clone();

    if let Some(item) = login_item() {
        let want = checked(&controls.login);
        if want != opens_at_login(&item) {
            // SAFETY: both take an optional error out-pointer and return a BOOL.
            let done: bool = unsafe {
                if want { msg_send![&item, registerAndReturnError: std::ptr::null_mut::<*mut AnyObject>()] } else { msg_send![&item, unregisterAndReturnError: std::ptr::null_mut::<*mut AnyObject>()] }
            };
            if !done {
                let _: () = unsafe { msg_send![&controls.login, setState: !want as isize] };
            }
        }
    }
    ui::theme();
    if now.language != before.language {
        lang::choose(&now.language);
    }
    if now.language != before.language || now.commands != before.commands || now.history != before.history {
        ui::reload();
    }
    if now.language != before.language || now.menu_icon != before.menu_icon {
        status_item();
    }
    if now.language != before.language {
        // Every label changes. Not now, though: this runs inside a control of the window to be replaced.
        if let Some(target) = STATE.with_borrow(|state| state.target.clone()) {
            let _: () = unsafe { msg_send![&target, performSelector: sel!(rebuild), withObject: std::ptr::null::<AnyObject>(), afterDelay: 0.0f64] };
        }
    }
}

fn target(mtm: MainThreadMarker) -> Retained<Target> {
    STATE.with_borrow_mut(|state| state.target.get_or_insert_with(|| unsafe { msg_send![Target::alloc(mtm), init] }).clone())
}

/// Makes the application report to this file when it is opened again.
pub fn watch_reopen(app: &NSApplication) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: the delegate is not retained by the application; `STATE` keeps it alive for good.
    let _: () = unsafe { msg_send![app, setDelegate: &*target(mtm)] };
}

/// Opens the settings window, building it anew in the current language.
pub fn open() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let (target, config) = (target(mtm), config::get().clone());
    let previous = STATE.with_borrow_mut(|state| (state.controls.take(), state.window.take()).1);

    // SAFETY (to the end of the function): AppKit class constructors and setters,
    // called with the argument types of their declarations.
    let label = |string: &str, small: bool| -> Retained<NSView> {
        unsafe {
            let label: Retained<NSView> = msg_send![class!(NSTextField), labelWithString: &*text(string)];
            if small {
                let font: Retained<AnyObject> = msg_send![class!(NSFont), systemFontOfSize: 11.0f64];
                let color: Retained<AnyObject> = msg_send![class!(NSColor), secondaryLabelColor];
                let _: () = msg_send![&label, setFont: &*font];
                let _: () = msg_send![&label, setTextColor: &*color];
            }
            label
        }
    };
    let heading = |string: &str| label(&format!("{string}:"), false);
    let button = |string: &str, action: Sel| -> Retained<NSView> { unsafe { msg_send![class!(NSButton), buttonWithTitle: &*text(string), target: &*target, action: action] } };
    let checkbox = |string: &str, on: bool| -> Retained<NSView> {
        unsafe {
            let checkbox: Retained<NSView> = msg_send![class!(NSButton), checkboxWithTitle: &*text(string), target: &*target, action: sel!(changed:)];
            let _: () = msg_send![&checkbox, setState: on as isize];
            checkbox
        }
    };
    let popup = |items: &[&str], selected: usize| -> Retained<NSView> {
        unsafe {
            let allocated: Allocated<NSView> = msg_send![class!(NSPopUpButton), alloc];
            let popup: Retained<NSView> = msg_send![allocated, initWithFrame: NSRect::ZERO, pullsDown: false];
            for item in items {
                let _: () = msg_send![&popup, addItemWithTitle: &*text(item)];
            }
            let _: () = msg_send![&popup, selectItemAtIndex: selected as isize];
            let _: () = msg_send![&popup, setTarget: &*target];
            let _: () = msg_send![&popup, setAction: sel!(changed:)];
            popup
        }
    };

    let mut languages = vec![t("System language")];
    languages.extend(lang::LANGUAGES.iter().map(|language| language.1));
    let language = lang::LANGUAGES.iter().position(|language| language.0 == config.language).map_or(0, |language| language + 1);
    let login = login_item();
    let controls = Controls {
        hotkey: button(&hotkey::label(&config.hotkey), sel!(record:)),
        note: label(t("Click to record a new shortcut."), true),
        theme: popup(&[t("Automatic"), t("Light"), t("Dark")], config.theme as usize),
        language: popup(&languages, language),
        login: checkbox(t("Open at login"), login.as_deref().is_some_and(opens_at_login)),
        menu_icon: checkbox(t("Show icon in the menu bar"), config.menu_icon),
        commands: checkbox(t("Show system commands"), config.commands),
        history: checkbox(t("Show what I open most first"), config.history),
    };
    let privacy: Retained<NSView> = unsafe {
        let privacy: Retained<NSView> = msg_send![
            class!(NSTextField),
            wrappingLabelWithString: &*text(t("Vela never connects to the internet. All it stores is how often you open each app, and that stays on this Mac."))
        ];
        let _: () = msg_send![&privacy, setPreferredMaxLayoutWidth: 300.0f64];
        let _: () = msg_send![&controls.login, setEnabled: login.is_some()];
        privacy
    };
    let empty = || -> Retained<NSView> { unsafe { msg_send![class!(NSGridCell), emptyContentView] } };
    let rows = [
        [heading(t("Hotkey")), controls.hotkey.clone()],
        [empty(), controls.note.clone()],
        [heading(t("Appearance")), controls.theme.clone()],
        [heading(t("Language")), controls.language.clone()],
        [heading(t("General")), controls.login.clone()],
        [empty(), controls.menu_icon.clone()],
        [heading(t("Search")), controls.commands.clone()],
        [empty(), controls.history.clone()],
        [empty(), button(t("Clear history"), sel!(forget:))],
        [heading(t("Privacy")), privacy],
        [label(concat!("Vela ", env!("CARGO_PKG_VERSION")), true), button(t("Quit Vela"), sel!(terminate:))],
    ];
    let rows: Vec<Retained<NSArray<NSView>>> = rows.iter().map(|row| NSArray::from_retained_slice(row)).collect();
    let (grid, size) = unsafe {
        let grid: Retained<NSView> = msg_send![class!(NSGridView), gridViewWithViews: &*NSArray::from_retained_slice(&rows)];
        let _: () = msg_send![&grid, setRowSpacing: 9.0f64];
        let _: () = msg_send![&grid, setColumnSpacing: 10.0f64];
        let _: () = msg_send![&grid, setRowAlignment: 2isize]; // first baseline
        let headings: Retained<AnyObject> = msg_send![&grid, columnAtIndex: 0isize];
        let _: () = msg_send![&headings, setXPlacement: 3isize]; // trailing
        for (row, space) in [(1, -4.0), (2, 10.0), (4, 10.0), (6, 10.0), (9, 10.0), (10, 12.0)] {
            let row: Retained<AnyObject> = msg_send![&grid, rowAtIndex: row as isize];
            let _: () = msg_send![&row, setTopPadding: space as f64];
        }
        // The Quit button sends its action to the application itself.
        let quit: Retained<AnyObject> = msg_send![&rows[10], objectAtIndex: 1usize];
        let _: () = msg_send![&quit, setTarget: &*NSApplication::sharedApplication(mtm)];
        // Both menus as wide as the wider one. Only possible now that they share a parent view.
        let (theme, language): (Retained<AnyObject>, Retained<AnyObject>) = (msg_send![&controls.theme, widthAnchor], msg_send![&controls.language, widthAnchor]);
        let equal: Retained<AnyObject> = msg_send![&theme, constraintEqualToAnchor: &*language];
        let _: () = msg_send![&equal, setActive: true];
        let size: NSSize = msg_send![&grid, fittingSize];
        (grid, size)
    };

    let margin = 24.0;
    let frame = NSRect::new(NSPoint::ZERO, NSSize::new(size.width + 2.0 * margin, size.height + 2.0 * margin));
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable;
    let window: Retained<Window> =
        unsafe { msg_send![Window::alloc(mtm), initWithContentRect: frame, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false] };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&text(t("Vela Settings")));
    grid.setFrame(NSRect::new(NSPoint::new(margin, margin), size));
    if let Some(content) = window.contentView() {
        content.addSubview(&grid);
    }
    match &previous {
        // The new window takes the old one's place.
        Some(previous) => {
            let old = previous.frame();
            window.setFrameTopLeftPoint(NSPoint::new(old.origin.x, old.origin.y + old.size.height));
        }
        None => window.center(),
    }
    STATE.with_borrow_mut(|state| (state.controls, state.window) = (Some(controls), Some(window.clone())));
    if let Some(previous) = previous {
        previous.close();
    }
    #[allow(deprecated)] // `activate` needs macOS 14
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    window.makeKeyAndOrderFront(None);
}

/// Shows a message under the hotkey button of the open settings window.
pub fn note(message: &str) {
    show_hotkey(&hotkey::label(&config::get().hotkey), message);
}

/// The number of the settings window in the window server, for screenshots.
pub fn window() -> isize {
    STATE.with_borrow(|state| state.window.as_ref().map_or(0, |window| window.windowNumber()))
}

/// Creates, replaces or removes the menu bar icon, according to the settings.
pub fn status_item() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let target = target(mtm);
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
            let sail: Option<Retained<AnyObject>> =
                msg_send![class!(NSImage), imageWithSystemSymbolName: &*text("sailboat.fill"), accessibilityDescription: &*text("Vela")];
            match sail {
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
        add(t("Open Vela"), sel!(launcher:), "", &target);
        add(t("Settings…"), sel!(settings:), ",", &target);
        let separator: Retained<AnyObject> = msg_send![class!(NSMenuItem), separatorItem];
        let _: () = msg_send![&menu, addItem: &*separator];
        add(t("Quit Vela"), sel!(terminate:), "q", &NSApplication::sharedApplication(mtm));
        let _: () = msg_send![&item, setMenu: &*menu];
        STATE.with_borrow_mut(|state| state.status = Some(item));
    }
}
