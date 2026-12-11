//! What GPUI leaves out, done with AppKit on the windows GPUI creates: a
//! window that hides, shows and changes its height without being rebuilt, an
//! application without a Dock icon, and files that can be dragged out of a window.
//!
//! GPUI runs its own callbacks from AppKit's, and panics when one arrives while
//! another runs. So nothing here may be called from inside GPUI (a render, an
//! event handler, an `update`); such callers go through [`later`].

use gpui::{App, Hsla, Rgba};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{MainThreadMarker, class, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSColor, NSColorSpace, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSView, NSWindow, NSWorkspace,
    NSWorkspaceOpenConfiguration,
};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize, NSString, NSURL};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

/// Screenshot hook: when set, windows stay where no screen is, and none takes the keyboard.
pub static UNSEEN: AtomicBool = AtomicBool::new(false);

/// A window of GPUI's, in AppKit's terms.
#[derive(Clone)]
pub struct Native {
    pub window: Retained<NSWindow>,
    pub view: Retained<NSView>, // the one GPUI draws into
}

/// Runs `f` once GPUI has returned to the run loop, which is a moment later.
pub fn later(cx: &App, f: impl FnOnce() + 'static) {
    cx.spawn(async move |_| f()).detach();
}

/// Either the index or macOS may refer to a bundle through a symlink.
fn is_running(url: &NSURL, mut ready: impl Iterator<Item = Retained<NSURL>>) -> bool {
    let target = url.URLByResolvingSymlinksInPath();
    ready.any(|bundle| *bundle == *url || target.as_ref().is_some_and(|real| bundle.URLByResolvingSymlinksInPath().as_ref() == Some(real)))
}

/// Switch to an app that's ready, but let a new one start without taking the keyboard.
pub fn open_app(path: &str) {
    let workspace = NSWorkspace::sharedWorkspace();
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), true);
    let running = workspace.runningApplications();
    let ready = running.iter().filter(|app| app.isFinishedLaunching()).filter_map(|app| app.bundleURL());
    let config = NSWorkspaceOpenConfiguration::configuration();
    config.setActivates(is_running(&url, ready));
    workspace.openApplicationAtURL_configuration_completionHandler(&url, &config, None);
}

/// The view GPUI draws `window` into.
pub fn view(window: &gpui::Window) -> Option<Retained<NSView>> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
    // SAFETY: GPUI hands out a pointer to its NSView, which lives as long as the window.
    unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }
}

/// Takes over the window of `view` from GPUI. A `radius` rounds the window's
/// corners, which also shapes its shadow.
pub fn adopt(view: Retained<NSView>, radius: f64) -> Option<Native> {
    let window = view.window()?;
    if radius > 0.0 {
        let content = window.contentView()?;
        content.setWantsLayer(true);
        // SAFETY: CALayer properties, set with the types they are declared with.
        unsafe {
            let layer: Option<Retained<AnyObject>> = msg_send![&content, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&layer, setCornerRadius: radius];
                let _: () = msg_send![&layer, setMasksToBounds: true];
            }
        }
        // Nothing of the window itself shows outside the rounded corners.
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
    }
    window.setHasShadow(true);
    Some(Native { window, view })
}

/// Makes the window `height` points tall. Its top edge stays where it is.
pub fn resize(native: &Native, height: f64) {
    let frame = native.window.frame();
    if (frame.size.height - height).abs() > 0.5 {
        let top = frame.origin.y + frame.size.height;
        native.window.setFrame_display(NSRect::new(NSPoint::new(frame.origin.x, top - height), NSSize::new(frame.size.width, height)), false);
        native.window.invalidateShadow();
    }
}

/// The accent color chosen in System Settings.
pub fn accent() -> Hsla {
    let color = NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace());
    let (r, g, b) = color.map_or((0.0, 0.48, 1.0), |color| (color.redComponent() as f32, color.greenComponent() as f32, color.blueComponent() as f32));
    Rgba { r, g, b, a: 1.0 }.into()
}

/// Applies the light (1), dark (2) or automatic (0) appearance to every window.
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

/// Has GPUI draw the window if anything in it changed, and commits the result to the
/// window server now instead of at the next screen refresh.
pub fn flush(native: &Native) {
    // SAFETY: GPUI's view is its layer's delegate and draws in `displayLayer:`.
    unsafe {
        let layer: *mut AnyObject = msg_send![&native.view, layer];
        let _: () = msg_send![&native.view, displayLayer: layer];
        let _: () = msg_send![class!(CATransaction), flush];
    }
}

/// Hands the keyboard back to the app that had it before Vela, if Vela is the app in front:
/// for when the last of its windows is gone. The launcher never puts Vela in front, but its
/// settings do, and so does opening Vela while it runs. An app that stays in front without a
/// window keeps the keyboard, and nothing that is typed arrives anywhere until a window is
/// clicked. Hiding the app is how AppKit passes the front on to the next app in line (its
/// `deactivate` only notes that this happened); showing a window again undoes the hiding.
pub fn step_back() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // AppKit's own `isActive` will not do: it also says yes while the launcher has the keyboard.
    // SAFETY: a method of NSRunningApplication that returns a process identifier.
    let front = NSWorkspace::sharedWorkspace().frontmostApplication().map(|app| -> i32 { unsafe { msg_send![&app, processIdentifier] } });
    if !UNSEEN.load(Ordering::Relaxed) && front == Some(std::process::id() as i32) {
        NSApplication::sharedApplication(mtm).hide(None);
    }
}

/// The event AppKit is handing out right now, if it is the pointer moving with its button
/// held: what `carry` starts from. This only asks, so it may be called from inside GPUI.
pub fn dragged() -> Option<Retained<NSEvent>> {
    let event = NSApplication::sharedApplication(MainThreadMarker::new()?).currentEvent()?;
    (event.r#type() == NSEventType::LeftMouseDragged).then_some(event)
}

thread_local! {
    /// What is to happen once the file the pointer carries was dropped where it was taken.
    static DROPPED: Cell<Option<fn()>> = const { Cell::new(None) };
}

/// Gives the file at `path` to the pointer, which carries it out of the window to wherever
/// the button is let go: the Dock, a folder, another app. `image` is what it is seen to
/// carry, from `frame` on, which is counted from the window's top left corner, as GPUI
/// counts; `event` is what moved the pointer (see `dragged`). `then` runs if the file was
/// dropped somewhere that took it.
pub fn carry(native: &Native, path: &str, image: &NSImage, frame: NSRect, event: &NSEvent, then: fn()) {
    if NSEvent::pressedMouseButtons() & 1 == 0 {
        return; // let go of in the meantime
    }
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    let frame = NSRect::new(NSPoint::new(frame.origin.x, native.view.bounds().size.height - frame.origin.y - frame.size.height), frame.size);
    // SAFETY: NSDraggingItem's initializer, which takes what can write itself to a pasteboard, as a
    // URL can; its method that takes a rectangle and an image; and NSView's that takes an array of
    // such items, an event and a dragging source, which `patch` made GPUI's view.
    unsafe {
        let item: Allocated<AnyObject> = msg_send![class!(NSDraggingItem), alloc];
        let item: Retained<AnyObject> = msg_send![item, initWithPasteboardWriter: &*url];
        let _: () = msg_send![&item, setDraggingFrame: frame, contents: image];
        DROPPED.set(Some(then));
        let _: *mut AnyObject = msg_send![&native.view, beginDraggingSessionWithItems: &*NSArray::from_retained_slice(&[item]), event: event, source: &*native.view];
    }
    // From here on AppKit follows the pointer, and GPUI is not told when the button comes up.
    // Until it is, it takes the pointer for dragging in the window, 60 times a second: told now.
    let up = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseUp, event.locationInWindow(), NSEventModifierFlags::empty(), event.timestamp(), native.window.windowNumber(), None, 0, 1, 0.0,
    );
    if let Some(up) = up {
        native.view.mouseUp(&up);
    }
}

extern "C-unwind" fn offered(_: &AnyObject, _: Sel, _session: *mut AnyObject, context: isize) -> usize {
    // Outside of Vela (0) what is dragged may be copied (1) or linked to (2). Never moved: a
    // slip of the hand is not to take an app out of its folder.
    if context == 0 { 1 | 2 } else { 0 }
}

extern "C-unwind" fn ended(_: &AnyObject, _: Sel, _session: *mut AnyObject, _at: NSPoint, operation: usize) {
    // Dropped where nothing takes it, or not dropped at all, nothing (0) was done with it.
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

/// Changes three things about the AppKit classes GPUI defines, before it uses them:
/// - GPUI makes every app a regular one, with a Dock icon and a menu bar. Vela has neither.
/// - AppKit moves a titled window back onto a screen. For screenshots it has to stay off all of them.
/// - GPUI's view takes what is dragged into it, but nothing can be dragged out of it. For `carry`
///   it is a dragging source: it says what may be done with what leaves it, and hears how it ended.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_app_through_symlink() {
        let dir = std::env::temp_dir().join(format!("vela-bundles-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(dir.join("Real.app")).unwrap();
        std::fs::create_dir(dir.join("Other.app")).unwrap();
        std::os::unix::fs::symlink("Real.app", dir.join("Link.app")).unwrap();
        let url = |name| NSURL::fileURLWithPath_isDirectory(&NSString::from_str(dir.join(name).to_str().unwrap()), true);
        let (real, link, other) = (url("Real.app"), url("Link.app"), url("Other.app"));
        assert!(is_running(&link, std::iter::once(real.clone())));
        assert!(is_running(&real, std::iter::once(link.clone())));
        assert!(!is_running(&other, std::iter::once(link)));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
