//! Defer AppKit calls with later() to avoid re-entering GPUI callbacks.

use gpui::{App, Hsla, Rgba};
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSColor, NSColorSpace, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSScreen, NSView, NSWindow, NSWorkspace,
    NSAutoresizingMaskOptions, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowOrderingMode, NSWorkspaceOpenConfiguration,
};
use objc2_foundation::{NSArray, NSObject, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSURL};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, OnceCell};
use std::ffi::c_void;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    fn dispatch_after_f(when: u64, queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    fn CGMainDisplayID() -> u32;
    fn CGDisplayIsAsleep(display: u32) -> u32;
}

pub static UNSEEN: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
pub struct Native {
    pub window: Retained<NSWindow>,
    pub view: Retained<NSView>,
    pub frames: Rc<Frames>,
}

define_class!(
    // SAFETY: NSObject allows subclassing, and Screen has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "VelaScreen"]
    #[ivars = Weak<Frames>]
    struct Screen;

    impl Screen {
        #[unsafe(method(refreshed:))]
        fn refreshed(&self, _link: Option<&AnyObject>) {
            if let Some(frames) = self.ivars().upgrade() {
                frames.refreshed.set(true);
                frames.post();
            }
        }

        #[unsafe(method(covered:))]
        fn covered(&self, _change: Option<&AnyObject>) {
            if let Some(frames) = self.ivars().upgrade() {
                frames.uncover();
            }
        }
    }
);

const HIDDEN: Duration = Duration::from_millis(150);

/// Decides when a window draws: at once if the last frame is old enough, or else when the screen
/// refreshes. More frames than that would block the main thread until the screen has shown them.
pub struct Frames {
    window: Retained<NSWindow>,
    view: Retained<NSView>,
    draw: fn(),
    stale: Cell<bool>,
    posted: Cell<bool>,
    waiting: Cell<Option<Instant>>,
    drawn: Cell<Option<Instant>>,
    refreshed: Cell<bool>,
    running: Cell<bool>,
    covered: Cell<bool>,
    screen: Retained<Screen>,
    link: OnceCell<Option<Retained<AnyObject>>>,
}

impl Frames {
    fn new(window: &Retained<NSWindow>, view: &Retained<NSView>, draw: fn()) -> Rc<Frames> {
        Rc::new_cyclic(|frames: &Weak<Frames>| {
            let screen = Screen::alloc(view.mtm()).set_ivars(frames.clone());
            // SAFETY: NSObject's initializer, then an observer that the notification center forgets once it is gone.
            let screen: Retained<Screen> = unsafe { msg_send![super(screen), init] };
            unsafe {
                let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
                let name = NSString::from_str("NSWindowDidChangeOcclusionStateNotification");
                let _: () = msg_send![&center, addObserver: &*screen, selector: sel!(covered:), name: &*name, object: &**window];
            }
            Frames {
                window: window.clone(),
                view: view.clone(),
                draw,
                stale: Cell::new(true),
                posted: Cell::new(false),
                waiting: Cell::new(None),
                drawn: Cell::new(None),
                refreshed: Cell::new(false),
                running: Cell::new(false),
                covered: Cell::new(false),
                screen,
                link: OnceCell::new(),
            }
        })
    }

    /// Something changed. Any number of changes until the next refresh share a frame.
    pub fn ask(self: &Rc<Self>) {
        self.stale.set(true);
        self.post();
    }

    pub fn stale(&self) -> bool {
        self.stale.get()
    }

    /// It can't draw now. Try again in a moment.
    pub fn retry(self: &Rc<Self>) {
        self.stale.set(true);
        self.wait(HIDDEN);
    }

    // Come back on the main queue. Unlike the display link, it never interrupts a call into GPUI.
    fn post(self: &Rc<Self>) {
        extern "C" fn run(frames: *mut c_void) {
            // SAFETY: the reference that post() gave away for this call.
            let frames = unsafe { Rc::from_raw(frames.cast::<Frames>()) };
            frames.posted.set(false);
            frames.turn();
        }
        if !self.posted.replace(true) {
            // SAFETY: libdispatch calls `run` once, on this thread, with the pointer it is handed.
            unsafe { dispatch_async_f(&raw const _dispatch_main_q, Rc::into_raw(self.clone()).cast_mut().cast(), run) };
        }
    }

    fn wait(self: &Rc<Self>, time: Duration) {
        extern "C" fn run(frames: *mut c_void) {
            // SAFETY: as above.
            let frames = unsafe { Rc::from_raw(frames.cast::<Frames>()) };
            frames.waiting.take();
            frames.turn();
        }
        // A longer wait can still be on its way, from when the window was hidden.
        let until = Instant::now() + time;
        if self.waiting.get().is_none_or(|other| other > until) {
            self.waiting.set(Some(until));
            // SAFETY: as above.
            unsafe { dispatch_after_f(dispatch_time(0, time.as_nanos() as i64), &raw const _dispatch_main_q, Rc::into_raw(self.clone()).cast_mut().cast(), run) };
        }
    }

    fn turn(self: &Rc<Self>) {
        let (refreshed, visible) = (self.refreshed.take(), self.window.isVisible());
        // Nobody sees a covered window, and a sleeping screen may not give a frame back. A hidden window
        // catches up when it opens.
        // SAFETY: plain C calls.
        let pointless = || self.covered.get() || !visible && unsafe { CGDisplayIsAsleep(CGMainDisplayID()) } != 0;
        if !self.stale.get() || pointless() {
            // Let the display link rest after a refresh without a change.
            if refreshed {
                self.run(false);
            }
            return;
        }
        let (since, pace) = (self.drawn.get().map_or(Duration::MAX, |drawn| drawn.elapsed()), self.pace());
        let running = visible && self.running.get();
        let due = match () {
            // Whoever opens the panel again at once needs no frame in between.
            _ if !visible => HIDDEN,
            _ if refreshed => pace / 2,
            // A flood of events can hold up the display link. Don't wait for it forever.
            _ if running => pace * 3,
            _ => pace,
        };
        if since >= due {
            (self.draw)();
        } else if !running && !(visible && self.window.screen().is_some() && self.run(true)) {
            self.wait(due - since);
        }
    }

    fn pace(&self) -> Duration {
        let screen = self.window.screen().or_else(|| NSScreen::mainScreen(self.window.mtm()));
        Duration::from_secs(1) / screen.map_or(60, |screen| screen.maximumFramesPerSecond()).clamp(30, 240) as u32
    }

    // Views have display links since macOS 14. Before that, and while hidden, a timer has to do.
    fn run(&self, on: bool) -> bool {
        // SAFETY: NSView's and CADisplayLink's methods, called with the types they are declared with.
        unsafe {
            let link = self.link.get_or_init(|| {
                let known: bool = msg_send![&self.view, respondsToSelector: sel!(displayLinkWithTarget:selector:)];
                known.then(|| {
                    let link: Retained<AnyObject> = msg_send![&self.view, displayLinkWithTarget: &*self.screen, selector: sel!(refreshed:)];
                    let _: () = msg_send![&link, addToRunLoop: &*NSRunLoop::mainRunLoop(), forMode: NSRunLoopCommonModes];
                    link
                })
            });
            let Some(link) = link else { return false };
            let _: () = msg_send![link, setPaused: !on];
        }
        self.running.set(on);
        true
    }

    fn uncover(self: &Rc<Self>) {
        // SAFETY: NSWindow's own getter, which GPUI's windows answer differently.
        let state: usize = unsafe { msg_send![super(&*self.window as &NSWindow, class!(NSWindow)), occlusionState] };
        self.covered.set(self.window.isVisible() && state & 2 == 0);
        if !self.covered.get() && self.stale.get() {
            self.post();
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        if let Some(Some(link)) = self.link.get() {
            // SAFETY: takes the link off the run loop, which otherwise keeps it.
            let _: () = unsafe { msg_send![link, invalidate] };
        }
    }
}

pub fn later(cx: &App, f: impl FnOnce() + 'static) {
    cx.spawn(async move |_| f()).detach();
}

pub fn open_app(path: &str) {
    let workspace = NSWorkspace::sharedWorkspace();
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), true);
    let config = NSWorkspaceOpenConfiguration::configuration();
    config.setActivates(true);
    workspace.openApplicationAtURL_configuration_completionHandler(&url, &config, None);
}

/// Open a file, a folder, a link or a page of System Settings.
pub fn open(address: impl Into<String>) {
    elsewhere(address.into(), |workspace, url| {
        let config = NSWorkspaceOpenConfiguration::configuration();
        config.setActivates(true);
        workspace.openURL_configuration_completionHandler(url, &config, None);
    });
}

/// Select a file in the Finder. AppKit takes this to the main thread itself.
pub fn reveal(path: impl Into<String>) {
    elsewhere(path.into(), |workspace, url| workspace.activateFileViewerSelectingURLs(&NSArray::from_slice(&[url])));
}

// Making a file's URL looks at the disk, and that takes minutes if it is on a server that is gone.
fn elsewhere(address: String, then: fn(&NSWorkspace, &NSURL)) {
    std::thread::spawn(move || autoreleasepool(|_| {
        let text = NSString::from_str(&address);
        let url = if address.starts_with('/') { Some(NSURL::fileURLWithPath(&text)) } else { NSURL::URLWithString(&text) };
        if let Some(url) = url {
            then(&NSWorkspace::sharedWorkspace(), &url);
        }
    }));
}

pub fn view(window: &gpui::Window) -> Option<Retained<NSView>> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
    // SAFETY: GPUI hands out a pointer to its NSView, which lives as long as the window.
    unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }
}

pub fn adopt(view: Retained<NSView>, radius: f64, draw: fn()) -> Option<Native> {
    let window = view.window()?;
    let content = window.contentView()?;
    // Keep AppKit's material intact. GPUI's colorless blur can leave background text visible.
    let backdrop = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(view.mtm()), content.bounds());
    backdrop.setMaterial(NSVisualEffectMaterial::Popover);
    backdrop.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    backdrop.setState(NSVisualEffectState::Active);
    backdrop.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    content.addSubview_positioned_relativeTo(&backdrop, NSWindowOrderingMode::Below, Some(&view));
    if radius > 0.0 {
        content.setWantsLayer(true);
        // SAFETY: CALayer properties, set with the types they are declared with.
        unsafe {
            let layer: Option<Retained<AnyObject>> = msg_send![&content, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&layer, setCornerRadius: radius];
                let _: () = msg_send![&layer, setMasksToBounds: true];
            }
        }
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
    }
    window.setHasShadow(true);
    let frames = Frames::new(&window, &view, draw);
    Some(Native { window, view, frames })
}

pub fn resize(native: &Native, height: f64) {
    let frame = native.window.frame();
    if (frame.size.height - height).abs() > 0.5 {
        let top = frame.origin.y + frame.size.height;
        native.window.setFrame_display(NSRect::new(NSPoint::new(frame.origin.x, top - height), NSSize::new(frame.size.width, height)), false);
        native.window.invalidateShadow();
    }
}

pub fn accent() -> Hsla {
    let color = NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace());
    let (r, g, b) = color.map_or((0.0, 0.48, 1.0), |color| (color.redComponent() as f32, color.greenComponent() as f32, color.blueComponent() as f32));
    Rgba { r, g, b, a: 1.0 }.into()
}

pub fn theme(theme: u8) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: the appearance name constants are valid for the process lifetime.
    let name = match theme {
        1 => Some(unsafe { NSAppearanceNameAqua }),
        2 => Some(unsafe { NSAppearanceNameDarkAqua }),
        _ => None,
    };
    NSApplication::sharedApplication(mtm).setAppearance(name.and_then(NSAppearance::appearanceNamed).as_deref());
}

pub fn flush(native: &Native) {
    // An animation asks for its next frame while it draws this one.
    native.frames.stale.set(false);
    // The pool gives the frame's drawable back right away. There are only three.
    // SAFETY: GPUI's view is its layer's delegate and draws in `displayLayer:`.
    autoreleasepool(|_| unsafe {
        let layer: *mut AnyObject = msg_send![&native.view, layer];
        let _: () = msg_send![&native.view, displayLayer: layer];
        let _: () = msg_send![class!(CATransaction), flush];
    });
    native.frames.drawn.set(Some(Instant::now()));
}

// isActive also reports true for a nonactivating panel with keyboard focus.
pub fn front_pid() -> Option<i32> {
    // SAFETY: processIdentifier returns a pid_t.
    NSWorkspace::sharedWorkspace().frontmostApplication().map(|app| unsafe { msg_send![&app, processIdentifier] })
}

// Hiding the last window alone leaves the app holding the keyboard.
pub fn step_back() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let front = front_pid();
    if !UNSEEN.load(Ordering::Relaxed) && front == Some(std::process::id() as i32) {
        NSApplication::sharedApplication(mtm).hide(None);
    }
}

pub fn dragged() -> Option<Retained<NSEvent>> {
    let event = NSApplication::sharedApplication(MainThreadMarker::new()?).currentEvent()?;
    (event.r#type() == NSEventType::LeftMouseDragged).then_some(event)
}

thread_local! {
    static DROPPED: Cell<Option<fn()>> = const { Cell::new(None) };
}

pub fn carry(native: &Native, path: &str, image: &NSImage, frame: NSRect, event: &NSEvent, then: fn()) {
    if NSEvent::pressedMouseButtons() & 1 == 0 {
        return;
    }
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    let frame = NSRect::new(NSPoint::new(frame.origin.x, native.view.bounds().size.height - frame.origin.y - frame.size.height), frame.size);
    // SAFETY: NSURL implements pasteboard writing. patch() makes the view a dragging source.
    unsafe {
        let item: Allocated<AnyObject> = msg_send![class!(NSDraggingItem), alloc];
        let item: Retained<AnyObject> = msg_send![item, initWithPasteboardWriter: &*url];
        let _: () = msg_send![&item, setDraggingFrame: frame, contents: image];
        DROPPED.set(Some(then));
        let _: *mut AnyObject = msg_send![&native.view, beginDraggingSessionWithItems: &*NSArray::from_retained_slice(&[item]), event: event, source: &*native.view];
    }
    // AppKit takes over tracking, so GPUI would otherwise miss mouse-up.
    let up = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseUp, event.locationInWindow(), NSEventModifierFlags::empty(), event.timestamp(), native.window.windowNumber(), None, 0, 1, 0.0,
    );
    if let Some(up) = up {
        native.view.mouseUp(&up);
    }
}

extern "C-unwind" fn offered(_: &AnyObject, _: Sel, _session: *mut AnyObject, context: isize) -> usize {
    // Offer copy and link only, so dragging an app cannot move it.
    if context == 0 { 1 | 2 } else { 0 }
}

extern "C-unwind" fn ended(_: &AnyObject, _: Sel, _session: *mut AnyObject, _at: NSPoint, operation: usize) {
    if let Some(then) = DROPPED.take().filter(|_| operation != 0) {
        then();
    }
}

extern "C-unwind" fn accessory(app: &AnyObject, _: Sel, _policy: isize) -> Bool {
    // SAFETY: NSApplication's own method, called with the policy for an app that lives in no Dock (1).
    unsafe { msg_send![super(app, class!(NSApplication)), setActivationPolicy: 1isize] }
}

extern "C-unwind" fn constrain(window: &AnyObject, _: Sel, frame: NSRect, screen: *mut AnyObject) -> NSRect {
    if UNSEEN.load(Ordering::Relaxed) {
        return frame;
    }
    // SAFETY: NSWindow's own method, with the arguments it was called with.
    unsafe { msg_send![super(window, class!(NSWindow)), constrainFrameRect: frame, toScreen: screen] }
}

// GPUI runs a display link while its window is visible. It wakes the app at every refresh, even
// with nothing to draw, and leaks when it stops, once for every frame drawn on request. GPUI starts
// none for a window that says it is covered, so Frames alone decides when to draw.
extern "C-unwind" fn covered(_: &AnyObject, _: Sel) -> usize {
    0
}

// GPUI answers this with a frame of its own. After closing and opening the panel that is one frame too many,
// and the main thread waits a second for the screen. And if AppKit was wrong about the keyboard, GPUI corrects it
// while holding a lock that AppKit's reply needs, which never returns. As windowDidResignKey: it does neither and
// only looks up who has the keyboard now.
extern "C-unwind" fn became_key(window: &AnyObject, _: Sel, change: *mut AnyObject) {
    // SAFETY: NSWindow's methods, and GPUI's delegate method with the notification it takes.
    unsafe {
        let key: bool = msg_send![window, isKeyWindow];
        if key {
            let _: () = msg_send![window, windowDidResignKey: change];
        } else {
            let _: () = msg_send![window, resignKeyWindow];
        }
    }
}

pub fn patch() {
    let rect = "{CGRect={CGPoint=dd}{CGSize=dd}}";
    let constrained = std::ffi::CString::new(format!("{rect}@:{rect}@")).unwrap_or_default();
    // SAFETY: each function has the signature of the method it is added as, which is what the cast erases.
    unsafe {
        if let Some(class) = AnyClass::get(c"GPUIApplication") {
            let method: Imp = std::mem::transmute(accessory as extern "C-unwind" fn(&AnyObject, Sel, isize) -> Bool);
            objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, sel!(setActivationPolicy:), method, c"B@:q".as_ptr());
        }
        for name in [c"GPUIWindow", c"GPUIPanel"] {
            if let Some(class) = AnyClass::get(name) {
                let method: Imp = std::mem::transmute(constrain as extern "C-unwind" fn(&AnyObject, Sel, NSRect, *mut AnyObject) -> NSRect);
                objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, sel!(constrainFrameRect:toScreen:), method, constrained.as_ptr());
                let method: Imp = std::mem::transmute(covered as extern "C-unwind" fn(&AnyObject, Sel) -> usize);
                objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, sel!(occlusionState), method, c"Q@:".as_ptr());
                let method: Imp = std::mem::transmute(became_key as extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject));
                objc2::ffi::class_replaceMethod(class as *const AnyClass as *mut AnyClass, sel!(windowDidBecomeKey:), method, c"v@:@".as_ptr());
            }
        }
        if let Some(class) = AnyClass::get(c"GPUIView") {
            let method: Imp = std::mem::transmute(offered as extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, isize) -> usize);
            objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, sel!(draggingSession:sourceOperationMaskForDraggingContext:), method, c"Q@:@q".as_ptr());
            let method: Imp = std::mem::transmute(ended as extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, NSPoint, usize));
            objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, sel!(draggingSession:endedAtPoint:operation:), method, c"v@:@{CGPoint=dd}Q".as_ptr());
        }
    }
}
