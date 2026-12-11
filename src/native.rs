//! Defer AppKit calls with later() to avoid re-entering GPUI callbacks.

use gpui::{App, Hsla, Rgba};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, class, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSColor, NSColorSpace, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSView, NSWindow, NSWorkspace,
    NSAutoresizingMaskOptions, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowOrderingMode, NSWorkspaceOpenConfiguration,
};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize, NSString, NSURL};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

pub static UNSEEN: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
pub struct Native {
    pub window: Retained<NSWindow>,
    pub view: Retained<NSView>,
}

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

pub fn view(window: &gpui::Window) -> Option<Retained<NSView>> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
    // SAFETY: GPUI hands out a pointer to its NSView, which lives as long as the window.
    unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) }
}

pub fn adopt(view: Retained<NSView>, radius: f64) -> Option<Native> {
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
    Some(Native { window, view })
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
    // SAFETY: GPUI's view is its layer's delegate and draws in `displayLayer:`.
    unsafe {
        let layer: *mut AnyObject = msg_send![&native.view, layer];
        let _: () = msg_send![&native.view, displayLayer: layer];
        let _: () = msg_send![class!(CATransaction), flush];
    }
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
