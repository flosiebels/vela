//! The launcher window: a borderless panel with a single view that handles
//! text input and draws the query, the results and the footer itself.
//!
//! Two deliberate departures from stock AppKit, both measured:
//! - No NSTextField. Its field editor costs more per keystroke than everything
//!   else here combined. The price is an input line that only edits at its end
//!   (type, delete, paste) and selects all or nothing.
//! - No `drawRect:`. AppKit would replay the drawing on the GPU and block the
//!   commit on it, which takes ~1.5 ms when the GPU was idle. Each frame is
//!   instead drawn on the CPU into a buffer shared with the window server.

use crate::index::{Action, Index, Kind};
use crate::lang::t;
use crate::{calc, config, settings};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Sel};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSBackingStoreType, NSBezierPath, NSColor, NSEvent,
    NSEventModifierFlags, NSEventType, NSFont, NSFontAttributeName, NSFontWeightMedium, NSFontWeightRegular, NSGraphicsContext, NSImage, NSImageSymbolConfiguration,
    NSPanel, NSPasteboard, NSPasteboardTypeString, NSPopUpMenuWindowLevel, NSScreen, NSTextInputClient, NSView, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CFType};
use objc2_core_graphics::{CGBitmapContextCreateImage, CGBlendMode, CGColor, CGColorSpace, CGContext, CGImage, kCGColorSpaceSRGB};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSNotFound, NSNumber, NSObjectProtocol, NSPoint, NSRange, NSRangePointer, NSRect, NSSize, NSString,
    NSURL, ns_string,
};
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::LazyLock;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

// Layout, in points. `y` grows downward from the top of the window.
const W: f64 = 680.0;
const INPUT_H: f64 = 56.0;
const ROW_H: f64 = 44.0;
const ROWS: usize = 8;
const PAD: f64 = 8.0;
const LIST_Y: f64 = INPUT_H + PAD;
const LIST_H: f64 = ROWS as f64 * ROW_H;
const FOOTER_H: f64 = 36.0;
const H: f64 = LIST_Y + LIST_H + PAD + FOOTER_H;
const ICON: f64 = 32.0;
const TEXT_X: f64 = 52.0; // left edge of the query text
const CARET_H: f64 = 26.0;
const TITLE_W: f64 = W - 260.0; // room for a row's title
const RADIUS: f64 = 20.0; // of the window's corners

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGBitmapContextCreate(data: *mut c_void, width: usize, height: usize, bits: usize, row_bytes: usize, space: &CGColorSpace, info: u32) -> Option<NonNull<CGContext>>;
}

struct Space(CFRetained<CGColorSpace>);
// SAFETY: a CGColorSpace is immutable and may be used from any thread.
unsafe impl Send for Space {}
unsafe impl Sync for Space {}

/// Everything is drawn in sRGB, which is what Core Animation assumes for an
/// untagged surface; the window server converts to the display on the GPU.
static SRGB: LazyLock<Option<Space>> = LazyLock::new(|| unsafe { CGColorSpace::with_name(Some(kCGColorSpaceSRGB)) }.map(Space));

/// Runs `draw` against a BGRA bitmap of `width` x `height` pixels, `scale`
/// pixels per point, origin bottom left. A null `pixels` lets CoreGraphics
/// allocate zeroed memory itself.
fn paint(pixels: *mut c_void, row_bytes: usize, width: usize, height: usize, scale: f64, draw: impl FnOnce(&CGContext)) -> Option<CFRetained<CGContext>> {
    let Space(space) = SRGB.as_ref()?;
    let bgra = 2 | 2 << 12; // premultiplied alpha first, little endian
    // SAFETY: `pixels` is null or `row_bytes * height` writable bytes that outlive the context; the +1 reference is adopted.
    let context = unsafe { CFRetained::from_raw(CGBitmapContextCreate(pixels, width, height, 8, row_bytes, space, bgra)?) };
    CGContext::scale_ctm(Some(&context), scale, scale);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&NSGraphicsContext::graphicsContextWithCGContext_flipped(&context, false)));
    draw(&context);
    NSGraphicsContext::restoreGraphicsState_class();
    Some(context)
}

type Image = CFRetained<CGImage>;

/// Draws something once into a small image in the frame's own pixel format.
/// Putting that image into a frame later is a plain copy: no path filling, no
/// text layout, no scaling, no color conversion.
fn bake(width: f64, height: f64, draw: impl FnOnce(&CGContext)) -> Option<Image> {
    let scale = 2.0; // Retina
    CGBitmapContextCreateImage(Some(&*paint(std::ptr::null_mut(), 0, (width * scale) as usize, (height * scale) as usize, scale, draw)?))
}

/// An image of `side` x `side` points with `image` in its middle.
fn centered(image: &NSImage, side: f64) -> Option<Image> {
    let size = image.size();
    bake(side, side, |_| image.drawInRect(NSRect::new(NSPoint::new((side - size.width) / 2.0, (side - size.height) / 2.0), size)))
}

/// An SF Symbol.
fn glyph(name: &str, size: f64, color: &NSColor) -> Option<Retained<NSImage>> {
    // SAFETY: the font weight constant is valid for the process lifetime.
    let style = NSImageSymbolConfiguration::configurationWithPointSize_weight(size, unsafe { NSFontWeightRegular })
        .configurationByApplyingConfiguration(&NSImageSymbolConfiguration::configurationWithHierarchicalColor(color));
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?.imageWithSymbolConfiguration(&style)
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    static IOSurfacePropertyKeyWidth: &'static NSString;
    static IOSurfacePropertyKeyHeight: &'static NSString;
    static IOSurfacePropertyKeyBytesPerElement: &'static NSString;
    static IOSurfacePropertyKeyPixelFormat: &'static NSString;
}

/// Frame buffers shared with the window server. A frame is drawn straight into
/// one and handed over as the layer's contents, so no pixel is ever copied.
struct Frames {
    scale: f64,
    pool: Vec<Retained<AnyObject>>, // IOSurfaces
    front: usize,                   // the one on screen
}

impl Frames {
    const POOL: usize = 3; // on screen, queued in the window server, being drawn

    /// Allocates the buffers for a display with `scale` pixels per point.
    fn reserve(&mut self, scale: f64) {
        if self.scale != scale {
            (self.scale, self.front) = (scale, 0);
            self.pool.clear();
        }
        while self.pool.len() < Self::POOL {
            let number = |value: f64| NSNumber::new_usize(value as usize);
            // SAFETY: documented IOSurface property keys, with numbers as values.
            let keys = unsafe { [IOSurfacePropertyKeyWidth, IOSurfacePropertyKeyHeight, IOSurfacePropertyKeyBytesPerElement, IOSurfacePropertyKeyPixelFormat] };
            let values = [number(W * scale), number(H * scale), number(4.0), number(u32::from_be_bytes(*b"BGRA") as f64)];
            // SAFETY: `initWithProperties:` takes a dictionary and returns an owned surface or nil.
            let surface: Option<Retained<AnyObject>> = unsafe {
                let allocated: Allocated<AnyObject> = msg_send![class!(IOSurface), alloc];
                msg_send![allocated, initWithProperties: &*NSDictionary::from_retained_objects(&keys, &values)]
            };
            match surface {
                Some(surface) => self.pool.push(surface),
                None => break,
            }
        }
    }

    /// Draws a frame into a buffer the window server is not reading and returns that buffer.
    fn render(&mut self, scale: f64, draw: impl FnOnce(&CGContext)) -> Option<&AnyObject> {
        self.reserve(scale);
        let height = (H * scale) as usize;
        // SAFETY: documented IOSurface messages, with the argument and return types of their declarations.
        unsafe {
            let idle = |i: &usize| *i != self.front && !msg_send![&*self.pool[*i], isInUse];
            let next = (0..self.pool.len()).find(idle).unwrap_or((self.front + 1) % self.pool.len().max(1));
            let surface = &**self.pool.get(next)?;
            let _: i32 = msg_send![surface, lockWithOptions: 0u32, seed: std::ptr::null_mut::<u32>()];
            let (pixels, row_bytes): (*mut c_void, isize) = (msg_send![surface, baseAddress], msg_send![surface, bytesPerRow]);
            std::ptr::write_bytes(pixels.cast::<u8>(), 0, row_bytes as usize * height);
            paint(pixels, row_bytes as usize, (W * scale) as usize, height, scale, draw);
            let _: i32 = msg_send![surface, unlockWithOptions: 0u32, seed: std::ptr::null_mut::<u32>()];
            self.front = next;
            Some(surface)
        }
    }
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    static kCTForegroundColorFromContextAttributeName: &'static NSString;
    fn CTLineCreateWithAttributedString(string: &NSAttributedString) -> Option<NonNull<CFType>>;
    fn CTLineCreateTruncatedLine(line: &CFType, width: f64, truncation: u32, token: Option<&CFType>) -> Option<NonNull<CFType>>;
    fn CTLineGetTypographicBounds(line: &CFType, ascent: *mut f64, descent: *mut f64, leading: *mut f64) -> f64;
    fn CTLineDraw(line: &CFType, context: &CGContext);
}

/// A font, as text attributes. The color is left to whoever draws.
type Attrs = Retained<NSDictionary<NSString, AnyObject>>;

fn font(size: f64, weight: f64) -> Attrs {
    let (font, yes): (&AnyObject, &AnyObject) = (&NSFont::systemFontOfSize_weight(size, weight), &NSNumber::new_bool(true));
    // SAFETY: the attribute name constants are valid for the process lifetime.
    NSDictionary::from_slices(&unsafe { [NSFontAttributeName, kCTForegroundColorFromContextAttributeName] }, &[font, yes])
}

/// A laid-out line of text. Laying text out costs far more than drawing the
/// result, so every line that can be shown again is kept.
struct Line {
    line: CFRetained<CFType>, // a CTLine
    width: f64,
    ascent: f64,
    descent: f64,
}

impl Line {
    /// Lays out `text`, cut off with an ellipsis if it is wider than `limit`.
    fn new(text: &str, attrs: &Attrs, limit: f64) -> Option<Line> {
        // SAFETY: the dictionary holds text attributes, and each +1 reference CoreText returns is adopted exactly once.
        unsafe {
            let make = |text: &str| {
                let string = NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &NSString::from_str(text), Some(attrs));
                CTLineCreateWithAttributedString(&string).map(|line| CFRetained::from_raw(line))
            };
            let measure = |line: &CFType| CTLineGetTypographicBounds(line, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
            let mut line = make(text)?;
            if measure(&line) > limit {
                line = CFRetained::from_raw(CTLineCreateTruncatedLine(&line, limit, 1, make("…").as_deref())?);
            }
            let (mut ascent, mut descent) = (0.0, 0.0);
            let width = CTLineGetTypographicBounds(&line, &mut ascent, &mut descent, std::ptr::null_mut());
            Some(Line { line, width, ascent, descent })
        }
    }
}

/// Draws `line` from `x` rightward, centered vertically in the band of `height` above `bottom`.
fn put(context: &CGContext, line: &Line, color: &NSColor, x: f64, bottom: f64, height: f64) {
    color.setFill();
    CGContext::set_text_position(Some(context), x, bottom + (height - line.ascent - line.descent) / 2.0 + line.descent);
    // SAFETY: `line` holds a CTLine.
    unsafe { CTLineDraw(&line.line, context) };
}

/// Vela's mark, a mainsail and a jib over a hull, filled with the current color
/// in a square of `side` points whose bottom left corner is `origin`.
pub fn mark(origin: NSPoint, side: f64) {
    let at = |x: f64, y: f64| NSPoint::new(origin.x + x * side / 24.0, origin.y + y * side / 24.0);
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(at(12.6, 22.0)); // mainsail
    path.curveToPoint_controlPoint1_controlPoint2(at(21.2, 7.6), at(17.8, 18.6), at(20.6, 12.6));
    path.lineToPoint(at(12.6, 7.6));
    path.closePath();
    path.moveToPoint(at(10.6, 18.4)); // jib
    path.curveToPoint_controlPoint1_controlPoint2(at(3.4, 7.6), at(8.8, 14.4), at(6.2, 10.4));
    path.lineToPoint(at(10.6, 7.6));
    path.closePath();
    path.moveToPoint(at(2.4, 5.6)); // hull
    path.lineToPoint(at(21.6, 5.6));
    path.curveToPoint_controlPoint1_controlPoint2(at(16.4, 2.0), at(20.6, 3.4), at(18.6, 2.0));
    path.lineToPoint(at(7.6, 2.0));
    path.curveToPoint_controlPoint1_controlPoint2(at(2.4, 5.6), at(5.4, 2.0), at(3.4, 3.4));
    path.closePath();
    path.fill();
}

struct Ui {
    mtm: MainThreadMarker,
    panel: Retained<Panel>,
    canvas: Retained<Canvas>,
    glass: Retained<NSView>, // the window's background
    large: Attrs,  // the query
    medium: Attrs, // row titles
    small: Attrs,  // row details, footer
}

struct Model {
    index: Index,
    query: String,
    marked: String,        // input-method composition in progress, shown after the query
    all: bool,             // the whole query is selected: typing replaces it
    caret: f64,            // x position of the caret as last drawn
    hits: Vec<(i32, u32)>, // (score, entry index), best first
    calc: Option<String>,  // shown as an extra first row
    sel: usize,
    offset: f64,                                // how far the list is scrolled, in points
    target: f64,                                // where it is gliding to
    bar: f64,                                   // opacity of the scrollbar, which shows while scrolling
    scrolled: Option<Instant>,                  // when the list was last scrolled
    hover: Option<Option<usize>>,               // the row the pointer was last seen on; unknown after showing
    icons: Vec<Option<Image>>,                  // per entry
    titles: Vec<Option<Line>>,                  // per entry
    labels: HashMap<&'static str, Line>,        // fixed texts
    art: HashMap<&'static str, Option<Image>>,  // fixed images: glyphs, the selection, footers
    rendered: Receiver<(usize, Icon)>,          // app icons arriving from the worker thread
}

/// What a result row shows.
enum Row {
    Calc,
    Entry(usize),
}

struct Icon(Image);
// SAFETY: a CGImage is immutable, and the worker thread never touches it again after sending it.
unsafe impl Send for Icon {}

/// Rasterizes every app icon on a worker thread, most used apps first. Asking
/// the system for an icon takes milliseconds; drawing the bitmap takes microseconds.
fn render_icons(index: &Index) -> Receiver<(usize, Icon)> {
    let apps = index.entries.iter().enumerate().filter_map(|(i, e)| match &e.kind {
        Kind::App(path) => Some((e.uses, i, path.clone())),
        Kind::Command(_) => None,
    });
    let mut apps: Vec<(u32, usize, String)> = apps.collect();
    apps.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        for (_, i, path) in apps {
            let sent = objc2::rc::autoreleasepool(|_| {
                // A symlinked app (Safari is one) would get an alias badge on its icon.
                let real = std::fs::canonicalize(&path).ok().and_then(|real| real.to_str().map(String::from)).unwrap_or(path);
                let icon = centered(&NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&real)), ICON)?;
                sender.send((i, Icon(icon))).ok()
            });
            if sent.is_none() {
                break; // the index was reloaded and this batch is no longer wanted
            }
        }
    });
    receiver
}

impl Model {
    fn new(index: Index) -> Model {
        Model {
            icons: vec![None; index.entries.len()],
            titles: std::iter::repeat_with(|| None).take(index.entries.len()).collect(),
            labels: HashMap::new(),
            art: HashMap::new(),
            rendered: render_icons(&index),
            index,
            query: String::new(),
            marked: String::new(),
            all: false,
            caret: TEXT_X,
            hits: Vec::new(),
            calc: None,
            sel: 0,
            offset: 0.0,
            target: 0.0,
            bar: 0.0,
            scrolled: None,
            hover: None,
        }
    }

    fn rows(&self) -> usize {
        self.hits.len() + self.calc.is_some() as usize
    }

    /// The farthest the list can be scrolled.
    fn limit(&self) -> f64 {
        self.rows().saturating_sub(ROWS) as f64 * ROW_H
    }

    /// Moves the list `dt` seconds closer to its target: fast at first, then easing in.
    /// Returns whether anything changed on screen, and whether everything has come to rest.
    fn step(&mut self, dt: f64) -> (bool, bool) {
        let before = (self.offset, self.bar);
        let gap = self.target - self.offset;
        self.offset = if gap.abs() < 0.3 { self.target } else { self.offset + gap * (1.0 - (-dt / 0.055).exp()) };
        let resting = self.offset == self.target && self.scrolled.is_none_or(|at| at.elapsed().as_secs_f64() > 0.8);
        self.bar = if resting { (self.bar - dt / 0.25).max(0.0) } else { 1.0 };
        (before != (self.offset, self.bar), resting && self.bar == 0.0)
    }

    fn row(&self, row: usize) -> Option<Row> {
        let offset = self.calc.is_some() as usize;
        if row < offset { Some(Row::Calc) } else { self.hits.get(row - offset).map(|hit| Row::Entry(hit.1 as usize)) }
    }

    /// Makes entry `i` ready to draw: its title laid out, and its icon if that is not the worker's job.
    fn prepare(&mut self, i: usize, ui: &Ui) {
        let entry = &self.index.entries[i];
        if self.titles[i].is_none() {
            self.titles[i] = Line::new(&entry.name, &ui.medium, TITLE_W);
        }
        if let (Kind::Command(command), None) = (&entry.kind, &self.icons[i]) {
            self.icons[i] = glyph(command.symbol, 20.0, &NSColor::labelColor()).and_then(|symbol| centered(&symbol, ICON));
        }
    }

    /// A fixed image, made on first use.
    fn art(&mut self, name: &'static str, make: impl FnOnce() -> Option<Image>) -> Option<&CGImage> {
        self.art.entry(name).or_insert_with(make).as_deref()
    }
}

fn label<'a>(labels: &'a mut HashMap<&'static str, Line>, text: &'static str, attrs: &Attrs) -> &'a Line {
    labels.entry(text).or_insert_with(|| Line::new(text, attrs, W).expect("text layout"))
}

// AppKit calls back into this file (drawing, key handling), so AppKit objects
// and model are kept apart: no model borrow is ever held across an AppKit call
// that can re-enter.
thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
    static MODEL: RefCell<Model> = RefCell::new(Model::new(Index::with(Vec::new())));
    static FRAMES: RefCell<Frames> = const { RefCell::new(Frames { scale: 0.0, pool: Vec::new(), front: 0 }) };
    static TIMER: RefCell<Option<(Retained<AnyObject>, Instant)>> = const { RefCell::new(None) }; // while the list glides: the timer, and its last tick
}

fn with_ui(f: impl FnOnce(&Ui)) {
    UI.with(|ui| ui.get().map(f));
}

define_class!(
    // SAFETY: NSPanel allows subclassing; Panel has no ivars and no Drop.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "VelaPanel"]
    struct Panel;

    impl Panel {
        /// Borderless windows refuse key status unless told otherwise.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        /// Clicking anywhere else dismisses the launcher.
        #[unsafe(method(resignKeyWindow))]
        fn resign_key(&self) {
            let _: () = unsafe { msg_send![super(self), resignKeyWindow] };
            hide();
        }
    }
);

define_class!(
    // SAFETY: NSView allows subclassing; Canvas has no ivars and no Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "VelaCanvas"]
    struct Canvas;

    impl Canvas {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        /// Called instead of `drawRect:` whenever the view needs display.
        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            let scale = self.window().map_or(2.0, |window| window.backingScaleFactor());
            FRAMES.with_borrow_mut(|frames| {
                let frame = frames.render(scale, |context| with_ui(|ui| MODEL.with_borrow_mut(|m| draw(ui, m, context))));
                // SAFETY: an IOSurface is a valid value for CALayer.contents.
                unsafe {
                    let layer: *mut AnyObject = msg_send![self, layer];
                    let _: () = msg_send![layer, setContents: frame];
                }
            });
        }

        /// Light or dark mode changed: everything baked in the old colors is stale.
        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn appearance_changed(&self) {
            MODEL.with_borrow_mut(|m| {
                for (icon, entry) in m.icons.iter_mut().zip(&m.index.entries) {
                    if matches!(entry.kind, Kind::Command(_)) {
                        *icon = None;
                    }
                }
                m.art.clear();
            });
            with_ui(|ui| tint(&ui.glass));
            self.setNeedsDisplay(true);
        }

        /// One step of the scroll animation, called by the timer once per screen refresh.
        #[unsafe(method(tick:))]
        fn tick(&self, timer: &AnyObject) {
            // Timers fire late now and then, so the step is as long as the time that really passed.
            let passed = TIMER.with_borrow_mut(|timer| timer.as_mut().map(|(_, last)| std::mem::replace(last, Instant::now()).elapsed().as_secs_f64()));
            let (changed, done) = MODEL.with_borrow_mut(|m| m.step(passed.unwrap_or(0.0).min(0.05)));
            if changed {
                self.setNeedsDisplay(true);
            }
            if done {
                let _: () = unsafe { msg_send![timer, invalidate] }; // nothing runs while nothing moves
                TIMER.set(None);
            }
        }

        #[unsafe(method(redraw))]
        fn redraw(&self) {
            self.setNeedsDisplay(true);
        }

        /// Keys go through the input system, which calls back into the
        /// NSTextInputClient methods below; dead keys and input methods work.
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.interpretKeyEvents(&NSArray::from_slice(&[event]));
        }

        /// Command shortcuts. There is no menu bar to provide them.
        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            let command = event.modifierFlags().contains(NSEventModifierFlags::Command);
            let key = event.charactersIgnoringModifiers().map(|key| key.to_string()).unwrap_or_default();
            match (command, key.as_str(), event.keyCode()) {
                (true, "a", _) => {
                    select(true);
                    true
                }
                (true, "c" | "x", _) => {
                    let selected = MODEL.with_borrow(|m| m.all.then(|| m.query.clone()));
                    if let Some(text) = selected {
                        copy_text(&text);
                        if key == "x" {
                            edit(|_| ()); // replaces the selection with nothing
                        }
                    }
                    true
                }
                (true, "v", _) => {
                    // SAFETY: the pasteboard type constant is valid for the process lifetime.
                    let text = NSPasteboard::generalPasteboard().stringForType(unsafe { NSPasteboardTypeString });
                    edit(|query| query.extend(text.map(|t| t.to_string()).unwrap_or_default().chars().filter(|c| !c.is_control())));
                    true
                }
                (true, _, 36) => {
                    reveal();
                    true
                }
                (true, ",", _) => {
                    hide();
                    settings::open();
                    true
                }
                (true, "w", _) => {
                    hide();
                    true
                }
                _ => false,
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(row) = self.row_at(event) {
                MODEL.with_borrow_mut(|m| m.sel = row);
                activate();
            }
        }

        /// The pointer selects the row it moves onto. Resting on a row does
        /// nothing, so the keyboard keeps control while the pointer just lies there.
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let row = self.row_at(event);
            let changed = MODEL.with_borrow_mut(|m| {
                let entered = m.hover.is_some_and(|before| before != row);
                m.hover = Some(row);
                match row {
                    Some(row) if entered && m.sel != row => {
                        m.sel = row;
                        true
                    }
                    _ => false,
                }
            });
            if changed {
                self.setNeedsDisplay(true);
            }
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let (precise, delta) = (event.hasPreciseScrollingDeltas(), event.scrollingDeltaY());
            MODEL.with_borrow_mut(|m| {
                if precise {
                    // A trackpad reports points and eases by itself: follow it exactly.
                    m.target = (m.target - delta).clamp(0.0, m.limit());
                    m.offset = m.target;
                } else {
                    // A wheel reports rows: glide there.
                    m.target = (m.target - delta * ROW_H).clamp(0.0, m.limit());
                }
                // The selection stays among the rows that are fully in view.
                let (first, end) = ((m.target / ROW_H).ceil() as usize, ((m.target + LIST_H) / ROW_H) as usize);
                m.sel = m.sel.clamp(first, end.saturating_sub(1).max(first)).min(m.rows().saturating_sub(1));
                m.scrolled = Some(Instant::now());
            });
            animate();
            self.setNeedsDisplay(true);
        }
    }

    unsafe impl NSObjectProtocol for Canvas {}

    unsafe impl NSTextInputClient for Canvas {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, text: &AnyObject, _replace: NSRange) {
            let text = plain(text);
            edit(|query| query.extend(text.chars().filter(|c| !c.is_control())));
        }

        #[unsafe(method(doCommandBySelector:))]
        fn do_command(&self, command: Sel) {
            let page = ROWS as isize - 1;
            if command == sel!(moveDown:) || command == sel!(insertTab:) {
                move_selection(1);
            } else if command == sel!(moveUp:) || command == sel!(insertBacktab:) {
                move_selection(-1);
            } else if command == sel!(scrollPageDown:) || command == sel!(pageDown:) {
                move_selection(page);
            } else if command == sel!(scrollPageUp:) || command == sel!(pageUp:) {
                move_selection(-page);
            } else if command == sel!(selectAll:) {
                select(true);
            } else if [sel!(moveLeft:), sel!(moveRight:), sel!(moveToBeginningOfLine:), sel!(moveToEndOfLine:)].contains(&command) {
                select(false); // the caret is always at the end
            } else if command == sel!(insertNewline:) {
                activate();
            } else if command == sel!(cancelOperation:) {
                hide();
            } else if command == sel!(deleteBackward:) {
                edit(|query| {
                    query.pop();
                });
            } else if command == sel!(deleteWordBackward:) {
                edit(|query| query.truncate(query.trim_end().rfind(' ').map_or(0, |space| space + 1)));
            } else if command == sel!(deleteToBeginningOfLine:) {
                edit(String::clear);
            }
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(&self, text: &AnyObject, _selected: NSRange, _replace: NSRange) {
            MODEL.with_borrow_mut(|m| {
                if std::mem::take(&mut m.all) {
                    m.query.clear(); // the composition replaces the selection
                }
                m.marked = plain(text);
            });
            refresh();
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            if MODEL.with_borrow(|m| !m.marked.is_empty()) {
                edit(|_| ()); // keeps what was composed so far
            }
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            MODEL.with_borrow(|m| match (m.query.encode_utf16().count(), m.all) {
                (length, true) => NSRange::new(0, length),
                (length, false) => NSRange::new(length, 0),
            })
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            MODEL.with_borrow(|m| match m.marked.encode_utf16().count() {
                0 => NSRange::new(NSNotFound as usize, 0),
                length => NSRange::new(m.query.encode_utf16().count(), length),
            })
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            MODEL.with_borrow(|m| !m.marked.is_empty())
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring(&self, _range: NSRange, _actual: NSRangePointer) -> Option<Retained<NSAttributedString>> {
            None
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes(&self) -> Retained<NSArray<NSString>> {
            NSArray::new()
        }

        /// Where an input method should put its candidate window: at the caret.
        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect(&self, _range: NSRange, _actual: NSRangePointer) -> NSRect {
            let caret = NSRect::new(NSPoint::new(MODEL.with_borrow(|m| m.caret), (INPUT_H - CARET_H) / 2.0), NSSize::new(2.0, CARET_H));
            let in_window = self.convertRect_toView(caret, None);
            self.window().map_or(in_window, |window| window.convertRectToScreen(in_window))
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index(&self, _point: NSPoint) -> usize {
            NSNotFound as usize
        }
    }
);

impl Canvas {
    /// The result row under the pointer.
    fn row_at(&self, event: &NSEvent) -> Option<usize> {
        let y = self.convertPoint_fromView(event.locationInWindow(), None).y - LIST_Y;
        MODEL.with_borrow(|m| (0.0..LIST_H).contains(&y).then(|| ((y + m.offset) / ROW_H) as usize).filter(|row| *row < m.rows()))
    }
}

/// The text of an NSString or NSAttributedString, which is what input methods send.
fn plain(text: &AnyObject) -> String {
    match text.downcast_ref::<NSAttributedString>() {
        Some(attributed) => attributed.string().to_string(),
        None => text.downcast_ref::<NSString>().map(|s| s.to_string()).unwrap_or_default(),
    }
}

/// Builds the (hidden) window. Everything is created up front so that showing
/// it later is only an order-front. `index` is scanned on another thread
/// meanwhile and collected at the end.
pub fn init(mtm: MainThreadMarker, index: std::thread::JoinHandle<Index>) {
    let frame = NSRect::new(NSPoint::ZERO, NSSize::new(W, H));
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<Panel> = unsafe {
        msg_send![Panel::alloc(mtm), initWithContentRect: frame, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false]
    };
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setAcceptsMouseMovedEvents(true);
    unsafe { panel.setReleasedWhenClosed(false) };

    let glass = backdrop(mtm, frame, RADIUS);

    // The canvas lies on top of the glass, not inside it: views inside a visual effect view
    // get its "vibrant" appearance, whose colors are too faint when drawn without vibrancy.
    let canvas: Retained<Canvas> = unsafe { msg_send![Canvas::alloc(mtm), initWithFrame: frame] };
    let content = NSView::initWithFrame(NSView::alloc(mtm), frame);
    content.setWantsLayer(true);
    // SAFETY: CALayer properties, set with the types they are declared with.
    unsafe {
        // Rounds everything, including the shape the window's shadow is cast from.
        let layer: Option<Retained<AnyObject>> = msg_send![&content, layer];
        if let Some(layer) = layer {
            let _: () = msg_send![&layer, setCornerRadius: RADIUS];
            let _: () = msg_send![&layer, setMasksToBounds: true];
        }
    }
    content.addSubview(&glass);
    content.addSubview(&canvas);
    panel.setContentView(Some(&content));
    panel.makeFirstResponder(Some(&canvas));

    // SAFETY: the font weight constants are valid for the process lifetime.
    let (regular, medium) = unsafe { (NSFontWeightRegular, NSFontWeightMedium) };
    let ui = Ui { mtm, panel, canvas, glass, large: font(22.0, regular), medium: font(15.0, medium), small: font(12.0, regular) };
    UI.with(|cell| cell.set(ui).ok());
    theme();
    with_ui(|ui| tint(&ui.glass));
    MODEL.set(Model::new(index.join().unwrap_or_else(|_| Index::load())));
    refresh();
}

/// A translucent background for a window: Liquid Glass where the system has it
/// (macOS 26 and later), frosted glass elsewhere. A `radius` rounds its corners.
pub fn backdrop(mtm: MainThreadMarker, frame: NSRect, radius: f64) -> Retained<NSView> {
    if let Some(class) = AnyClass::get(c"NSGlassEffectView") {
        // SAFETY: an NSView subclass, with its corner radius as a CGFloat.
        return unsafe {
            let glass: Allocated<NSView> = msg_send![class, alloc];
            let glass: Retained<NSView> = msg_send![glass, initWithFrame: frame];
            let _: () = msg_send![&glass, setCornerRadius: radius];
            glass
        };
    }
    let glass = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
    glass.setMaterial(NSVisualEffectMaterial::Popover);
    glass.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    glass.setState(NSVisualEffectState::Active);
    glass.setWantsLayer(true);
    // SAFETY: CALayer properties, set with the types they are declared with.
    unsafe {
        let layer: Option<Retained<AnyObject>> = msg_send![&glass, layer];
        if let Some(layer) = layer.filter(|_| radius > 0.0) {
            let _: () = msg_send![&layer, setCornerRadius: radius];
            let _: () = msg_send![&layer, setMasksToBounds: true];
            // A hairline that sets the window off against any background, light or dark.
            let edge: *const CGColor = msg_send![&NSColor::colorWithWhite_alpha(0.5, 0.35), CGColor];
            let _: () = msg_send![&layer, setBorderColor: edge];
            let _: () = msg_send![&layer, setBorderWidth: 0.5f64];
        }
    }
    Retained::into_super(glass)
}

/// Tints Liquid Glass so that text stays readable on it: nearly black in dark
/// mode, white in light mode. Frosted glass does that by itself.
pub fn tint(glass: &NSView) {
    // SAFETY: the appearance names are valid for the process lifetime, and the tint of an NSGlassEffectView is an NSColor.
    unsafe {
        if msg_send![glass, respondsToSelector: sel!(setTintColor:)] {
            let names = NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]);
            // Glass picks its own appearance from what lies behind it, so the view around it is asked.
            let around = glass.superview();
            let appearance = around.as_deref().unwrap_or(glass).effectiveAppearance();
            let dark = appearance.bestMatchFromAppearancesWithNames(&names).is_some_and(|name| &*name == NSAppearanceNameDarkAqua);
            let tint = if dark { NSColor::colorWithWhite_alpha(0.06, 0.5) } else { NSColor::colorWithWhite_alpha(1.0, 0.45) };
            let _: () = msg_send![glass, setTintColor: &*tint];
        }
    }
}

/// Vela's icon: the mark in white on a rounded square that runs from deep blue up to cyan.
pub fn icon(side: f64) -> Option<Image> {
    bake(side, side, |_| {
        let margin = side * 0.1; // macOS icons leave this much room around their shape
        let body = NSRect::new(NSPoint::new(margin, margin), NSSize::new(side - 2.0 * margin, side - 2.0 * margin));
        let shape = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(body, body.size.width * 0.225, body.size.width * 0.225);
        let (deep, bright) = (NSColor::colorWithSRGBRed_green_blue_alpha(0.07, 0.13, 0.42, 1.0), NSColor::colorWithSRGBRed_green_blue_alpha(0.16, 0.66, 0.90, 1.0));
        // SAFETY: NSGradient's initializer and drawing method, with two colors, a path and an angle in degrees.
        unsafe {
            let gradient: Allocated<AnyObject> = msg_send![class!(NSGradient), alloc];
            let gradient: Option<Retained<AnyObject>> = msg_send![gradient, initWithStartingColor: &*deep, endingColor: &*bright];
            if let Some(gradient) = gradient {
                let _: () = msg_send![&gradient, drawInBezierPath: &*shape, angle: 90.0f64];
            }
        }
        NSColor::whiteColor().setFill();
        let sail = body.size.width * 0.62;
        mark(NSPoint::new(margin + (body.size.width - sail) / 2.0, margin + (body.size.width - sail) / 2.0), sail);
    })
}

/// The mark alone, as an image that takes the color of wherever it is shown.
pub fn mark_image(side: f64) -> Option<Retained<NSImage>> {
    let image = picture(bake(side, side, |_| {
        NSColor::blackColor().setFill();
        mark(NSPoint::ZERO, side);
    })?, side);
    image.setTemplate(true);
    Some(image)
}

/// An image of `side` points for AppKit to show.
pub fn picture(image: Image, side: f64) -> Retained<NSImage> {
    NSImage::initWithCGImage_size(NSImage::alloc(), &image, NSSize::new(side, side))
}

/// Starts the timer that moves the list to where it should be, one step per
/// screen refresh. It exists only while something moves: at rest Vela has no timer of any kind.
fn animate() {
    with_ui(|ui| {
        TIMER.with_borrow_mut(|timer| {
            timer.get_or_insert_with(|| {
                let rate = ui.panel.screen().map_or(60, |screen| screen.maximumFramesPerSecond()).max(30) as f64;
                // SAFETY: a repeating NSTimer that calls `tick:` on the canvas, scheduled on the main run loop.
                let timer: Retained<AnyObject> = unsafe {
                    msg_send![class!(NSTimer), timerWithTimeInterval: 1.0 / rate, target: &*ui.canvas, selector: sel!(tick:), userInfo: std::ptr::null::<AnyObject>(), repeats: true]
                };
                let main: Retained<AnyObject> = unsafe { msg_send![class!(NSRunLoop), mainRunLoop] };
                let _: () = unsafe { msg_send![&main, addTimer: &*timer, forMode: ns_string!("kCFRunLoopCommonModes")] };
                (timer, Instant::now())
            });
        });
    });
}

/// Applies the light, dark or automatic appearance from the settings to every window.
pub fn theme() {
    with_ui(|ui| {
        // SAFETY: the appearance name constants are valid for the process lifetime.
        let name = match config::get().theme {
            1 => Some(unsafe { NSAppearanceNameAqua }),
            2 => Some(unsafe { NSAppearanceNameDarkAqua }),
            _ => None,
        };
        NSApplication::sharedApplication(ui.mtm).setAppearance(name.and_then(NSAppearance::appearanceNamed).as_deref());
    });
}

/// Scans the apps again and starts over, after a setting that shapes the results changed.
pub fn reload() {
    MODEL.set(Model::new(Index::load()));
    refresh();
}

/// Does right after launch what would otherwise make the first keystrokes
/// and the first few frames slow. Everything here also happens on demand.
pub fn warm() {
    with_ui(|ui| {
        FRAMES.with_borrow_mut(|frames| frames.reserve(ui.panel.backingScaleFactor()));
        // SAFETY: colors resolve against the "current" appearance, which outside of drawing
        // need not be the window's; the selector is checked because it is deprecated.
        unsafe {
            if msg_send![class!(NSAppearance), respondsToSelector: sel!(setCurrentAppearance:)] {
                let appearance: Retained<NSAppearance> = msg_send![&ui.canvas, effectiveAppearance];
                let _: () = msg_send![class!(NSAppearance), setCurrentAppearance: &*appearance];
                MODEL.with_borrow_mut(|m| {
                    (0..m.index.entries.len()).for_each(|i| m.prepare(i, ui));
                    for (action, finder) in [(t("Open"), true), (t("Run"), false), (t("Copy"), false), ("", false)] {
                        m.art(action, || footer(ui, action, finder));
                    }
                    for (text, attrs) in [(t("Application"), &ui.small), (t("Command"), &ui.small), (t("Calculator"), &ui.small), (t("No results"), &ui.medium)] {
                        label(&mut m.labels, text, attrs);
                    }
                });
            }
        }
        // The first key event through the input system loads keyboard layouts
        // and input methods. Escape is safe to send: it hides a hidden window.
        let none = ns_string!("");
        let escape = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0, ui.panel.windowNumber(), None, none, none, false, 53,
        );
        escape.map(|escape| ui.canvas.interpretKeyEvents(&NSArray::from_retained_slice(&[escape])));
    });
}

/// Applies a change to the query (ending any composition) and searches again.
/// A selected query is replaced by whatever the change puts in.
fn edit(change: impl FnOnce(&mut String)) {
    MODEL.with_borrow_mut(|m| {
        if std::mem::take(&mut m.all) {
            m.query.clear();
        }
        let composed = std::mem::take(&mut m.marked);
        m.query.push_str(&composed);
        change(&mut m.query);
    });
    refresh();
}

/// Selects the whole query, or nothing.
fn select(all: bool) {
    MODEL.with_borrow_mut(|m| m.all = all && !m.query.is_empty() && m.marked.is_empty());
    with_ui(|ui| ui.canvas.setNeedsDisplay(true));
}

fn copy_text(text: &str) {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    // SAFETY: the pasteboard type constant is valid for the process lifetime.
    board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
}

/// Re-runs the search for the current query.
fn refresh() {
    MODEL.with_borrow_mut(|m| {
        m.index.search(&m.query, &mut m.hits);
        m.calc = calc::eval(&m.query);
        (m.sel, m.offset, m.target, m.bar, m.scrolled) = (0, 0.0, 0.0, 0.0, None); // no animation while typing
    });
    with_ui(|ui| ui.canvas.setNeedsDisplay(true));
}

fn move_selection(by: isize) {
    let scrolls = MODEL.with_borrow_mut(|m| {
        m.sel = m.sel.saturating_add_signed(by).min(m.rows().saturating_sub(1));
        // The selection moves at once; the list glides after it when it has left the view.
        let (top, before) = (m.sel as f64 * ROW_H, m.target);
        m.target = m.target.clamp(top + ROW_H - LIST_H, top).clamp(0.0, m.limit());
        if m.target != before {
            m.scrolled = Some(Instant::now());
        }
        m.target != before
    });
    if scrolls {
        animate();
    }
    with_ui(|ui| ui.canvas.setNeedsDisplay(true));
}

/// The bar at the bottom: the name on the left, what the keys do on the right.
/// `action` is what Return does with the selected row, if there is one.
fn footer(ui: &Ui, action: &'static str, finder: bool) -> Option<Image> {
    let (primary, secondary) = (NSColor::labelColor(), NSColor::secondaryLabelColor());
    let hints: [(&str, &[&str]); 3] =
        [(action, &["↵"]), (if finder { t("Show in Finder") } else { "" }, &["⌘", "↵"]), (t("Settings"), &["⌘", ","])];
    bake(W, FOOTER_H, |context| {
        // A band a shade darker than the glass.
        NSColor::blackColor().colorWithAlphaComponent(0.1).setFill();
        NSBezierPath::fillRect(NSRect::new(NSPoint::ZERO, NSSize::new(W, FOOTER_H)));
        NSColor::separatorColor().setFill();
        NSBezierPath::fillRect(NSRect::new(NSPoint::new(0.0, FOOTER_H - 1.0), NSSize::new(W, 1.0)));

        secondary.setFill();
        mark(NSPoint::new(18.0, (FOOTER_H - 15.0) / 2.0), 15.0);
        // SAFETY: the font weight constant is valid for the process lifetime.
        if let Some(name) = Line::new("Vela", &font(12.0, unsafe { NSFontWeightMedium }), W) {
            put(context, &name, &secondary, 40.0, 0.0, FOOTER_H);
        }
        // Laid out from the right edge leftward.
        let mut x = W - 14.0;
        for (text, keys) in hints.iter().rev().filter(|hint| !hint.0.is_empty()) {
            for key in keys.iter().rev() {
                x -= 20.0;
                primary.colorWithAlphaComponent(0.1).setFill();
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(NSRect::new(NSPoint::new(x, (FOOTER_H - 20.0) / 2.0), NSSize::new(20.0, 20.0)), 6.0, 6.0)
                    .fill();
                if let Some(key) = Line::new(key, &ui.small, W) {
                    put(context, &key, &secondary, x + (20.0 - key.width) / 2.0, 0.0, FOOTER_H);
                }
                x -= 3.0;
            }
            if let Some(text) = Line::new(text, &ui.small, W) {
                x -= 4.0 + text.width;
                put(context, &text, &secondary, x, 0.0, FOOTER_H);
            }
            x -= 18.0;
        }
    })
}

/// Draws one frame. Layout is written top-down (`y` grows downward) and
/// converted here, because the bitmap's origin is at the bottom left.
fn draw(ui: &Ui, m: &mut Model, context: &CGContext) {
    while let Ok((i, Icon(image))) = m.rendered.try_recv() {
        m.icons[i] = Some(image);
    }
    let rect = |x: f64, y: f64, width: f64, height: f64| NSRect::new(NSPoint::new(x, H - y - height), NSSize::new(width, height));
    let fill = |color: &NSColor, area: NSRect| {
        color.setFill();
        NSBezierPath::fillRect(area);
    };
    // Draws an image where nothing has been drawn yet: a copy, which is several times faster than blending.
    let copy = |area: NSRect, image: Option<&CGImage>| {
        CGContext::set_blend_mode(Some(context), CGBlendMode::Copy);
        CGContext::draw_image(Some(context), area, image);
        CGContext::set_blend_mode(Some(context), CGBlendMode::Normal);
    };
    // Draws a line from `x`, centered vertically in the band of `height` below `y`.
    let text = |line: &Line, color: &NSColor, x: f64, y: f64, height: f64| put(context, line, color, x, H - y - height, height);
    let (primary, secondary) = (NSColor::labelColor(), NSColor::secondaryLabelColor());
    let quiet = primary.colorWithAlphaComponent(0.4); // for what need not be read: the placeholder, the kind of a row

    // The query, with the end of a long one kept in view.
    let shown = format!("{}{}", m.query, m.marked);
    let line = Line::new(&shown, &ui.large, f64::MAX);
    let end = line.as_ref().map_or(0.0, |line| line.width);
    let typed = if m.marked.is_empty() { end } else { Line::new(&m.query, &ui.large, f64::MAX).map_or(0.0, |line| line.width) };
    let shift = (W - TEXT_X - 24.0 - end).min(0.0);
    if m.all {
        fill(&NSColor::selectedTextBackgroundColor(), rect(TEXT_X + shift - 1.0, (INPUT_H - CARET_H) / 2.0, end + 2.0, CARET_H));
    }
    match &line {
        Some(line) if !shown.is_empty() => text(line, &primary, TEXT_X + shift, 0.0, INPUT_H),
        _ => text(label(&mut m.labels, t("Search apps and commands, or calculate"), &ui.large), &quiet, TEXT_X, 0.0, INPUT_H),
    }
    m.caret = TEXT_X + shift + end + if shown.is_empty() { -3.0 } else { 1.0 }; // clear of the placeholder's first letter
    if !m.all {
        fill(&NSColor::controlAccentColor(), rect(m.caret, (INPUT_H - CARET_H) / 2.0, 2.0, CARET_H));
    }
    fill(&primary, rect(TEXT_X + shift + typed, INPUT_H / 2.0 + 14.0, end - typed, 1.0)); // underlines a composition
    let magnifier = m.art("magnifier", || glyph("magnifyingglass", 18.0, &secondary).and_then(|symbol| centered(&symbol, 28.0)));
    CGContext::clear_rect(Some(context), rect(0.0, 0.0, TEXT_X - 6.0, INPUT_H)); // a long query, shifted left, ends here
    copy(rect(17.0, (INPUT_H - 28.0) / 2.0, 28.0, 28.0), magnifier);
    fill(&NSColor::separatorColor(), rect(0.0, INPUT_H, W, 1.0));

    // The list, scrolled by whole pixels and cut off at its edges.
    let offset = (m.offset * 2.0).round() / 2.0;
    CGContext::save_g_state(Some(context));
    CGContext::clip_to_rect(Some(context), rect(0.0, LIST_Y, W, LIST_H));
    let mut waiting = false;
    for row in (offset / ROW_H) as usize..m.rows() {
        let y = LIST_Y + row as f64 * ROW_H - offset;
        if y >= LIST_Y + LIST_H {
            break;
        }
        if row == m.sel {
            // Filling a rounded path is the slowest thing a frame could do, so it is done once.
            let (width, radius) = (W - 2.0 * PAD, RADIUS - PAD);
            let selection = m.art("selection", || {
                bake(width, ROW_H, |_| {
                    let pill = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                        NSRect::new(NSPoint::new(0.25, 0.25), NSSize::new(width - 0.5, ROW_H - 0.5)),
                        radius,
                        radius,
                    );
                    NSColor::labelColor().colorWithAlphaComponent(0.1).set();
                    pill.fill();
                    pill.setLineWidth(0.5);
                    pill.stroke(); // a rim, as on a pane of glass
                })
            });
            copy(rect(PAD, y, width, ROW_H), selection);
        }
        let calc;
        let (title, detail, icon) = match m.row(row) {
            Some(Row::Entry(i)) => {
                m.prepare(i, ui);
                waiting |= m.icons[i].is_none();
                let detail = if matches!(m.index.entries[i].kind, Kind::App(_)) { t("Application") } else { t("Command") };
                (m.titles[i].as_ref(), detail, m.icons[i].as_deref())
            }
            _ => {
                calc = Line::new(&format!("= {}", m.calc.as_deref().unwrap_or_default()), &ui.medium, TITLE_W);
                let icon = m.art.entry("equals").or_insert_with(|| glyph("equal.circle", 20.0, &primary).and_then(|symbol| centered(&symbol, ICON)));
                (calc.as_ref(), t("Calculator"), icon.as_deref())
            }
        };
        let area = rect(PAD + 12.0, y + (ROW_H - ICON) / 2.0, ICON, ICON);
        if row == m.sel { CGContext::draw_image(Some(context), area, icon) } else { copy(area, icon) }
        if let Some(title) = title {
            text(title, &primary, PAD + 56.0, y, ROW_H);
        }
        let detail = label(&mut m.labels, detail, &ui.small);
        text(detail, if row == m.sel { &secondary } else { &quiet }, W - PAD - 14.0 - detail.width, y, ROW_H);
    }
    CGContext::restore_g_state(Some(context));

    if m.rows() == 0 && !shown.is_empty() {
        let lens = m.art("nothing", || glyph("magnifyingglass", 30.0, &NSColor::tertiaryLabelColor()).and_then(|symbol| centered(&symbol, 48.0)));
        copy(rect((W - 48.0) / 2.0, LIST_Y + LIST_H * 0.4 - 48.0, 48.0, 48.0), lens);
        let nothing = label(&mut m.labels, t("No results"), &ui.medium);
        text(nothing, &secondary, (W - nothing.width) / 2.0, LIST_Y + LIST_H * 0.4 + 6.0, 24.0);
    }
    if m.bar > 0.0 && m.rows() > ROWS {
        // Where the visible rows are in the whole list. Only drawn while scrolling.
        let length = (LIST_H * ROWS as f64 / m.rows() as f64).max(24.0);
        let start = (LIST_H - length) * offset / m.limit();
        primary.colorWithAlphaComponent(0.3 * m.bar).setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(W - 6.0, LIST_Y + start, 3.0, length), 1.5, 1.5).fill();
    }

    let (action, finder) = match m.row(m.sel) {
        Some(Row::Calc) => (t("Copy"), false),
        Some(Row::Entry(i)) if matches!(m.index.entries[i].kind, Kind::App(_)) => (t("Open"), true),
        Some(Row::Entry(_)) => (t("Run"), false),
        None => ("", false),
    };
    let bar = m.art(action, || footer(ui, action, finder));
    copy(rect(0.0, H - FOOTER_H, W, FOOTER_H), bar);

    if waiting {
        // An icon on screen is still being rendered (first second after launch): look again shortly.
        let _: () = unsafe { msg_send![&ui.canvas, performSelector: sel!(redraw), withObject: std::ptr::null::<AnyObject>(), afterDelay: 0.03f64] };
    }
}

/// Runs the selected row, then gets out of the way.
fn activate() {
    enum Do {
        Copy(String),
        Open(String),
        Run(&'static Action),
    }
    let action = MODEL.with_borrow_mut(|m| match m.row(m.sel)? {
        Row::Calc => Some(Do::Copy(m.calc.clone().unwrap_or_default())),
        Row::Entry(i) => {
            m.index.bump(i);
            Some(match &m.index.entries[i].kind {
                Kind::App(path) => Do::Open(path.clone()),
                Kind::Command(command) => Do::Run(&command.action),
            })
        }
    });
    hide();
    match action {
        Some(Do::Copy(text)) => copy_text(&text),
        Some(Do::Open(path)) => {
            NSWorkspace::sharedWorkspace().openURL(&NSURL::fileURLWithPath(&NSString::from_str(&path)));
        }
        Some(Do::Run(Action::Shell(argv))) => drop(std::process::Command::new(argv[0]).args(&argv[1..]).spawn()),
        Some(Do::Run(Action::Settings)) => settings::open(),
        Some(Do::Run(Action::Quit)) => with_ui(|ui| NSApplication::sharedApplication(ui.mtm).terminate(None)),
        None => {}
    }
}

/// Shows the selected app in Finder.
fn reveal() {
    let path = MODEL.with_borrow(|m| match m.row(m.sel)? {
        Row::Entry(i) => match &m.index.entries[i].kind {
            Kind::App(path) => Some(path.clone()),
            Kind::Command(_) => None,
        },
        Row::Calc => None,
    });
    if let Some(path) = path {
        hide();
        NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[NSURL::fileURLWithPath(&NSString::from_str(&path))]));
    }
}

pub fn toggle() {
    let mut visible = false;
    with_ui(|ui| visible = ui.panel.isVisible());
    if visible { hide() } else { show() }
}

pub fn show() {
    present();
    focus();
}

/// Puts the window on screen. Pixels come first: taking the keyboard focus
/// costs several round trips to the window server, and those can wait the
/// millisecond or two until the window is visible.
pub fn present() {
    if MODEL.with_borrow(|m| m.index.stale()) {
        reload(); // an app was installed or removed
    }
    MODEL.with_borrow_mut(|m| m.hover = None);
    with_ui(|ui| {
        // Appear on the screen the pointer is on, in its upper third.
        let mouse = NSEvent::mouseLocation();
        let inside = |s: &Retained<NSScreen>| {
            let f = s.frame();
            mouse.x >= f.origin.x && mouse.x < f.origin.x + f.size.width && mouse.y >= f.origin.y && mouse.y < f.origin.y + f.size.height
        };
        if let Some(screen) = NSScreen::screens(ui.mtm).to_vec().into_iter().find(inside).or_else(|| NSScreen::mainScreen(ui.mtm)) {
            let f = screen.frame();
            ui.panel.setFrameOrigin(NSPoint::new(f.origin.x + (f.size.width - W) / 2.0, f.origin.y + f.size.height * 0.8 - H));
        }
        ui.panel.orderFrontRegardless();
    });
    flush();
}

/// Directs the keyboard to the window.
pub fn focus() {
    with_ui(|ui| ui.panel.makeKeyWindow());
}

pub fn hide() {
    with_ui(|ui| {
        if !ui.panel.isVisible() {
            return;
        }
        ui.panel.orderOut(None);
        // Reset now, off the critical path, so the next show has nothing to do.
        if let Some(input) = ui.canvas.inputContext() {
            input.discardMarkedText();
        }
        MODEL.with_borrow_mut(|m| (m.query.clear(), m.marked.clear(), m.all = false));
        refresh();
        ui.panel.displayIfNeeded();
    });
}

/// Draws whatever is dirty and commits it to the window server now, instead of at the end of the event.
pub fn flush() {
    with_ui(|ui| ui.panel.displayIfNeeded());
    let _: () = unsafe { msg_send![class!(CATransaction), flush] };
}

/// Benchmark hook: delivers a real key-down event for `key` to the window,
/// so it takes the same path as typing does. A leading `⌘` holds Command.
pub fn press(key: &str) {
    let (command, key) = key.strip_prefix('⌘').map_or((false, key), |key| (true, key));
    let flags = if command { NSEventModifierFlags::Command } else { NSEventModifierFlags::empty() };
    let (key, down) = (NSString::from_str(key), key == "\u{f701}");
    with_ui(|ui| {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, flags, 0.0, ui.panel.windowNumber(), None, &key, &key, false, if down { 125 } else { 0 },
        );
        match event {
            Some(event) if command => drop(ui.panel.performKeyEquivalent(&event)), // what the application does with command keys
            Some(event) => ui.panel.sendEvent(&event),
            None => {}
        }
    });
}

/// Screenshot hook: shows the window far off every screen and without the
/// keyboard, so that taking its picture disturbs nobody.
pub fn stage() {
    with_ui(|ui| {
        ui.panel.setFrameOrigin(FAR);
        ui.panel.orderFrontRegardless();
    });
    flush();
}

/// A place no screen shows.
pub const FAR: NSPoint = NSPoint::new(-20000.0, -20000.0);

/// Benchmark hook: the window's number in the window server.
pub fn window() -> isize {
    let mut number = 0;
    with_ui(|ui| number = ui.panel.windowNumber());
    number
}

/// Benchmark hook: empties the query, returning what was in it.
pub fn clear() -> String {
    let query = MODEL.with_borrow_mut(|m| std::mem::take(&mut m.query));
    refresh();
    query
}
