//! The settings window and the menu bar icon, both made of stock AppKit
//! controls. Neither exists until it is needed, so they cost nothing at launch.

use crate::lang::{self, t};
use crate::{config, hotkey, index, ui};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSBackingStoreType, NSBezierPath, NSColor, NSEvent, NSEventModifierFlags, NSEventType, NSView, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSArray, NSEdgeInsets, NSObject, NSPoint, NSRect, NSSize, NSString};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

/// Screenshot hook: when set, the window opens where no screen is and leaves the keyboard alone.
pub static UNSEEN: AtomicBool = AtomicBool::new(false);

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

/// The controls whose state is read back.
#[derive(Clone)]
struct Controls {
    glass: Retained<NSView>, // the window's background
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

        /// AppKit moves a titled window back onto a screen. For screenshots it has to stay off all of them.
        #[unsafe(method(constrainFrameRect:toScreen:))]
        fn constrain(&self, frame: NSRect, screen: Option<&AnyObject>) -> NSRect {
            if UNSEEN.load(Ordering::Relaxed) {
                return frame;
            }
            unsafe { msg_send![super(self), constrainFrameRect: frame, toScreen: screen] }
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

define_class!(
    // SAFETY: NSView allows subclassing; Card has no ivars and no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "VelaCard"]
    struct Card;

    /// A rounded pane that groups a few settings.
    impl Card {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty: NSRect) {
            let size = self.bounds().size;
            let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                NSRect::new(NSPoint::new(0.5, 0.5), NSSize::new(size.width - 1.0, size.height - 1.0)),
                11.0,
                11.0,
            );
            NSColor::labelColor().colorWithAlphaComponent(0.05).setFill();
            shape.fill();
            NSColor::labelColor().colorWithAlphaComponent(0.09).setStroke();
            shape.stroke();
        }

        /// Light or dark mode changed while the window is open.
        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn appearance_changed(&self) {
            let glass = STATE.with(|state| state.try_borrow().ok().and_then(|state| Some(state.controls.as_ref()?.glass.clone())));
            if let Some(glass) = glass {
                ui::tint(&glass);
            }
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
    const WIDTH: f64 = 420.0;

    // SAFETY (to the end of the function): AppKit class constructors and setters,
    // called with the argument types of their declarations.
    let label = |string: &str, size: f64, weight: f64, secondary: bool| -> Retained<NSView> {
        unsafe {
            let label: Retained<NSView> = msg_send![class!(NSTextField), wrappingLabelWithString: &*text(string)];
            let font: Retained<AnyObject> = msg_send![class!(NSFont), systemFontOfSize: size, weight: weight];
            let _: () = msg_send![&label, setFont: &*font];
            let _: () = msg_send![&label, setSelectable: false];
            let _: () = msg_send![&label, setPreferredMaxLayoutWidth: WIDTH - 8.0];
            if secondary {
                let color: Retained<AnyObject> = msg_send![class!(NSColor), secondaryLabelColor];
                let _: () = msg_send![&label, setTextColor: &*color];
            }
            label
        }
    };
    let button = |string: &str, action: Sel| -> Retained<NSView> { unsafe { msg_send![class!(NSButton), buttonWithTitle: &*text(string), target: &*target, action: action] } };
    let switch = |on: bool| -> Retained<NSView> {
        unsafe {
            let switch: Allocated<NSView> = msg_send![class!(NSSwitch), alloc];
            let switch: Retained<NSView> = msg_send![switch, init];
            let _: () = msg_send![&switch, setControlSize: 1usize]; // small
            let _: () = msg_send![&switch, setState: on as isize];
            let _: () = msg_send![&switch, setTarget: &*target];
            let _: () = msg_send![&switch, setAction: sel!(changed:)];
            switch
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
    // Views in a row or a column, `spacing` apart.
    let stack = |views: &[Retained<NSView>], vertical: bool, spacing: f64| -> Retained<NSView> {
        unsafe {
            let stack: Retained<NSView> = msg_send![class!(NSStackView), stackViewWithViews: &*NSArray::from_retained_slice(views)];
            let _: () = msg_send![&stack, setOrientation: vertical as isize];
            let _: () = msg_send![&stack, setAlignment: if vertical { 5isize } else { 10isize }]; // leading edges, or centers
            let _: () = msg_send![&stack, setSpacing: spacing];
            stack
        }
    };
    let fix = |view: &NSView, width: Option<f64>, height: Option<f64>| unsafe {
        for (anchor, length) in [(sel!(widthAnchor), width), (sel!(heightAnchor), height)] {
            if let Some(length) = length {
                let anchor: Retained<AnyObject> = msg_send![view, performSelector: anchor];
                let constraint: Retained<AnyObject> = msg_send![&anchor, constraintEqualToConstant: length];
                let _: () = msg_send![&constraint, setActive: true];
            }
        }
    };
    // A setting: its name on the left, its control on the right.
    let row = |title: &str, control: &Retained<NSView>| -> Retained<NSView> {
        unsafe {
            let row = stack(&[], false, 8.0);
            let _: () = msg_send![&row, addView: &*label(title, 13.0, 0.0, false), inGravity: 1isize];
            let _: () = msg_send![&row, addView: &**control, inGravity: 3isize];
            let _: () = msg_send![&row, setEdgeInsets: NSEdgeInsets { top: 0.0, left: 14.0, bottom: 0.0, right: 12.0 }];
            fix(&row, Some(WIDTH), Some(40.0));
            row
        }
    };
    // Settings that belong together, on a pane of their own with hairlines between them.
    let card = |rows: &[Retained<NSView>]| -> Retained<NSView> {
        unsafe {
            let mut views = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    let line: Allocated<NSView> = msg_send![class!(NSBox), alloc];
                    let line: Retained<NSView> = msg_send![line, init];
                    let _: () = msg_send![&line, setBoxType: 2usize]; // a separator
                    fix(&line, Some(WIDTH - 28.0), None);
                    views.push(line);
                }
                views.push(row.clone());
            }
            let inside = stack(&views, true, 0.0);
            let _: () = msg_send![&inside, setAlignment: 9isize]; // centered, so that the hairlines are inset on both sides
            let card: Retained<Card> = msg_send![Card::alloc(mtm), init];
            let card: Retained<NSView> = Retained::into_super(card);
            card.addSubview(&inside);
            let _: () = msg_send![&inside, setTranslatesAutoresizingMaskIntoConstraints: false];
            for anchor in [sel!(topAnchor), sel!(bottomAnchor), sel!(leadingAnchor), sel!(trailingAnchor)] {
                let (inner, outer): (Retained<AnyObject>, Retained<AnyObject>) = (msg_send![&inside, performSelector: anchor], msg_send![&card, performSelector: anchor]);
                let constraint: Retained<AnyObject> = msg_send![&inner, constraintEqualToAnchor: &*outer];
                let _: () = msg_send![&constraint, setActive: true];
            }
            card
        }
    };
    let caption = |string: &str| label(string, 12.0, 0.3, true);

    let mut languages = vec![t("System language")];
    languages.extend(lang::LANGUAGES.iter().map(|language| language.1));
    let language = lang::LANGUAGES.iter().position(|language| language.0 == config.language).map_or(0, |language| language + 1);
    let login = login_item();
    let frame = NSRect::new(NSPoint::ZERO, NSSize::new(100.0, 100.0));
    let controls = Controls {
        glass: ui::backdrop(mtm, frame, 0.0),
        hotkey: button(&hotkey::label(&config.hotkey), sel!(record:)),
        note: label(t("Click to record a new shortcut."), 11.0, 0.0, true),
        theme: popup(&[t("Automatic"), t("Light"), t("Dark")], config.theme as usize),
        language: popup(&languages, language),
        login: switch(login.as_deref().is_some_and(opens_at_login)),
        menu_icon: switch(config.menu_icon),
        commands: switch(config.commands),
        history: switch(config.history),
    };
    let (root, size) = unsafe {
        let _: () = msg_send![&controls.login, setEnabled: login.is_some()];
        // The icon, the name and the version.
        let mut heading = Vec::new();
        if let Some(icon) = ui::icon(64.0) {
            let icon: Retained<NSView> = msg_send![class!(NSImageView), imageViewWithImage: &*ui::picture(icon, 64.0)];
            fix(&icon, Some(64.0), Some(64.0));
            heading.push(icon);
        }
        heading.push(stack(&[label("Vela", 22.0, 0.4, false), label(env!("CARGO_PKG_VERSION"), 12.0, 0.0, true)], true, 2.0));
        let quit = button(t("Quit Vela"), sel!(terminate:));
        let _: () = msg_send![&quit, setTarget: &*NSApplication::sharedApplication(mtm)]; // the application itself quits
        let clear = stack(&[button(t("Clear history"), sel!(forget:))], false, 0.0);
        let _: () = msg_send![&clear, setEdgeInsets: NSEdgeInsets { top: 0.0, left: 8.0, bottom: 0.0, right: 12.0 }];
        fix(&clear, Some(WIDTH), Some(44.0));
        let sections = [
            (stack(&heading, false, 12.0), 18.0),
            (card(&[row(t("Hotkey"), &controls.hotkey), row(t("Appearance"), &controls.theme), row(t("Language"), &controls.language)]), 6.0),
            (controls.note.clone(), 18.0),
            (caption(t("General")), 6.0),
            (card(&[row(t("Open at login"), &controls.login), row(t("Show icon in the menu bar"), &controls.menu_icon)]), 18.0),
            (caption(t("Search")), 6.0),
            (card(&[row(t("Show system commands"), &controls.commands), row(t("Show what I open most first"), &controls.history), clear]), 18.0),
            (caption(t("Privacy")), 4.0),
            (label(t("Vela never connects to the internet. All it stores is how often you open each app, and that stays on this Mac."), 12.0, 0.0, true), 16.0),
            (quit, 0.0),
        ];
        let views: Vec<Retained<NSView>> = sections.iter().map(|section| section.0.clone()).collect();
        let root = stack(&views, true, 0.0);
        for (view, space) in &sections {
            let _: () = msg_send![&root, setCustomSpacing: *space, afterView: &**view];
        }
        // Room for the title bar's buttons above, and a margin all around.
        let _: () = msg_send![&root, setEdgeInsets: NSEdgeInsets { top: 44.0, left: 24.0, bottom: 24.0, right: 24.0 }];
        let size: NSSize = msg_send![&root, fittingSize];
        (root, NSSize::new(WIDTH + 48.0, size.height))
    };

    let frame = NSRect::new(NSPoint::ZERO, size);
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::FullSizeContentView;
    let window: Retained<Window> =
        unsafe { msg_send![Window::alloc(mtm), initWithContentRect: frame, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false] };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&text(t("Vela Settings")));
    window.setTitlebarAppearsTransparent(true);
    window.setTitleVisibility(objc2_app_kit::NSWindowTitleVisibility::Hidden);
    window.setMovableByWindowBackground(true);
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    // Glass behind, the settings on top of it: the same build as the launcher.
    let content = NSView::initWithFrame(NSView::alloc(mtm), frame);
    for view in [&controls.glass, &root] {
        view.setFrame(frame);
        content.addSubview(view);
    }
    window.setContentView(Some(&content));
    ui::tint(&controls.glass);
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
    if UNSEEN.load(Ordering::Relaxed) {
        window.setFrameOrigin(ui::FAR);
        return window.orderFrontRegardless();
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
            match ui::mark_image(18.0) {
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
