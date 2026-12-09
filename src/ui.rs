//! The launcher window: a borderless panel with a single view that handles
//! text input and draws the query and the result rows itself.
//!
//! Two deliberate departures from stock AppKit, both measured:
//! - No NSTextField. Its field editor costs more per keystroke than everything
//!   else here combined. The price is an input line that only edits at its end
//!   (type, delete, paste) and has no selection.
//! - No `drawRect:`. AppKit would replay the drawing on the GPU and block the
//!   commit on it, which takes ~1.5 ms when the GPU was idle. Each frame is
//!   instead drawn on the CPU into a bitmap that becomes the layer's contents.

use crate::calc;
use crate::index::{Command, Index, Kind};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyObject, Sel};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, class, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSBezierPath, NSColor, NSEvent, NSEventModifierFlags, NSEventType, NSFont, NSFontAttributeName,
    NSFontWeightRegular, NSGraphicsContext, NSImage, NSImageSymbolConfiguration, NSPanel,
    NSPasteboard, NSPasteboardTypeString, NSPopUpMenuWindowLevel, NSScreen, 
    NSTextInputClient, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSWindowAnimationBehavior,
    NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSNotFound, NSNumber, NSObjectProtocol, NSPoint, NSRange, NSRangePointer, NSRect, NSSize, NSString,
    NSURL, ns_string,
};
use objc2_core_foundation::{CFRetained, CFType};
use objc2_core_graphics::{CGBitmapContextCreateImage, CGBlendMode, CGColorSpace, CGContext, CGImage, kCGColorSpaceSRGB};
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::LazyLock;
use std::sync::mpsc::{Receiver, channel};

const W: f64 = 680.0;
const INPUT_H: f64 = 56.0;
const ROW_H: f64 = 44.0;
const ROWS: usize = 8;
const PAD: f64 = 8.0;
const H: f64 = INPUT_H + 2.0 * PAD + ROWS as f64 * ROW_H;
const ICON: f64 = 32.0;
const TEXT_X: f64 = 22.0; // left edge of the query text
const TEXT_Y: f64 = 14.0;
const TITLE_W: f64 = W - 260.0; // room for a row's title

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

/// Draws something once into a small image in the frame's own pixel format.
/// Putting that image into a frame later is a plain copy: no path filling, no
/// scaling, no color conversion.
fn bake(width: f64, height: f64, draw: impl FnOnce()) -> Option<CFRetained<CGImage>> {
    let scale = 2.0; // Retina
    CGBitmapContextCreateImage(Some(&*paint(std::ptr::null_mut(), 0, (width * scale) as usize, (height * scale) as usize, scale, |_| draw())?))
}

fn bake_icon(image: &NSImage) -> Option<CFRetained<CGImage>> {
    let size = image.size();
    bake(ICON, ICON, || image.drawInRect(NSRect::new(NSPoint::new((ICON - size.width) / 2.0, (ICON - size.height) / 2.0), size)))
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

fn font(size: f64) -> Attrs {
    let (font, yes): (&AnyObject, &AnyObject) = (&NSFont::systemFontOfSize(size), &NSNumber::new_bool(true));
    // SAFETY: the attribute name constants are valid for the process lifetime.
    NSDictionary::from_slices(&unsafe { [NSFontAttributeName, kCTForegroundColorFromContextAttributeName] }, &[font, yes])
}

/// A laid-out line of text. Laying text out costs far more than drawing the
/// result, so every line that can be shown again is kept.
struct Line {
    line: CFRetained<CFType>, // a CTLine
    width: f64,
    ascent: f64,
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
            let mut ascent = 0.0;
            let width = CTLineGetTypographicBounds(&line, &mut ascent, std::ptr::null_mut(), std::ptr::null_mut());
            Some(Line { line, width, ascent })
        }
    }
}

struct Ui {
    mtm: MainThreadMarker,
    panel: Retained<Panel>,
    canvas: Retained<Canvas>,
    large: Attrs,  // the query
    medium: Attrs, // row titles
    small: Attrs,  // row details
}

struct Model {
    index: Index,
    query: String,
    marked: String,        // input-method composition in progress, shown after the query
    caret: f64,            // x position of the caret as last drawn
    hits: Vec<(i32, u32)>, // (score, entry index), best first
    calc: Option<String>,  // shown as an extra first row
    sel: usize,
    top: usize,                              // first visible row
    icons: Vec<Option<CFRetained<CGImage>>>, // per entry
    titles: Vec<Option<Line>>,               // per entry
    labels: HashMap<&'static str, Line>,     // fixed texts
    calc_icon: Option<CFRetained<CGImage>>,
    highlight: Option<CFRetained<CGImage>>, // the selected row's background
    rendered: Receiver<(usize, Icon)>,      // app icons arriving from the worker thread
}

struct Icon(CFRetained<CGImage>);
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
                let icon = bake_icon(&NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&path)))?;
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
            calc_icon: None,
            highlight: None,
            rendered: render_icons(&index),
            index,
            query: String::new(),
            marked: String::new(),
            caret: TEXT_X,
            hits: Vec::new(),
            calc: None,
            sel: 0,
            top: 0,
        }
    }

    fn rows(&self) -> usize {
        self.hits.len() + self.calc.is_some() as usize
    }

    /// Makes entry `i` ready to draw: its title laid out, and its icon if that is not the worker's job.
    fn prepare(&mut self, i: usize, ui: &Ui) {
        let entry = &self.index.entries[i];
        if self.titles[i].is_none() {
            self.titles[i] = Line::new(&entry.name, &ui.medium, TITLE_W);
        }
        if let (Kind::Command(command), None) = (&entry.kind, &self.icons[i]) {
            self.icons[i] = symbol(command.symbol);
        }
    }

    /// The entry behind row `row`; `None` is the calculator row.
    fn entry(&self, row: usize) -> Option<usize> {
        let offset = self.calc.is_some() as usize;
        (row >= offset).then(|| self.hits[row - offset].1 as usize)
    }
}

// AppKit calls back into this file (drawing, key handling), so AppKit objects
// and model are kept apart: no model borrow is ever held across an AppKit call
// that can re-enter.
thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
    static MODEL: RefCell<Model> = RefCell::new(Model::new(Index::with(Vec::new())));
    static FRAMES: RefCell<Frames> = const { RefCell::new(Frames { scale: 0.0, pool: Vec::new(), front: 0 }) };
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
                (m.calc_icon, m.highlight) = (None, None);
            });
            self.setNeedsDisplay(true);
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

        /// There is no menu bar to provide Cmd-V.
        #[unsafe(method(performKeyEquivalent:))]
        fn key_equivalent(&self, event: &NSEvent) -> bool {
            let paste = event.modifierFlags().contains(NSEventModifierFlags::Command)
                && event.charactersIgnoringModifiers().is_some_and(|keys| keys.to_string() == "v");
            if paste {
                // SAFETY: the pasteboard type constant is valid for the process lifetime.
                let text = NSPasteboard::generalPasteboard().stringForType(unsafe { NSPasteboardTypeString });
                edit(|query| query.extend(text.map(|t| t.to_string()).unwrap_or_default().chars().filter(|c| !c.is_control())));
            }
            paste
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let y = self.convertPoint_fromView(event.locationInWindow(), None).y - INPUT_H - PAD;
            let hit = MODEL.with_borrow_mut(|m| {
                let row = m.top + (y / ROW_H) as usize;
                let hit = y >= 0.0 && row < m.rows();
                if hit {
                    m.sel = row;
                }
                hit
            });
            if hit {
                activate();
            }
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
            if command == sel!(moveDown:) {
                move_selection(1);
            } else if command == sel!(moveUp:) {
                move_selection(-1);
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
            MODEL.with_borrow_mut(|m| m.marked = plain(text));
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            edit(|_| ()); // keeps what was composed so far
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            MODEL.with_borrow(|m| NSRange::new(m.query.encode_utf16().count(), 0))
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
            let caret = NSRect::new(NSPoint::new(MODEL.with_borrow(|m| m.caret), TEXT_Y), NSSize::new(2.0, 28.0));
            let in_window = self.convertRect_toView(caret, None);
            self.window().map_or(in_window, |window| window.convertRectToScreen(in_window))
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index(&self, _point: NSPoint) -> usize {
            NSNotFound as usize
        }
    }
);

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
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);

    let glass = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
    glass.setMaterial(NSVisualEffectMaterial::Popover);
    glass.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    glass.setState(NSVisualEffectState::Active);
    glass.setWantsLayer(true);
    unsafe {
        let layer: Option<Retained<AnyObject>> = msg_send![&glass, layer];
        if let Some(layer) = layer {
            let _: () = msg_send![&layer, setCornerRadius: 14.0f64];
            let _: () = msg_send![&layer, setMasksToBounds: true];
        }
    }

    let canvas: Retained<Canvas> = unsafe { msg_send![Canvas::alloc(mtm), initWithFrame: frame] };
    glass.addSubview(&canvas);
    panel.setContentView(Some(&glass));
    panel.makeFirstResponder(Some(&canvas));

    UI.with(|ui| ui.set(Ui { mtm, panel, canvas, large: font(22.0), medium: font(15.0), small: font(12.0) }).ok());
    MODEL.set(Model::new(index.join().unwrap_or_else(|_| Index::load())));
    refresh();
}

/// Does right after launch what would otherwise make the first keystrokes
/// and the first few frames slow. Everything here also happens on demand.
pub fn warm() {
    with_ui(|ui| {
        FRAMES.with_borrow_mut(|frames| frames.reserve(ui.panel.backingScaleFactor()));
        MODEL.with_borrow_mut(|m| (0..m.index.entries.len()).for_each(|i| m.prepare(i, ui)));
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
fn edit(change: impl FnOnce(&mut String)) {
    MODEL.with_borrow_mut(|m| {
        let composed = std::mem::take(&mut m.marked);
        m.query.push_str(&composed);
        change(&mut m.query);
    });
    refresh();
}

/// Re-runs the search for the current query.
fn refresh() {
    MODEL.with_borrow_mut(|m| {
        m.index.search(&m.query, &mut m.hits);
        m.calc = calc::eval(&m.query);
        (m.sel, m.top) = (0, 0);
    });
    with_ui(|ui| ui.canvas.setNeedsDisplay(true));
}

fn move_selection(by: isize) {
    MODEL.with_borrow_mut(|m| {
        m.sel = m.sel.saturating_add_signed(by).min(m.rows().saturating_sub(1));
        m.top = m.top.clamp(m.sel.saturating_sub(ROWS - 1), m.sel);
    });
    with_ui(|ui| ui.canvas.setNeedsDisplay(true));
}

fn symbol(name: &str) -> Option<CFRetained<CGImage>> {
    // SAFETY: the font weight constant is valid for the process lifetime.
    let style = NSImageSymbolConfiguration::configurationWithPointSize_weight(20.0, unsafe { NSFontWeightRegular })
        .configurationByApplyingConfiguration(&NSImageSymbolConfiguration::configurationWithHierarchicalColor(&NSColor::labelColor()));
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?;
    bake_icon(&*image.imageWithSymbolConfiguration(&style)?)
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
    // Puts a line's top left corner at (x, y).
    let put = |line: &Line, color: &NSColor, x: f64, y: f64| {
        color.setFill();
        CGContext::set_text_position(Some(context), x, H - y - line.ascent);
        // SAFETY: `line` holds a CTLine.
        unsafe { CTLineDraw(&line.line, context) };
    };
    fn label<'a>(labels: &'a mut HashMap<&'static str, Line>, text: &'static str, attrs: &Attrs) -> &'a Line {
        labels.entry(text).or_insert_with(|| Line::new(text, attrs, W).expect("text layout"))
    }

    let shown = format!("{}{}", m.query, m.marked);
    let line = Line::new(&shown, &ui.large, f64::MAX);
    let end = line.as_ref().map_or(0.0, |line| line.width);
    let typed = if m.marked.is_empty() { end } else { Line::new(&m.query, &ui.large, f64::MAX).map_or(0.0, |line| line.width) };
    let shift = (W - 2.0 * TEXT_X - end).min(0.0); // keep the end of a long query in view
    match &line {
        Some(line) if !shown.is_empty() => put(line, &NSColor::labelColor(), TEXT_X + shift, TEXT_Y),
        _ => put(label(&mut m.labels, "Search apps and commands, or calculate", &ui.large), &NSColor::placeholderTextColor(), TEXT_X, TEXT_Y),
    }
    m.caret = TEXT_X + shift + end + 1.0;
    fill(&NSColor::controlAccentColor(), rect(m.caret, TEXT_Y, 2.0, 28.0));
    fill(&NSColor::labelColor(), rect(TEXT_X + shift + typed, TEXT_Y + 29.0, end - typed, 1.0)); // underlines a composition
    fill(&NSColor::separatorColor(), rect(0.0, INPUT_H, W, 1.0));

    let mut waiting = false;
    for (slot, row) in (m.top..m.rows()).take(ROWS).enumerate() {
        let y = INPUT_H + PAD + slot as f64 * ROW_H;
        if row == m.sel {
            let area = rect(PAD, y, W - 2.0 * PAD, ROW_H);
            // Filling a rounded path is the slowest thing a frame could do, so it is done once.
            let highlight = m.highlight.get_or_insert_with_some(|| {
                bake(area.size.width, area.size.height, || {
                    NSColor::labelColor().colorWithAlphaComponent(0.1).setFill();
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(NSRect::new(NSPoint::ZERO, area.size), 8.0, 8.0).fill();
                })
            });
            copy(area, highlight);
        }
        let entry = (row >= m.calc.is_some() as usize).then(|| m.hits[row - m.calc.is_some() as usize].1 as usize);
        let calc;
        let (title, detail, icon) = match entry {
            None => {
                calc = Line::new(&format!("= {}", m.calc.as_deref().unwrap_or_default()), &ui.medium, TITLE_W);
                (calc.as_ref(), "Return copies it", m.calc_icon.get_or_insert_with_some(|| symbol("equal.circle")))
            }
            Some(i) => {
                m.prepare(i, ui);
                waiting |= m.icons[i].is_none();
                let detail = if matches!(m.index.entries[i].kind, Kind::App(_)) { "Application" } else { "Command" };
                (m.titles[i].as_ref(), detail, m.icons[i].as_deref())
            }
        };
        let area = rect(PAD + 10.0, y + (ROW_H - ICON) / 2.0, ICON, ICON);
        if row == m.sel { CGContext::draw_image(Some(context), area, icon) } else { copy(area, icon) }
        if let Some(title) = title {
            put(title, &NSColor::labelColor(), PAD + 54.0, y + 12.0);
        }
        let detail = label(&mut m.labels, detail, &ui.small);
        put(detail, &NSColor::secondaryLabelColor(), W - PAD - 12.0 - detail.width, y + 14.0);
    }
    if waiting {
        // An icon on screen is still being rendered (first second after launch): look again shortly.
        let _: () = unsafe { msg_send![&ui.canvas, performSelector: sel!(redraw), withObject: std::ptr::null::<AnyObject>(), afterDelay: 0.03f64] };
    }
}

/// Runs the selected row, then gets out of the way.
fn activate() {
    enum Action {
        Copy(String),
        Open(String),
        Run(&'static Command),
    }
    let action = MODEL.with_borrow_mut(|m| {
        (m.sel < m.rows()).then(|| match m.entry(m.sel) {
            None => Action::Copy(m.calc.clone().unwrap_or_default()),
            Some(i) => {
                m.index.bump(i);
                match &m.index.entries[i].kind {
                    Kind::App(path) => Action::Open(path.clone()),
                    Kind::Command(command) => Action::Run(command),
                }
            }
        })
    });
    hide();
    match action {
        Some(Action::Copy(text)) => {
            let board = NSPasteboard::generalPasteboard();
            board.clearContents();
            // SAFETY: the pasteboard type constant is valid for the process lifetime.
            board.setString_forType(&NSString::from_str(&text), unsafe { NSPasteboardTypeString });
        }
        Some(Action::Open(path)) => {
            NSWorkspace::sharedWorkspace().openURL(&NSURL::fileURLWithPath(&NSString::from_str(&path)));
        }
        Some(Action::Run(command)) => match command.argv {
            [] => with_ui(|ui| NSApplication::sharedApplication(ui.mtm).terminate(None)),
            [program, args @ ..] => drop(std::process::Command::new(program).args(args).spawn()),
        },
        None => {}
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
        MODEL.set(Model::new(Index::load())); // an app was installed or removed
        refresh();
    }
    with_ui(|ui| {
        // Appear on the screen the pointer is on, in its upper third.
        let mouse = NSEvent::mouseLocation();
        let inside = |s: &Retained<NSScreen>| {
            let f = s.frame();
            mouse.x >= f.origin.x && mouse.x < f.origin.x + f.size.width && mouse.y >= f.origin.y && mouse.y < f.origin.y + f.size.height
        };
        if let Some(screen) = NSScreen::screens(ui.mtm).to_vec().into_iter().find(inside).or_else(|| NSScreen::mainScreen(ui.mtm)) {
            let f = screen.frame();
            ui.panel.setFrameOrigin(NSPoint::new(f.origin.x + (f.size.width - W) / 2.0, f.origin.y + f.size.height * 0.78 - H));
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
        MODEL.with_borrow_mut(|m| (m.query.clear(), m.marked.clear()));
        refresh();
        ui.panel.displayIfNeeded();
    });
}

/// Benchmark hook: delivers a real key-down event for `key` to the window,
/// so it takes the same path as typing does.
pub fn press(key: &str) {
    let key = NSString::from_str(key);
    with_ui(|ui| {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0, ui.panel.windowNumber(), None, &key, &key, false, 0,
        );
        event.map(|event| ui.panel.sendEvent(&event));
    });
}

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

/// Draws whatever is dirty and commits it to the window server now, instead of at the end of the event.
pub fn flush() {
    with_ui(|ui| ui.panel.displayIfNeeded());
    let _: () = unsafe { msg_send![objc2::class!(CATransaction), flush] };
}

/// `Option::get_or_insert_with` for an initializer that may itself fail.
trait Cached<T> {
    fn get_or_insert_with_some(&mut self, make: impl FnOnce() -> Option<CFRetained<T>>) -> Option<&T>;
}

impl<T> Cached<T> for Option<CFRetained<T>> {
    fn get_or_insert_with_some(&mut self, make: impl FnOnce() -> Option<CFRetained<T>>) -> Option<&T> {
        if self.is_none() {
            *self = make();
        }
        self.as_deref()
    }
}
