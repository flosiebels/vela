//! What GPUI leaves out, done with AppKit on the windows GPUI creates: a
//! window that hides, shows and changes its height without being rebuilt, and
//! an application without a Dock icon.
//!
//! GPUI runs its own callbacks from AppKit's, and panics when one arrives while
//! another runs. So nothing here may be called from inside GPUI (a render, an
//! event handler, an `update`); such callers go through [`later`].

use gpui::{App, Hsla, Rgba};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{MainThreadMarker, class, msg_send, sel};
use objc2_app_kit::{NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSColor, NSColorSpace, NSView, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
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

/// Changes two things about the AppKit classes GPUI defines, before it uses them:
/// - GPUI makes every app a regular one, with a Dock icon and a menu bar. Vela has neither.
/// - AppKit moves a titled window back onto a screen. For screenshots it has to stay off all of them.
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
    }
}
