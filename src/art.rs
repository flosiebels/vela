//! Pictures drawn with AppKit: the icons of apps and file types, SF Symbols and Vela's own mark. GPUI
//! draws everything else; it has no access to system icons or symbols, so those
//! are rasterized here once and handed to it as bitmaps.

use gpui::RenderImage;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{AnyThread, class, msg_send};
use objc2_app_kit::{NSBezierPath, NSColor, NSFontWeightMedium, NSFontWeightRegular, NSGraphicsContext, NSImage, NSImageSymbolConfiguration, NSLineCapStyle, NSLineJoinStyle};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImage, kCGColorSpaceSRGB};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, LazyLock};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGBitmapContextCreate(data: *mut c_void, width: usize, height: usize, bits: usize, row_bytes: usize, space: &CGColorSpace, info: u32) -> Option<NonNull<CGContext>>;
}

struct Space(CFRetained<CGColorSpace>);
// SAFETY: a CGColorSpace is immutable and may be used from any thread.
unsafe impl Send for Space {}
unsafe impl Sync for Space {}

static SRGB: LazyLock<Option<Space>> = LazyLock::new(|| unsafe { CGColorSpace::with_name(Some(kCGColorSpaceSRGB)) }.map(Space));

pub type Image = CFRetained<CGImage>;
pub type Sprite = Arc<RenderImage>;

/// Pixels per point of everything drawn here (Retina).
const SCALE: f64 = 2.0;

/// Runs `draw` against a new BGRA bitmap of `width` x `height` points, origin
/// bottom left, and returns the bitmap's context and its pixels, top row first.
fn paint(width: f64, height: f64, draw: impl FnOnce()) -> Option<(CFRetained<CGContext>, Vec<u8>, u32, u32)> {
    let Space(space) = SRGB.as_ref()?;
    let (columns, rows) = ((width * SCALE) as usize, (height * SCALE) as usize);
    let mut pixels = vec![0u8; columns * rows * 4];
    let bgra = 2 | 2 << 12; // premultiplied alpha first, little endian
    // SAFETY: `pixels` is `columns * 4 * rows` writable bytes, and the heap block it owns
    // does not move when the Vec does; the +1 reference is adopted.
    let context = unsafe { CFRetained::from_raw(CGBitmapContextCreate(pixels.as_mut_ptr().cast(), columns, rows, 8, columns * 4, space, bgra)?) };
    CGContext::scale_ctm(Some(&context), SCALE, SCALE);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&NSGraphicsContext::graphicsContextWithCGContext_flipped(&context, false)));
    draw();
    NSGraphicsContext::restoreGraphicsState_class();
    Some((context, pixels, columns as u32, rows as u32))
}

/// A drawing as an image for AppKit.
fn bake(width: f64, height: f64, draw: impl FnOnce()) -> Option<Image> {
    let (context, _pixels, ..) = paint(width, height, draw)?;
    CGBitmapContextCreateImage(Some(&*context)) // copies the pixels
}

/// A drawing as a bitmap for GPUI, which wants alpha not multiplied into the colors.
fn sprite(width: f64, height: f64, draw: impl FnOnce()) -> Option<Sprite> {
    let (context, mut pixels, columns, rows) = paint(width, height, draw)?;
    drop(context);
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = pixel[3] as u32;
        if alpha > 0 && alpha < 255 {
            for channel in &mut pixel[..3] {
                *channel = (*channel as u32 * 255 / alpha).min(255) as u8;
            }
        }
    }
    let frame = image::Frame::new(image::RgbaImage::from_raw(columns, rows, pixels)?);
    Some(Arc::new(RenderImage::new(vec![frame])))
}

/// `image` in the middle of a square of `side` points.
fn centered(image: &NSImage, side: f64) -> Option<Sprite> {
    let size = image.size();
    sprite(side, side, || image.drawInRect(NSRect::new(NSPoint::new((side - size.width) / 2.0, (side - size.height) / 2.0), size)))
}

/// The icon of the file at `path`, as the Finder shows it, in a square of `side` points.
pub fn file_icon(path: &str, side: f64) -> Option<Sprite> {
    let image = file_image(path)?;
    centered(&image, side)
}

/// The icon of the file at `path`, as the Finder shows it and as AppKit takes it. A file Vela
/// may not touch (see `access::guarded`) gets the icon of its kind, which its name tells.
pub fn file_image(path: &str) -> Option<Retained<NSImage>> {
    if crate::access::guarded(path) {
        let kind = crate::learn::extension(path);
        // SAFETY: a class method that takes a string and returns a type or nil, and an instance method that takes that type.
        let icon: Retained<NSImage> = unsafe {
            let named: Option<Retained<AnyObject>> = if kind.is_empty() { msg_send![class!(UTType), typeWithIdentifier: &*NSString::from_str("public.folder")] } else { msg_send![class!(UTType), typeWithFilenameExtension: &*NSString::from_str(&kind)] };
            msg_send![&objc2_app_kit::NSWorkspace::sharedWorkspace(), iconForContentType: &*named?]
        };
        return Some(icon);
    }
    // A symlinked app (Safari is one) would get an alias badge on its icon.
    let real = std::fs::canonicalize(path).ok().and_then(|real| real.to_str().map(String::from)).unwrap_or_else(|| path.into());
    Some(objc2_app_kit::NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&real)))
}

/// An SF Symbol of `size` points in white or black of the given `opacity`, in the middle of a square of `side` points.
pub fn glyph(name: &str, size: f64, side: f64, white: bool, opacity: f64) -> Option<Sprite> {
    // SAFETY: the font weight constant is valid for the process lifetime.
    let style = NSImageSymbolConfiguration::configurationWithPointSize_weight(size, unsafe { NSFontWeightRegular })
        .configurationByApplyingConfiguration(&NSImageSymbolConfiguration::configurationWithHierarchicalColor(&NSColor::colorWithWhite_alpha(white as u8 as f64, opacity)));
    let symbol = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?.imageWithSymbolConfiguration(&style)?;
    centered(&symbol, side)
}

#[link(name = "UniformTypeIdentifiers", kind = "framework")]
unsafe extern "C" {}

/// The icon the Finder shows for files of the content type `kind`, such as "com.adobe.pdf".
/// It is the type's icon, not the file's own: the file is not touched, so no permission is needed.
pub fn type_icon(kind: &str, side: f64) -> Option<Sprite> {
    // SAFETY: a class method that takes a string and returns a type or nil, and an instance method that takes that type.
    let icon: Retained<NSImage> = unsafe {
        let named = |kind: &str| -> Option<Retained<AnyObject>> { msg_send![class!(UTType), typeWithIdentifier: &*NSString::from_str(kind)] };
        let kind = named(kind).or_else(|| named("public.data"))?;
        msg_send![&objc2_app_kit::NSWorkspace::sharedWorkspace(), iconForContentType: &*kind]
    };
    centered(&icon, side)
}

/// Vela's mark, a V, stroked in the current color in a square of `side` points
/// whose bottom left corner is `origin`.
fn mark(origin: NSPoint, side: f64) {
    let at = |x: f64, y: f64| NSPoint::new(origin.x + x * side / 24.0, origin.y + y * side / 24.0);
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(at(4.6, 19.2));
    path.lineToPoint(at(12.0, 4.8));
    path.lineToPoint(at(19.4, 19.2));
    path.setLineWidth(side * 3.3 / 24.0);
    path.setLineCapStyle(NSLineCapStyle::Round);
    path.setLineJoinStyle(NSLineJoinStyle::Round);
    path.stroke();
}

/// Fills the shape of a macOS icon, a rounded square in a square of `side` points, with a
/// gradient from `deep` at the bottom to `bright` at the top. Returns where the shape is.
fn plate(side: f64, deep: &NSColor, bright: &NSColor) -> NSRect {
    let margin = side * 0.1; // macOS icons leave this much room around their shape
    let body = NSRect::new(NSPoint::new(margin, margin), NSSize::new(side - 2.0 * margin, side - 2.0 * margin));
    let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(body, body.size.width * 0.225, body.size.width * 0.225);
    // SAFETY: NSGradient's initializer and drawing method, with two colors, a path and an angle in degrees.
    unsafe {
        let gradient: Allocated<AnyObject> = msg_send![class!(NSGradient), alloc];
        let gradient: Option<Retained<AnyObject>> = msg_send![gradient, initWithStartingColor: deep, endingColor: bright];
        if let Some(gradient) = gradient {
            let _: () = msg_send![&gradient, drawInBezierPath: &*shape, angle: 90.0f64];
        }
    }
    body
}

/// An SF Symbol in white on a rounded square of `color` (0xRRGGBB): an icon of the kind
/// System Settings gives its pages, which sits well next to the icons of apps.
pub fn tile(name: &str, color: u32, side: f64) -> Option<Sprite> {
    // SAFETY: the font weight constant is valid for the process lifetime.
    let style = NSImageSymbolConfiguration::configurationWithPointSize_weight(side * 0.44, unsafe { NSFontWeightMedium })
        .configurationByApplyingConfiguration(&NSImageSymbolConfiguration::configurationWithHierarchicalColor(&NSColor::whiteColor()));
    let symbol = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?.imageWithSymbolConfiguration(&style)?;
    let shade = |by: f64| {
        let channel = |shift: u32| ((color >> shift & 0xff) as f64 / 255.0 * by).min(1.0);
        NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), 1.0)
    };
    sprite(side, side, || {
        let (body, size) = (plate(side, &shade(0.86), &shade(1.1)), symbol.size());
        // A wide symbol is made smaller rather than let out of the square.
        let scale = (body.size.width * 0.72 / size.width.max(size.height)).min(1.0);
        let size = NSSize::new(size.width * scale, size.height * scale);
        symbol.drawInRect(NSRect::new(NSPoint::new((side - size.width) / 2.0, (side - size.height) / 2.0), size));
    })
}

/// Vela's icon: the mark in white on a rounded square of graphite.
fn draw_icon(side: f64) {
    let (deep, bright) = (NSColor::colorWithSRGBRed_green_blue_alpha(0.07, 0.07, 0.09, 1.0), NSColor::colorWithSRGBRed_green_blue_alpha(0.22, 0.23, 0.27, 1.0));
    let (body, margin) = (plate(side, &deep, &bright), side * 0.1);
    NSColor::whiteColor().setStroke();
    let mark_side = body.size.width * 0.66;
    mark(NSPoint::new(margin + (body.size.width - mark_side) / 2.0, margin + (body.size.width - mark_side) / 2.0 - body.size.width * 0.01), mark_side);
}

pub fn icon(side: f64) -> Option<Image> {
    bake(side, side, || draw_icon(side))
}

/// What the window of Vela.dmg shows behind its two icons (see dmg.sh): an arrow from Vela on the
/// left to the Applications folder on the right. Its middle is `x` points from the left of the
/// picture and `y` from its top, which is how the Finder counts.
pub fn backdrop(width: f64, height: f64, x: f64, y: f64) -> Option<Image> {
    bake(width, height, || {
        NSColor::colorWithSRGBRed_green_blue_alpha(0.96, 0.96, 0.97, 1.0).setFill();
        NSBezierPath::fillRect(NSRect::new(NSPoint::ZERO, NSSize::new(width, height)));
        let y = height - y;
        let path = NSBezierPath::bezierPath();
        path.moveToPoint(NSPoint::new(x - 30.0, y));
        path.lineToPoint(NSPoint::new(x + 30.0, y));
        path.moveToPoint(NSPoint::new(x + 12.0, y + 18.0));
        path.lineToPoint(NSPoint::new(x + 30.0, y));
        path.lineToPoint(NSPoint::new(x + 12.0, y - 18.0));
        path.setLineWidth(7.0);
        path.setLineCapStyle(NSLineCapStyle::Round);
        path.setLineJoinStyle(NSLineJoinStyle::Round);
        NSColor::colorWithSRGBRed_green_blue_alpha(0.07, 0.07, 0.09, 0.28).setStroke();
        path.stroke();
    })
}

pub fn icon_sprite(side: f64) -> Option<Sprite> {
    sprite(side, side, || draw_icon(side))
}

/// The mark as an image that takes the color of wherever AppKit shows it: the menu bar.
pub fn mark_image(side: f64) -> Option<Retained<NSImage>> {
    let image = bake(side, side, || {
        NSColor::blackColor().setStroke();
        mark(NSPoint::ZERO, side);
    })?;
    let image = NSImage::initWithCGImage_size(NSImage::alloc(), &image, NSSize::new(side, side));
    image.setTemplate(true);
    Some(image)
}
