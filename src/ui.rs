//! The launcher window, drawn by GPUI: the search field, the results and the footer.
//!
//! GPUI creates the window once at launch. AppKit (see `native`) then only
//! shows, hides and resizes it, so pressing the hotkey builds nothing.

use crate::art::{self, Sprite};
use crate::files::{self, Found, Pass};
use crate::index::{Action, Index, Kind};
use crate::lang::t;
use crate::native::{self, Native, later};
use crate::lang;
use crate::update::{self, State};
use crate::{access, calc, clipboard, config, hotkey, settings, windows};
use gpui::prelude::*;
use gpui::{
    App, AsyncApp, Bounds, ContentMask, Context, Div, ElementInputHandler, EntityInputHandler, FocusHandle, FontWeight, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollWheelEvent, ShapedLine, SharedString, TextRun, UTF16Selection, UnderlineStyle, Window, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, black, canvas, div, fill, img, point, px, rgb, size, white,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSPopUpMenuWindowLevel, NSScreen, NSWindowAnimationBehavior, NSWindowOcclusionState, NSWindowStyleMask, NSWorkspace};
use objc2_foundation::{NSArray, NSPoint, NSRect, NSSize, NSString, NSURL};
use std::cell::OnceCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

// Layout, in points, from the top of the window down.
const W: f32 = 680.0;
const INPUT_H: f32 = 56.0;
const ROW_H: f32 = 44.0;
const ROWS: usize = 8;
const PAD: f32 = 8.0;
const LIST_Y: f32 = INPUT_H + PAD;
const LIST_H: f32 = ROWS as f32 * ROW_H;
const FOOTER_H: f32 = 36.0;
const H: f32 = LIST_Y + LIST_H + PAD + FOOTER_H;
const ICON: f32 = 32.0;
const TEXT_X: f32 = 52.0; // left edge of the query text
const TEXT_SIZE: f32 = 17.0; // no larger: from 18 points up the system lays its font out five times slower
const CARET_H: f32 = 22.0;
const ROOM: f32 = 4.0; // around the query text, for the caret at either end
const RADIUS: f32 = 14.0; // of the window's corners
const LIFT: f32 = 4.0; // how far the pointer has to move with a result it holds before it carries it off

/// The colors of a window, light or dark.
pub struct Palette {
    pub window: Hsla, // its background
    pub raised: Hsla, // what lies on it: a card, a menu
    pub primary: Hsla,
    pub secondary: Hsla,
    pub quiet: Hsla, // for what need not be read: the placeholder, the kind of a row
    pub faint: Hsla, // fills: the selected row, a button
    pub line: Hsla,  // hairlines
}

pub fn palette(dark: bool) -> Palette {
    let ink = if dark { white() } else { black() };
    Palette {
        window: if dark { rgb(0x1e1e20) } else { rgb(0xf5f5f7) }.into(),
        raised: if dark { rgb(0x2a2a2d) } else { rgb(0xffffff) }.into(),
        primary: ink.opacity(if dark { 0.92 } else { 0.88 }),
        secondary: ink.opacity(0.55),
        quiet: ink.opacity(0.36),
        faint: ink.opacity(if dark { 0.09 } else { 0.06 }),
        line: ink.opacity(if dark { 0.12 } else { 0.1 }),
    }
}

pub fn is_dark(window: &Window) -> bool {
    matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

/// What the launcher lists.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Search,    // apps, commands, files, a calculation
    Clipboard, // the clipboard history
}

pub struct Launcher {
    focus: FocusHandle,
    index: Index,
    mode: Mode,
    query: String,
    cursor: usize,                // where the caret is: a byte offset into the query
    anchor: usize,                // where the selection began; the same as `cursor` when nothing is selected
    marked: Option<Range<usize>>, // the part of the query an input method is still composing
    line: Option<ShapedLine>,     // the query as it was last drawn, which tells the letter under the pointer
    field: Bounds<Pixels>,        // where it was drawn
    caret: Bounds<Pixels>,        // where the caret was drawn, for input methods
    shift: f32,                   // how far a query too long for the field is moved to the left
    dragging: bool,               // the pointer is selecting text
    moving: Option<(NSPoint, NSPoint)>, // the pointer is moving the window: where it took hold, and where the window's top left corner was then
    held: Option<(String, Point<Pixels>)>, // the pointer holds a result that can be carried off, and has neither moved nor let go yet: its path, and where it was pressed
    recalled: usize,              // how many searches back ↑ has gone
    hits: Vec<(i32, u32)>,        // (score, entry index), best first
    good: usize,                  // how many of them match well: those are listed before the files, the others after
    calc: Option<String>,         // shown as an extra first row
    notice: bool,                 // Full Disk Access is missing: the row above the results says so
    update: State,                // what is known of a newer version: one there is to have is the row above all others
    arrived: bool,                // this version is the newer one, since it started: the same row says so, once
    files: Vec<Found>,            // what Spotlight found, shown after the hits
    asked: u64,                   // counts searches, so that Spotlight's answer to an older query is dropped
    pending: bool,                // Spotlight has not answered the current query yet
    clips: Vec<usize>,            // in the clipboard history: the positions of the texts that match the query
    sel: usize,
    offset: f32,                              // how far the list is scrolled, in points
    target: f32,                              // where it is gliding to
    bar: f32,                                 // opacity of the scrollbar, which shows while scrolling
    scrolled: Option<Instant>,                // when the list was last scrolled
    ticked: Option<Instant>,                  // while the list glides: when it last moved
    hover: Option<Option<usize>>,             // the row the pointer was last seen on; unknown after showing
    icons: Vec<Option<Sprite>>,               // per entry
    stale: Vec<Sprite>,                       // images no longer shown, which the window still keeps a copy of
    kinds: HashMap<String, Option<Sprite>>,   // per type of file
    stamps: HashMap<u64, SharedString>,       // when a text was copied, in words
    shortcuts: HashMap<usize, SharedString>,  // of the window controls, as they are shown
    art: HashMap<&'static str, Option<Sprite>>, // fixed images: glyphs, the mark
    rendered: Receiver<(usize, Sprite)>,      // app icons arriving from the worker thread
    dark: bool,
    accent: Hsla,
}

/// What a result row shows.
enum Row {
    Update, // not a result: there is a newer version of Vela, and this gets it
    Updated, // not a result: this Vela took the place of the one before it, and this leads to what is new in it
    Access, // not a result: Vela lacks Full Disk Access, and this leads to where it is given
    Calc,
    Entry(usize),
    File(usize),
    Clip(usize),
}

/// Rasterizes every app icon on a worker thread, most used apps first. Asking
/// the system for an icon takes milliseconds, far too long to do while drawing.
fn render_icons(index: &Index) -> Receiver<(usize, Sprite)> {
    let apps = index.entries.iter().enumerate().filter_map(|(i, e)| match &e.kind {
        Kind::App(path) | Kind::Pane { path, .. } | Kind::File(path) => Some((e.heat, i, path.clone())),
        Kind::Command(_) => None,
    });
    let mut apps: Vec<(f64, usize, String)> = apps.collect();
    apps.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        for (_, i, path) in apps {
            // One that cannot be drawn is done without; the others still come.
            let sent = objc2::rc::autoreleasepool(|_| art::file_icon(&path, ICON as f64).is_none_or(|icon| sender.send((i, icon)).is_ok()));
            if !sent {
                break; // the index was reloaded and this batch is no longer wanted
            }
        }
    });
    receiver
}

/// A folder's path, short enough for the end of a row: a long one loses its middle.
fn brief(folder: &str) -> String {
    let letters: Vec<char> = folder.chars().collect();
    if letters.len() <= 44 {
        return folder.to_string();
    }
    letters[..18].iter().chain(&['…']).chain(&letters[letters.len() - 24..]).collect()
}

/// How long a search can be, in bytes.
const LONGEST: usize = 1000;

/// `text` as it goes into the query: on one line, without control characters.
fn typed(text: &str) -> String {
    text.chars().map(|c| if c == '\n' || c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).collect()
}

impl Launcher {
    pub fn new(index: Index, window: &mut Window, cx: &mut Context<Self>) -> Launcher {
        let focus = cx.focus_handle();
        window.focus(&focus);
        cx.observe_window_appearance(window, |this, window, cx| {
            // Light or dark mode changed: everything drawn in the old colors is stale.
            for (icon, entry) in this.icons.iter_mut().zip(&this.index.entries) {
                if matches!(entry.kind, Kind::Command(_)) {
                    this.stale.extend(icon.take());
                }
            }
            this.stale.extend(this.art.drain().filter_map(|(_, image)| image));
            (this.dark, this.accent) = (is_dark(window), native::accent());
            cx.notify();
            later(cx, settle);
        })
        .detach();
        // Clicking anywhere else dismisses the launcher.
        cx.observe_window_activation(window, |_, window, cx| {
            if !window.is_window_active() {
                later(cx, hide);
            }
        })
        .detach();
        let mut launcher = Launcher {
            focus,
            icons: Vec::new(),
            stale: Vec::new(),
            kinds: HashMap::new(),
            stamps: HashMap::new(),
            shortcuts: HashMap::new(),
            art: HashMap::new(),
            rendered: channel().1,
            index: Index::with(Vec::new()),
            mode: Mode::Search,
            query: String::new(),
            cursor: 0,
            anchor: 0,
            marked: None,
            line: None,
            field: Bounds::default(),
            caret: Bounds::default(),
            shift: 0.0,
            dragging: false,
            moving: None,
            held: None,
            recalled: 0,
            hits: Vec::new(),
            good: 0,
            calc: None,
            notice: false,
            update: State::Idle,
            arrived: false,
            files: Vec::new(),
            asked: 0,
            pending: false,
            clips: Vec::new(),
            sel: 0,
            offset: 0.0,
            target: 0.0,
            bar: 0.0,
            scrolled: None,
            ticked: None,
            hover: None,
            dark: is_dark(window),
            accent: native::accent(),
        };
        launcher.load(index, cx);
        launcher
    }

    /// Starts over with a new index.
    fn load(&mut self, index: Index, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.icons, vec![None; index.entries.len()]);
        self.stale.extend(old.into_iter().flatten());
        self.rendered = render_icons(&index);
        self.index = index;
        self.refresh(cx);
        // Picks up the icons as the worker finishes them, then ends.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(30)).await;
                if !this.update(cx, |this, cx| this.receive(cx)).unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Takes the icons rendered so far. False once there are no more to come.
    fn receive(&mut self, cx: &mut Context<Self>) -> bool {
        let mut arrived = false;
        let more = loop {
            match self.rendered.try_recv() {
                Ok((i, icon)) => {
                    arrived = true;
                    if let Some(slot) = self.icons.get_mut(i) {
                        self.stale.extend(slot.replace(icon));
                    }
                }
                Err(TryRecvError::Empty) => break true,
                Err(TryRecvError::Disconnected) => break false,
            }
        };
        if arrived {
            cx.notify();
            later(cx, settle);
        }
        more
    }

    /// Whether the window shows results. In compact mode it is only the search field until something
    /// is typed, unless there is a newer version to tell of: that is not to wait for a search.
    fn expanded(&self) -> bool {
        self.mode == Mode::Clipboard || !self.query.is_empty() || !config::get().compact || self.first().is_some()
    }

    fn rows(&self) -> usize {
        match self.mode {
            Mode::Search => self.above() + self.hits.len() + self.files.len(),
            Mode::Clipboard => self.clips.len(),
        }
    }

    fn row(&self, row: usize) -> Option<Row> {
        if self.mode == Mode::Clipboard {
            return self.clips.get(row).map(|clip| Row::Clip(*clip));
        }
        if row < self.notices() {
            return Some(self.first().filter(|_| row == 0).unwrap_or(Row::Access));
        }
        let Some(row) = row.checked_sub(self.above()) else { return Some(Row::Calc) };
        // Apps and commands that match well, then files, then whatever else matches loosely.
        let hit = |at: usize| self.hits.get(at).map(|hit| Row::Entry(hit.1 as usize));
        match row.checked_sub(self.good) {
            None => hit(row),
            Some(file) if file < self.files.len() => Some(Row::File(file)),
            Some(_) => hit(row - self.files.len()),
        }
    }

    /// The row about versions of Vela, if there is something to say: that there is a newer one,
    /// or else that this is one.
    fn first(&self) -> Option<Row> {
        if self.update.offered().is_some() { Some(Row::Update) } else { self.arrived.then_some(Row::Updated) }
    }

    /// How many rows say something instead of being a result: that one, and that Full Disk
    /// Access is missing.
    fn notices(&self) -> usize {
        self.first().is_some() as usize + self.notice as usize
    }

    /// How many rows come before the results: those and a calculation.
    fn above(&self) -> usize {
        self.notices() + self.calc.is_some() as usize
    }

    /// The row that is selected until another is chosen: the best result. The rows that say
    /// something are above it, where they cannot be overlooked, but Return still opens what was typed for.
    fn home(&self) -> usize {
        if self.rows() > self.notices() { self.notices() } else { 0 }
    }

    /// What is known of a newer version, as far as the list shows it: the search does, the
    /// clipboard history does not.
    fn known(&self) -> State {
        if self.mode == Mode::Search { update::state() } else { State::Idle }
    }

    /// Whether to say that this version is the newer one: where a newer version would be told of.
    fn renewed(&self) -> bool {
        self.mode == Mode::Search && update::arrived()
    }

    /// Something about a newer version changed: the list shows it. If the row about it comes or
    /// goes, what is selected stays selected, a row further down or up: this happens whenever
    /// Vela finds out, which may be while a result is being chosen.
    fn news(&mut self, cx: &mut Context<Self>) {
        let before = self.notices();
        (self.update, self.arrived) = (self.known(), self.renewed());
        let after = self.notices();
        if after != before {
            // On a result, it moves along with it; on the row that went, it is on what took its place.
            // And where it is the only row, it is the one.
            self.sel = if self.sel >= before { self.sel + after - before } else { self.sel }.min(self.rows().saturating_sub(1));
            // A list that was scrolled stays where it was to the eye; at its top, the row comes into view.
            if self.target > 0.0 {
                let moved = (after as f32 - before as f32) * ROW_H;
                (self.target, self.offset) = ((self.target + moved).clamp(0.0, self.limit()), (self.offset + moved).max(0.0));
            }
        }
        cx.notify();
    }

    /// What Return does with the row about a newer version: has it fetched if it is not here
    /// yet, and installed, which ends with the new version running instead of this one.
    fn upgrade(&mut self, cx: &mut Context<Self>) {
        match update::state() {
            State::Ready(_) => install(cx),
            State::Found(_) if update::claim().is_some() => {
                self.news(cx); // stays open, and shows how it goes
                updating(cx, &[update::download], true);
            }
            _ => {}
        }
    }

    /// Whether the first row is to say that Full Disk Access is missing.
    fn wanting(&self) -> bool {
        self.mode == Mode::Search && access::missing()
    }

    /// The farthest the list can be scrolled.
    fn limit(&self) -> f32 {
        self.rows().saturating_sub(ROWS) as f32 * ROW_H
    }

    /// Moves the list `dt` seconds closer to its target: fast at first, then easing in.
    /// True once everything has come to rest.
    fn step(&mut self, dt: f32) -> bool {
        let gap = self.target - self.offset;
        self.offset = if gap.abs() < 0.3 { self.target } else { self.offset + gap * (1.0 - (-dt / 0.055).exp()) };
        let resting = self.offset == self.target && self.scrolled.is_none_or(|at| at.elapsed().as_secs_f32() > 0.8);
        self.bar = if resting { (self.bar - dt / 0.25).max(0.0) } else { 1.0 };
        resting && self.bar == 0.0
    }

    /// One step of the scroll animation per frame drawn, for as long as something moves.
    /// At rest nothing asks for frames.
    fn glide(&mut self, window: &mut Window) {
        let Some(last) = self.ticked else { return };
        // Frames come late now and then, so the step is as long as the time that really passed.
        let done = self.step(last.elapsed().as_secs_f32().min(0.05));
        self.ticked = (!done).then(Instant::now);
        if !done {
            window.request_animation_frame();
        }
    }

    /// A fixed image, made on first use.
    fn art(&mut self, name: &'static str, make: impl FnOnce() -> Option<Sprite>) -> Option<Sprite> {
        self.art.entry(name).or_insert_with(make).clone()
    }

    /// Re-runs the search for the current query.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.asked += 1;
        files::ASKED.store(self.asked, Ordering::Relaxed); // what Spotlight has not been asked yet for the search before, it is not asked
        (self.notice, self.update, self.arrived) = (self.wanting(), self.known(), self.renewed());
        let words: Vec<String> = self.query.split_whitespace().map(str::to_lowercase).collect();
        match self.mode {
            Mode::Search => {
                self.index.search(&self.query, &mut self.hits);
                // A good match has most of its letters in a row or at the start of words (see `fuzzy`):
                // "einst" in "Systemeinstellungen" is one, "set" in "Screenshot" is not.
                // Counted as the search counts them: without accents, "ü" is one letter.
                let enough = 24 * crate::index::key(self.query.trim()).0.len() as i32;
                self.good = self.hits.iter().take_while(|hit| hit.0 >= enough).count();
                // Shown the way numbers are written in the language in use: "1,5" everywhere but in English.
                let english = lang::code() == "en";
                self.calc = calc::eval(&self.query, english).map(|result| if english { result } else { result.replace('.', ",") });
                self.clips.clear();
                // Until Spotlight answers, the files found for the query before stay, as far as they still match.
                self.files.retain(|file| !words.is_empty() && words.iter().all(|word| file.name.to_lowercase().contains(word)));
                let files = std::mem::take(&mut self.files);
                self.files = self.fresh(files);
                self.look(cx);
            }
            Mode::Clipboard => {
                (self.hits.clear(), self.files.clear(), self.calc = None, self.pending = false, self.good = 0);
                let matches = |clip: &clipboard::Clip| {
                    let start: String = clip.text.chars().take(2000).flat_map(char::to_lowercase).collect();
                    words.iter().all(|word| start.contains(word))
                };
                self.clips = clipboard::with(|clips| clips.iter().enumerate().filter(|(_, clip)| matches(clip)).map(|(at, _)| at).collect());
            }
        }
        (self.sel, self.offset, self.target, self.bar, self.scrolled, self.ticked) = (self.home(), 0.0, 0.0, 0.0, None, None); // no animation while typing
        cx.notify();
    }

    /// Leaves out the files that are among the results already, because they were opened before.
    fn fresh(&self, mut files: Vec<Found>) -> Vec<Found> {
        files.retain(|file| !self.hits.iter().any(|hit| matches!(&self.index.entries[hit.1 as usize].kind, Kind::File(path) if *path == file.path)));
        files
    }

    /// ↑ in the empty search field brings back what was searched for last, selected, so that
    /// Return opens the same thing again and typing starts something new. ↑ again goes further back.
    fn recall(&mut self, cx: &mut Context<Self>) -> bool {
        let searched = self.index.searched();
        let shown = searched.len().checked_sub(self.recalled).and_then(|at| searched.get(at));
        if self.mode != Mode::Search || self.sel != self.home() || !(self.query.is_empty() || self.recalled > 0 && shown == Some(&self.query)) {
            return false;
        }
        let back = if self.query.is_empty() { 1 } else { self.recalled + 1 };
        if let Some(text) = searched.len().checked_sub(back).map(|at| searched[at].clone()) {
            self.put(0..self.query.len(), &text, cx);
            (self.recalled, self.anchor) = (back, 0);
        }
        back > 1 || !self.query.is_empty() // at the oldest one, ↑ stays there
    }

    /// Asks Spotlight for files that match the query. The answer comes later, from another thread.
    fn look(&mut self, cx: &mut Context<Self>) {
        let (asked, text, taste) = (self.asked, self.query.clone(), self.index.taste.clone());
        self.pending = config::get().files && text.trim().len() >= 2;
        if !self.pending {
            return self.files.clear();
        }
        cx.spawn(async move |this, cx| {
            let threads = cx.background_executor().clone();
            let ask = |pass| files::ask(text.clone(), pass, taste.clone(), asked);
            // At once, side by side: what was opened in the last year, which Spotlight has in 9 ms,
            // and a screenful of the names with a word that starts like this.
            let (used, quick) = (ask(Pass::Used), ask(Pass::Quick));
            let (found, _) = used.await;
            if !this.update(cx, |this, cx| this.found(asked, found, 0, cx)).unwrap_or(false) {
                return;
            }
            let (found, more) = quick.await;
            if !this.update(cx, |this, cx| this.found(asked, found, 1, cx)).unwrap_or(false) {
                return;
            }
            // Once the typing pauses, the slower question: names that have it in the middle of a word.
            // If more names start like this than Spotlight looked at, more such names are of no use;
            // then it is asked for the ones the user touched lately.
            threads.timer(Duration::from_millis(60)).await;
            if this.update(cx, |this, _| this.asked != asked).unwrap_or(true) {
                return;
            }
            let (found, _) = ask(if more { Pass::Recent } else { Pass::Full }).await;
            let _ = this.update(cx, |this, cx| this.found(asked, found, 2, cx));
        })
        .detach();
    }

    /// Takes Spotlight's answer number `round` (0, 1, 2) to the query numbered `asked`, unless
    /// another was typed since: the first as it is, a later one together with what is there.
    fn found(&mut self, asked: u64, found: Vec<Found>, round: u8, cx: &mut Context<Self>) -> bool {
        if self.asked != asked {
            return false;
        }
        let (above, before, alone) = (self.above() + self.good, self.files.len(), self.home() == 0);
        // A row further down that was chosen stays the selected one. The first result, selected
        // because nothing was chosen, is no such row: files that come to lie above an app that
        // matches loosely are the first results then, and the first of them is selected.
        let (rows, first, selected) = (self.rows(), self.sel == self.home(), self.sel);
        let chosen = self.sel.checked_sub(above).and_then(|at| self.files.get(at)).map(|file| file.path.clone());
        let found = if round == 0 { found } else { files::merge(std::mem::take(&mut self.files), found) };
        let found = self.fresh(found);
        if self.sel >= above + before && self.sel < rows && !first {
            self.sel = self.sel - before + found.len(); // a selection further down stays on its row
        } else if let Some(at) = chosen.and_then(|path| found.iter().position(|file| file.path == path)) {
            self.sel = above + at; // a selected file stays selected, wherever it is now
        }
        // Nothing yet is not the last word while an answer is still to come.
        (self.pending, self.files) = (round < 2 && found.is_empty(), found);
        self.sel = self.sel.min(self.rows().saturating_sub(1));
        if alone && self.sel == 0 {
            self.sel = self.home(); // the row about Full Disk Access was selected for want of another
        }
        if self.sel != selected {
            self.follow(); // wherever the selected row went, it is in view
        }
        cx.notify();
        later(cx, settle);
        true
    }

    /// Switches between searching and the clipboard history, with an empty query.
    fn enter(&mut self, mode: Mode, cx: &mut Context<Self>) {
        (self.mode, self.cursor, self.anchor, self.marked, self.shift) = (mode, 0, 0, None, 0.0);
        self.query.clear();
        self.stamps.clear(); // "today" may have become "yesterday"
        self.refresh(cx);
    }

    /// The selected part of the query.
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    /// Puts the caret at `to`. With `select`, what lies between there and where the selection began is selected.
    fn point(&mut self, to: usize, select: bool, cx: &mut Context<Self>) {
        self.cursor = to;
        if !select {
            self.anchor = to;
        }
        cx.notify();
    }

    /// Replaces a part of the query with `text`, puts the caret after it and searches again.
    fn put(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        // A search has an end: what is longer was pasted by mistake, a whole file perhaps, and
        // nothing is found by looking through all of it at every key press.
        let (mut text, room) = (typed(text), LONGEST.saturating_sub(self.query.len() - range.len()));
        if text.len() > room {
            text.truncate((0..=room).rev().find(|at| text.is_char_boundary(*at)).unwrap_or(0));
        }
        self.query.replace_range(range.clone(), &text);
        (self.cursor, self.anchor, self.marked) = (range.start + text.len(), range.start + text.len(), None);
        self.refresh(cx);
    }

    /// The place one character before `at`, where a character is what a reader takes for one.
    fn before(&self, at: usize) -> usize {
        self.query.grapheme_indices(true).rev().find_map(|(start, _)| (start < at).then_some(start)).unwrap_or(0)
    }

    fn after(&self, at: usize) -> usize {
        self.query.grapheme_indices(true).find_map(|(start, _)| (start > at).then_some(start)).unwrap_or(self.query.len())
    }

    /// The start of the word at or before `at`.
    fn word_before(&self, at: usize) -> usize {
        let head = self.query[..at].trim_end_matches(|c: char| !c.is_alphanumeric());
        head.char_indices().rev().find(|(_, c)| !c.is_alphanumeric()).map_or(0, |(start, c)| start + c.len_utf8())
    }

    /// The end of the word at or after `at`.
    fn word_after(&self, at: usize) -> usize {
        let tail = &self.query[at..];
        let word = tail.trim_start_matches(|c: char| !c.is_alphanumeric());
        self.query.len() - word.len() + word.find(|c: char| !c.is_alphanumeric()).unwrap_or(word.len())
    }

    fn move_selection(&mut self, by: isize, cx: &mut Context<Self>) {
        self.sel = self.sel.saturating_add_signed(by).min(self.rows().saturating_sub(1));
        self.follow();
        cx.notify();
    }

    /// The selection moves at once; the list glides after it when it has left the view.
    fn follow(&mut self) {
        let (top, before) = (self.sel as f32 * ROW_H, self.target);
        self.target = self.target.clamp(top + ROW_H - LIST_H, top).clamp(0.0, self.limit());
        if self.target != before {
            self.scrolled = Some(Instant::now());
            self.ticked.get_or_insert_with(Instant::now);
        }
    }

    /// Before the window is shown: catches up with what happened while it was hidden.
    fn prepare(&mut self, cx: &mut Context<Self>) {
        if self.index.stale() {
            self.load(Index::load(), cx); // an app was installed or removed
        }
        if self.notice != self.wanting() || self.update != self.known() || self.arrived != self.renewed() {
            self.refresh(cx); // Full Disk Access was given, or taken away; or there is a newer version, or this is one
        }
        (self.hover, self.dragging, self.moving, self.held) = (None, false, None, None);
    }

    /// After the window was hidden: back to an empty search, so the next show has nothing to do.
    fn reset(&mut self, cx: &mut Context<Self>) {
        self.files.clear();
        self.shortcuts.clear(); // the settings may give them others meanwhile
        self.recalled = 0;
        self.enter(Mode::Search, cx);
    }

    /// Runs the selected row.
    fn activate(&mut self, cx: &mut Context<Self>) {
        // A window shown nowhere, for a test or a picture, learns from a key press but opens and runs nothing.
        let real = !native::UNSEEN.load(Ordering::Relaxed);
        let open = |path: &str| _ = real && NSWorkspace::sharedWorkspace().openURL(&NSURL::fileURLWithPath(&NSString::from_str(path)));
        match self.row(self.sel) {
            Some(Row::Update) if real => return self.upgrade(cx),
            Some(Row::Update) => {}
            Some(Row::Updated) if real => update::open_notes(update::VERSION),
            Some(Row::Updated) => {}
            Some(Row::Access) if real => access::open_settings(access::FULL_DISK),
            Some(Row::Access) => {}
            Some(Row::Calc) => clipboard::copy(self.calc.as_deref().unwrap_or_default()),
            Some(Row::Clip(at)) => {
                clipboard::with(|clips| clips.get(at).map(|clip| clipboard::copy(&clip.text)));
                if access::allowed(access::KEYS) {
                    // Once the launcher is gone and the app behind it has the keyboard again.
                    cx.spawn(async move |_, cx| {
                        cx.background_executor().timer(Duration::from_millis(80)).await;
                        access::paste();
                    })
                    .detach();
                }
            }
            Some(Row::File(at)) => {
                let path = self.files[at].path.clone();
                open(&path);
                // From now on it is one of the things Vela knows, like an app.
                if self.index.opened(&path, &self.query) {
                    self.icons.push(art::file_icon(&path, ICON as f64));
                }
            }
            Some(Row::Entry(i)) => {
                self.index.used(i, &self.query);
                match &self.index.entries[i].kind {
                    Kind::App(path) if real => {
                        let path = path.clone();
                        let threads = cx.background_executor().clone();
                        return later(cx, move || {
                            hide();
                            // Resolving bundle symlinks can involve a slow volume.
                            threads.spawn(async move { objc2::rc::autoreleasepool(|_| native::open_app(&path)) }).detach();
                        });
                    }
                    Kind::App(_) => {}
                    Kind::File(path) => open(path),
                    Kind::Pane { id, .. } => {
                        let page = NSURL::URLWithString(&NSString::from_str(&format!("x-apple.systempreferences:{id}")));
                        page.filter(|_| real).map(|page| NSWorkspace::sharedWorkspace().openURL(&page));
                    }
                    Kind::Command(command) => match &command.action {
                        // A setting changes and the launcher stays, showing the new state.
                        Action::Toggle(setting) => {
                            settings::set(*setting, !settings::state(*setting), cx);
                            return cx.notify();
                        }
                        Action::Theme(theme) => {
                            settings::set_theme(*theme, cx);
                            return cx.notify();
                        }
                        Action::Shell(argv) if real => drop(std::process::Command::new(argv[0]).args(&argv[1..]).spawn()),
                        Action::Shell(_) => {}
                        Action::Settings => settings::open(cx),
                        Action::Quit => cx.quit(),
                        Action::Clipboard => return self.enter(Mode::Clipboard, cx), // stays open, showing the history
                        Action::Center => return center(cx),                         // stays open, and is seen to go back
                        Action::Update if real => {
                            // Stays open, and shows what comes of it.
                            update::begin();
                            self.news(cx);
                            return updating(cx, &[update::look, update::follow], false);
                        }
                        Action::Update => {}
                        Action::Window(at) => {
                            // Once the launcher is gone: it is the window behind it that is meant.
                            let at = *at;
                            later(cx, hide);
                            return later(cx, move || windows::act(at));
                        }
                    },
                }
            }
            None => {}
        }
        later(cx, hide);
    }

    /// Where the app, file or folder in `row` is on the disk. Nothing else that is listed is anywhere.
    fn path(&self, row: usize) -> Option<&str> {
        match self.row(row)? {
            Row::File(at) => Some(&self.files[at].path),
            Row::Entry(i) => match &self.index.entries[i].kind {
                Kind::App(path) | Kind::File(path) => Some(path),
                Kind::Pane { .. } | Kind::Command(_) => None,
            },
            _ => None,
        }
    }

    /// Shows the selected app or file in Finder.
    fn reveal(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path(self.sel) else { return };
        NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[NSURL::fileURLWithPath(&NSString::from_str(path))]));
        later(cx, hide);
    }

    /// Keys that do something other than type. Whatever is left goes on to the
    /// input system, which calls back into `EntityInputHandler` below; dead keys
    /// and input methods work.
    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        let (page, end, selected, select) = (ROWS as isize - 1, self.query.len(), self.selection(), held.shift);
        // In compact mode there is no list before something is typed: nothing to choose from it or to open.
        if !self.expanded() && (matches!(key, "enter" | "down" | "tab" | "pagedown" | "pageup") || held.control && matches!(key, "n" | "p")) {
            return cx.stop_propagation();
        }
        match (held.platform, key) {
            (true, "a") => {
                self.anchor = 0;
                self.point(end, true, cx);
            }
            (true, "c" | "x") if selected.is_empty() => {}
            (true, "c" | "x") => {
                clipboard::copy(&self.query[selected.clone()]);
                if key == "x" {
                    self.put(selected, "", cx);
                }
            }
            (true, "v") => {
                let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
                self.put(selected, &text, cx);
            }
            (true, "enter") => self.reveal(cx),
            (true, ",") => {
                later(cx, hide);
                settings::open(cx);
            }
            (true, "w") => later(cx, hide),
            (true, "backspace") => self.put(0..selected.end, "", cx),
            (true, "left") => self.point(0, select, cx),
            (true, "right") => self.point(end, select, cx),
            (true, _) => return,
            (false, "down") => self.move_selection(1, cx),
            (false, "up") if self.recall(cx) => {}
            (false, "up") => self.move_selection(-1, cx),
            (false, "tab") => self.move_selection(if held.shift { -1 } else { 1 }, cx),
            (false, "n" | "p") if held.control => self.move_selection(if key == "n" { 1 } else { -1 }, cx),
            (false, "pagedown") => self.move_selection(page, cx),
            (false, "pageup") => self.move_selection(-page, cx),
            (false, "left") if held.alt => self.point(self.word_before(self.cursor), select, cx),
            (false, "right") if held.alt => self.point(self.word_after(self.cursor), select, cx),
            // Without Shift, an arrow key puts the caret at that end of a selection.
            (false, "left") => self.point(if select || selected.is_empty() { self.before(self.cursor) } else { selected.start }, select, cx),
            (false, "right") => self.point(if select || selected.is_empty() { self.after(self.cursor) } else { selected.end }, select, cx),
            (false, "home") => self.point(0, select, cx),
            (false, "end") => self.point(end, select, cx),
            (false, "a" | "e") if held.control => self.point(if key == "a" { 0 } else { end }, select, cx),
            (false, "enter") => self.activate(cx),
            (false, "escape") => later(cx, hide),
            // Deleting in an empty clipboard search leads back to the normal one.
            (false, "backspace") if end == 0 && self.mode == Mode::Clipboard => self.enter(Mode::Search, cx),
            (false, "backspace" | "delete") if !selected.is_empty() => self.put(selected, "", cx),
            (false, "backspace") => self.put(if held.alt { self.word_before(self.cursor) } else { self.before(self.cursor) }..self.cursor, "", cx),
            (false, "delete") => self.put(self.cursor..if held.alt { self.word_after(self.cursor) } else { self.after(self.cursor) }, "", cx),
            _ => return,
        }
        cx.stop_propagation();
        // GPUI would draw this at the next screen refresh and show it one refresh later.
        // Drawn right away, it is on screen a frame sooner.
        later(cx, flush);
    }

    /// The result row at `position` in the window.
    fn row_at(&self, position: Point<Pixels>) -> Option<usize> {
        let y = f32::from(position.y) - LIST_Y;
        (self.expanded() && (0.0..LIST_H).contains(&y)).then(|| ((y + self.offset) / ROW_H) as usize).filter(|row| *row < self.rows())
    }

    /// Where in the query the caret goes for a click at `position`.
    fn place_at(&self, position: Point<Pixels>) -> usize {
        let x = position.x - self.field.left() - px(ROOM - self.shift);
        // The line is the one last drawn: the query may be another by now, with other places between its characters.
        let at = self.line.as_ref().map_or(0, |line| line.closest_index_for_x(x)).min(self.query.len());
        (0..=at).rev().find(|at| self.query.is_char_boundary(*at)).unwrap_or(0)
    }

    /// The pointer selects the row it moves onto. Resting on a row does
    /// nothing, so the keyboard keeps control while the pointer just lies there.
    fn pointer(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(hold) = self.moving {
            if event.pressed_button == Some(MouseButton::Left) {
                return later(cx, move || drag(hold));
            }
            self.let_go(cx); // the button came up where the window did not see it
        }
        if let Some(from) = self.held.as_ref().map(|held| held.1) {
            if event.pressed_button != Some(MouseButton::Left) {
                self.held = None; // the same
            } else {
                // Moved far enough to mean it, the pointer takes the result along, out of the window.
                let moved = f32::from(event.position.x - from.x).hypot(f32::from(event.position.y - from.y));
                if moved >= LIFT && let Some(moving) = native::dragged() && let Some((path, _)) = self.held.take() {
                    // What is seen to go along is its icon, from where that lies in its row.
                    let top = LIST_Y + ((f32::from(from.y) - LIST_Y + self.offset) / ROW_H).floor() * ROW_H - self.offset + (ROW_H - ICON) / 2.0;
                    let icon = NSRect::new(NSPoint::new((PAD + 12.0) as f64, top as f64), NSSize::new(ICON as f64, ICON as f64));
                    later(cx, move || carry(&path, icon, &moving));
                }
                return;
            }
        }
        if self.dragging && event.pressed_button != Some(MouseButton::Left) {
            self.dragging = false; // the same
        }
        if self.dragging {
            return self.point(self.place_at(event.position), true, cx);
        }
        let row = self.row_at(event.position);
        let entered = self.hover.is_some_and(|before| before != row);
        self.hover = Some(row);
        if let Some(row) = row.filter(|row| entered && self.sel != *row) {
            self.sel = row;
            cx.notify();
        }
    }

    fn click(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.row_at(event.position) {
            self.sel = row;
            // What is somewhere on the disk can be dragged out of the list. Whether this is a click
            // or the start of that shows when the pointer moves or lets go; anything else runs now.
            match self.path(row).map(String::from) {
                Some(path) => self.held = Some((path, event.position)),
                None => return self.activate(cx),
            }
            cx.notify();
        } else if f32::from(event.position.y) < INPUT_H {
            // In the search field: once puts the caret there, twice selects the word, three times everything.
            let at = self.place_at(event.position);
            match event.click_count {
                1 => self.point(at, event.modifiers.shift, cx),
                2 => (self.anchor, self.cursor) = (self.word_before(self.after(at).min(self.query.len())), self.word_after(at)),
                _ => (self.anchor, self.cursor) = (0, self.query.len()),
            }
            // A press on the text takes hold of the text, one beside it of the window.
            let x = event.position.x - self.field.left() - px(ROOM - self.shift);
            let beside = self.line.as_ref().is_none_or(|line| x < px(-8.0) || x > line.width + px(12.0));
            self.moving = if event.click_count == 1 && beside && config::get().drag { hold() } else { None };
            self.dragging = event.click_count == 1 && self.moving.is_none();
            cx.notify();
        }
    }

    fn release(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.dragging = false;
        self.let_go(cx);
        // Let go of where it was pressed, a result that could have been dragged away was clicked.
        if let Some((path, _)) = self.held.take() {
            if let Some(row) = self.row_at(event.position).filter(|row| self.path(*row) == Some(&path)) {
                self.sel = row;
                self.activate(cx);
            }
        }
    }

    /// Ends moving the window: where it is now is where it will be from now on.
    fn let_go(&mut self, cx: &mut Context<Self>) {
        if self.moving.take().is_some() {
            later(cx, keep);
        }
    }

    fn wheel(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.delta {
            // A trackpad reports points and eases by itself: follow it exactly.
            ScrollDelta::Pixels(delta) => {
                self.target = (self.target - f32::from(delta.y)).clamp(0.0, self.limit());
                self.offset = self.target;
            }
            // A wheel reports rows: glide there.
            ScrollDelta::Lines(delta) => self.target = (self.target - delta.y * ROW_H).clamp(0.0, self.limit()),
        }
        // The selection stays among the rows that are fully in view.
        let (first, end) = ((self.target / ROW_H).ceil() as usize, ((self.target + LIST_H) / ROW_H) as usize);
        self.sel = self.sel.clamp(first, end.saturating_sub(1).max(first)).min(self.rows().saturating_sub(1));
        self.scrolled = Some(Instant::now());
        self.ticked.get_or_insert_with(Instant::now);
        cx.notify();
    }

    /// The search field: the query with its caret and selection, or a hint at what to type.
    /// A query longer than the field moves so that the caret stays in view.
    fn input(&self, colors: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entity = cx.entity();
        let (primary, quiet, accent) = (colors.primary, colors.quiet, self.accent);
        let paint = move |bounds: Bounds<Pixels>, _: (), window: &mut Window, cx: &mut App| {
            let this = entity.read(cx);
            let (focus, selected, cursor, marked, empty) = (this.focus.clone(), this.selection(), this.cursor, this.marked.clone(), this.query.is_empty());
            let run = |len: usize, color: Hsla, underline: Option<UnderlineStyle>| TextRun { len, font: window.text_style().font(), color, background_color: None, underline, strikethrough: None };
            let line = if empty {
                let hint: SharedString = if this.mode == Mode::Clipboard { t("Search clipboard history") } else { t("Search apps and files, or calculate") }.into();
                window.text_system().shape_line(hint.clone(), px(TEXT_SIZE), &[run(hint.len(), quiet, None)], None)
            } else {
                // A composition is underlined until the input method is done with it.
                let composing = UnderlineStyle { thickness: px(1.0), color: Some(primary), wavy: false };
                let marked = marked.unwrap_or(0..0);
                let runs = [run(marked.start, primary, None), run(marked.len(), primary, Some(composing)), run(this.query.len() - marked.end, primary, None)];
                let runs: Vec<TextRun> = runs.into_iter().filter(|run| run.len > 0).collect();
                window.text_system().shape_line(this.query.clone().into(), px(TEXT_SIZE), &runs, None)
            };
            let x = |at: usize| if empty { 0.0 } else { f32::from(line.x_for_index(at)) };
            let (room, width, caret) = (f32::from(bounds.size.width) - 2.0 * ROOM, if empty { 0.0 } else { f32::from(line.width) }, x(cursor));
            let shift = this.shift.clamp((caret - room).max(0.0), caret.max(0.0)).min((width - room).max(0.0));
            let left = bounds.left() + px(ROOM - shift);
            let top = bounds.top() + (bounds.size.height - px(CARET_H)) / 2.0;
            let caret = Bounds::new(point(left + px(caret - 1.0), top), size(px(2.0), px(CARET_H)));
            window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                if !selected.is_empty() {
                    let chosen = Bounds::new(point(left + px(x(selected.start)), top), size(px(x(selected.end) - x(selected.start)), px(CARET_H)));
                    window.paint_quad(fill(chosen, accent.opacity(0.35)));
                }
                let _ = line.paint(point(left, bounds.top()), bounds.size.height, window, cx);
                if selected.is_empty() {
                    window.paint_quad(fill(caret, accent));
                }
            });
            entity.update(cx, |this, _| (this.caret, this.field, this.shift, this.line) = (caret, bounds, shift, (!empty).then_some(line)));
        };
        canvas(|_, _, _| (), paint).absolute().top_0().left(px(TEXT_X - ROOM)).w(px(W - TEXT_X - 16.0 + ROOM)).h(px(INPUT_H))
    }

    fn result(&mut self, row: usize, y: f32, colors: &Palette) -> Div {
        let (selected, dark) = (row == self.sel, self.dark);
        let glyph = move |name: &str| art::glyph(name, 20.0, ICON as f64, dark, 0.85);
        let warning = matches!(self.row(row), Some(Row::Access)); // what it says is not to be read past
        let status = |state: &State| update_status(state).unwrap_or_default();
        let (title, detail, icon): (SharedString, SharedString, Option<Sprite>) = match self.row(row) {
            Some(Row::Entry(i)) => {
                let entry = &self.index.entries[i];
                if let (Kind::Command(command), None) = (&entry.kind, &self.icons[i]) {
                    self.icons[i] = if command.symbol.is_empty() { art::icon_sprite(ICON as f64) } else { art::tile(command.symbol, command.color, ICON as f64) };
                }
                let detail: SharedString = match &entry.kind {
                    Kind::App(_) => t("Application").into(),
                    Kind::File(path) => brief(&files::folder(path)).into(),
                    Kind::Pane { .. } => self.index.system.clone().into(),
                    // A setting says how it stands.
                    Kind::Command(command) => match command.action {
                        Action::Toggle(setting) => if settings::state(setting) { t("On") } else { t("Off") }.into(),
                        Action::Theme(theme) => if config::get().theme == theme { "✓" } else { "" }.into(),
                        // A window control says which keys do the same.
                        Action::Window(at) => {
                            let shortcut = || Some(hotkey::chosen(hotkey::WINDOWS + at)).filter(|chosen| !chosen.is_empty()).map_or(t("Command").into(), |chosen| hotkey::label(&chosen).into());
                            self.shortcuts.entry(at).or_insert_with(shortcut).clone()
                        }
                        Action::Update if self.update != State::Idle => status(&self.update).into(),
                        _ => t("Command").into(),
                    },
                };
                (entry.name.clone().into(), detail, self.icons[i].clone())
            }
            Some(Row::File(at)) => {
                let file = &self.files[at];
                let icon = self.kinds.entry(file.kind.clone()).or_insert_with(|| art::type_icon(&file.kind, ICON as f64)).clone();
                (file.name.clone().into(), brief(&file.folder).into(), icon)
            }
            Some(Row::Clip(at)) => {
                let (line, time) = clipboard::with(|clips| clips.get(at).map_or_else(Default::default, |clip| (clip.line(), clip.time)));
                let stamp = self.stamps.entry(time).or_insert_with(|| clipboard::stamp(time).into()).clone();
                (line.into(), stamp, self.art("clip", || glyph("doc.on.clipboard")))
            }
            Some(Row::Access) => (t("Allow Full Disk Access").into(), t("Needed for reliable results that include all your files").into(), self.art("access", || art::tile("exclamationmark.triangle.fill", 0xff3b30, ICON as f64))),
            Some(Row::Update) => {
                let detail: SharedString = match &self.update {
                    State::Downloading(_) => status(&self.update).into(),
                    State::Found(_) if update::held() => t("Download failed").into(),
                    state => format!("Vela {}", state.offered().unwrap_or_default()).into(),
                };
                (t("Update available").into(), detail, self.art("update", || art::tile("arrow.down.circle.fill", 0x0a84ff, ICON as f64)))
            }
            Some(Row::Updated) => (t("Vela was updated").into(), concat!("Vela ", env!("CARGO_PKG_VERSION")).into(), self.art("updated", || art::tile("checkmark.circle.fill", 0x34c759, ICON as f64))),
            _ => (format!("= {}", self.calc.as_deref().unwrap_or_default()).into(), t("Calculator").into(), self.art("equals", || art::tile("equal", 0xff9500, ICON as f64))),
        };
        div()
            .absolute()
            .top(px(y))
            .left(px(PAD))
            .w(px(W - 2.0 * PAD))
            .h(px(ROW_H))
            .flex()
            .items_center()
            .rounded(px(8.0))
            .when(selected, |row| row.bg(colors.faint))
            .child(div().ml(px(12.0)).size(px(ICON)).flex_none().flex().items_center().justify_center().children(icon.map(|icon| img(icon))))
            .child(div().ml(px(12.0)).flex_1().min_w_0().truncate().text_size(px(15.0)).font_weight(FontWeight::MEDIUM).child(title))
            .child(div().ml(px(12.0)).mr(px(14.0)).flex_none().max_w(px(330.0)).truncate().text_size(px(12.0)).text_color(if warning { rgb(if dark { 0xff6961 } else { 0xd70015 }).into() } else if selected { colors.secondary } else { colors.quiet }).child(detail))
    }

    /// The bar at the bottom: what the keys do with the selected row.
    fn footer(&mut self, colors: &Palette) -> Div {
        let (action, finder) = match self.row(self.sel) {
            Some(Row::Clip(_)) if access::allowed(access::KEYS) => (t("Paste"), false),
            Some(Row::Calc | Row::Clip(_)) => (t("Copy"), false),
            Some(Row::File(_)) => (t("Open"), true),
            Some(Row::Entry(i)) if matches!(self.index.entries[i].kind, Kind::App(_) | Kind::File(_)) => (t("Open"), true),
            Some(Row::Entry(i)) if matches!(self.index.entries[i].kind, Kind::Pane { .. }) => (t("Open"), false),
            Some(Row::Access) => (t("Open System Settings"), false),
            Some(Row::Update) => (if matches!(self.update, State::Ready(_)) { t("Install and Restart") } else if matches!(self.update, State::Found(_)) { t("Download and Install") } else { "" }, false),
            Some(Row::Updated) => (t("What’s New"), false),
            Some(Row::Entry(_)) => (t("Run"), false),
            None => ("", false),
        };
        let hints: [(&'static str, &[&'static str]); 3] = [(action, &["↵"]), (if finder { t("Show in Finder") } else { "" }, &["⌘", "↵"]), (t("Settings"), &["⌘", ","])];
        let mut bar = div()
            .absolute()
            .bottom(px(1.0)) // inside the window's rim
            .left(px(1.0))
            .right(px(1.0))
            .h(px(FOOTER_H))
            .flex()
            .items_center()
            .rounded_b(px(RADIUS - 1.0))
            .bg(colors.faint.opacity(0.04))
            .border_t_1()
            .border_color(colors.line)
            .text_size(px(12.0))
            .text_color(colors.secondary)
            .child(div().ml(px(18.0)).child(if self.mode == Mode::Clipboard { t("Clipboard History") } else { "" }))
            .child(div().flex_1());
        for (text, keys) in hints.into_iter().filter(|hint| !hint.0.is_empty()) {
            bar = bar.child(div().ml(px(18.0)).child(text));
            for (i, key) in keys.iter().enumerate() {
                let gap = if i == 0 { 7.0 } else { 3.0 };
                bar = bar.child(div().ml(px(gap)).size(px(20.0)).flex_none().rounded(px(5.0)).bg(colors.faint).flex().items_center().justify_center().child(*key));
            }
        }
        bar.child(div().w(px(14.0)).flex_none())
    }
}

/// Byte offset in `text` of the UTF-16 offset `at`, which is how the system counts.
fn byte(text: &str, at: usize) -> usize {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units >= at {
            return i;
        }
        units += c.len_utf16();
    }
    text.len()
}

fn utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    text[..range.start].encode_utf16().count()..text[..range.end].encode_utf16().count()
}

/// What the system's input machinery (key presses, dead keys, input methods) asks and tells the search field.
impl EntityInputHandler for Launcher {
    fn text_for_range(&mut self, range: Range<usize>, adjusted: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let range = byte(&self.query, range.start)..byte(&self.query, range.end);
        *adjusted = Some(utf16(&self.query, &range));
        Some(self.query[range].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: utf16(&self.query, &self.selection()), reversed: self.cursor < self.anchor })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|marked| utf16(&self.query, marked))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None; // what was composed so far stays
    }

    /// Typing: `text` replaces the range the system names, or else the composition, or else the selection.
    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let range = range.map(|range| byte(&self.query, range.start)..byte(&self.query, range.end)).or(self.marked.clone()).unwrap_or(self.selection());
        self.put(range, text, cx);
        later(cx, flush); // see `key`
    }

    /// An input method shows what it has composed so far.
    fn replace_and_mark_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        let range = range.map(|range| byte(&self.query, range.start)..byte(&self.query, range.end)).or(self.marked.clone()).unwrap_or(self.selection());
        let (text, start) = (typed(text), range.start);
        self.query.replace_range(range, &text);
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        let selected = selected.map_or(text.len()..text.len(), |selected| byte(&text, selected.start)..byte(&text, selected.end));
        (self.anchor, self.cursor) = (start + selected.start, start + selected.end);
        self.refresh(cx);
        later(cx, flush);
    }

    /// Where an input method should put its candidate window: at the caret.
    fn bounds_for_range(&mut self, _: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        Some(self.caret)
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(utf16(&self.query, &(0..self.place_at(point))).end)
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.glide(window);
        // The window keeps every image it has drawn until told that one is gone for good.
        for image in self.stale.drain(..) {
            let _ = window.drop_image(image);
        }
        let (colors, dark) = (palette(self.dark), self.dark);
        let lens = if self.mode == Mode::Clipboard {
            self.art("clipboard", || art::glyph("doc.on.clipboard", 17.0, 28.0, dark, 0.55))
        } else {
            self.art("magnifier", || art::glyph("magnifyingglass", 18.0, 28.0, dark, 0.55))
        };
        let root = div()
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(colors.window)
            .rounded(px(RADIUS))
            .border_1()
            .border_color(colors.line)
            .text_color(colors.primary)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_move(cx.listener(Self::pointer))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::click))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .on_scroll_wheel(cx.listener(Self::wheel))
            .child(div().absolute().top(px((INPUT_H - 28.0) / 2.0)).left(px(16.0)).size(px(28.0)).children(lens.map(|lens| img(lens).size(px(28.0)))))
            .child(self.input(&colors, cx));
        if !self.expanded() {
            return root;
        }
        // The list, scrolled by whole pixels and cut off at its edges.
        let offset = (self.offset * 2.0).round() / 2.0;
        let mut list = div().absolute().top(px(LIST_Y)).left_0().w_full().h(px(LIST_H)).overflow_hidden();
        for row in (offset / ROW_H) as usize..self.rows() {
            let y = row as f32 * ROW_H - offset;
            if y >= LIST_H {
                break;
            }
            list = list.child(self.result(row, y, &colors));
        }
        if self.rows() == self.notices() && !self.pending {
            let nothing = self.art("nothing", || art::glyph("magnifyingglass", 30.0, 48.0, dark, 0.25));
            list = list
                .child(div().absolute().top(px(LIST_H * 0.4 - 48.0)).left(px((W - 48.0) / 2.0)).size(px(48.0)).children(nothing.map(|nothing| img(nothing).size(px(48.0)))))
                .child(div().absolute().top(px(LIST_H * 0.4 + 6.0)).w_full().h(px(24.0)).flex().items_center().justify_center().text_size(px(15.0)).font_weight(FontWeight::MEDIUM).text_color(colors.secondary).child(t("No results")));
        }
        if self.bar > 0.0 && self.rows() > ROWS {
            // Where the visible rows are in the whole list. Only drawn while scrolling.
            let length = (LIST_H * ROWS as f32 / self.rows() as f32).max(24.0);
            let start = (LIST_H - length) * offset / self.limit();
            list = list.child(div().absolute().top(px(start)).left(px(W - 6.0)).w(px(3.0)).h(px(length)).rounded(px(1.5)).bg(colors.primary.opacity(0.3 * self.bar)));
        }
        root.child(div().absolute().top(px(INPUT_H)).left(px(1.0)).right(px(1.0)).h(px(1.0)).bg(colors.line)).child(list).child(self.footer(&colors))
    }
}

/// What the functions below work on: the launcher's window, in GPUI's terms and in AppKit's.
struct Stage {
    cx: AsyncApp,
    launcher: WindowHandle<Launcher>,
    native: Native,
}

thread_local! {
    static STAGE: OnceCell<Stage> = const { OnceCell::new() };
}

fn with_stage<R>(f: impl FnOnce(&Stage) -> R) -> Option<R> {
    STAGE.with(|stage| stage.get().map(f))
}

/// Runs `f` on the launcher. Like everything below, not to be called from inside GPUI.
fn update<R>(f: impl FnOnce(&mut Launcher, &mut Window, &mut Context<Launcher>) -> R) -> Option<R> {
    with_stage(|stage| stage.cx.update(|cx| stage.launcher.update(cx, f).ok()).ok().flatten()).flatten()
}

/// Runs `f` on the application from outside GPUI: from a menu item or the hotkey.
pub fn with_app(f: impl FnOnce(&mut App)) {
    with_stage(|stage| stage.cx.update(f).ok());
}

/// Builds the (hidden) window. Everything is created up front so that showing
/// it later is only an order-front. `index` is scanned on another thread
/// meanwhile and collected here.
pub fn init(cx: &mut App, index: std::thread::JoinHandle<Index>) -> Option<WindowHandle<Launcher>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.0), px(0.0)), size(px(W), px(H))))),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp, // a panel that takes the keyboard without activating the app
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent, // around the rounded corners
        ..Default::default()
    };
    let index = index.join().unwrap_or_else(|_| Index::load());
    cx.open_window(options, |window, cx| cx.new(|cx| Launcher::new(index, window, cx))).ok()
}

/// Makes the window GPUI built into the launcher's panel: no title bar, rounded, above everything.
pub fn adopt(cx: &mut AsyncApp, launcher: WindowHandle<Launcher>) -> Option<()> {
    let view = launcher.update(cx, |_, window, _| native::view(window)).ok()??;
    let window = view.window()?;
    window.setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel);
    window.setLevel(NSPopUpMenuWindowLevel);
    window.setAnimationBehavior(NSWindowAnimationBehavior::None);
    window.setAcceptsMouseMovedEvents(true);
    window.makeFirstResponder(Some(&view));
    window.unregisterDraggedTypes(); // GPUI takes files dropped on its windows: the launcher has no use for any, least of all for its own results
    let native = native::adopt(view, RADIUS as f64)?;
    STAGE.with(|stage| stage.set(Stage { cx: cx.clone(), launcher, native }).ok())
}

/// Scans the apps again and starts over, after a setting that shapes the results changed.
pub fn reload(cx: &mut App) {
    later(cx, || {
        update(|this, _, cx| this.load(Index::load(), cx));
        settle();
    });
}

/// Draws the launcher again after a setting that changes its looks.
pub fn redraw(cx: &mut App) {
    later(cx, || {
        update(|_, _, cx| cx.notify());
        settle();
    });
}

/// Draws the window now if it is hidden, so that showing it later has nothing left to draw.
/// GPUI itself only draws windows that can be seen.
fn settle() {
    if with_stage(|stage| !stage.native.window.occlusionState().contains(NSWindowOcclusionState::Visible)).unwrap_or(false) {
        flush();
    }
}

/// Does right after launch what would otherwise make the first keystrokes
/// and the first few frames slow. Everything here also happens on demand.
pub fn warm() {
    flush();
    // The first results: laying out and drawing the list, and the window at its full height.
    update(|this, _, cx| this.put(0..0, "a", cx));
    flush();
    with_stage(|stage| {
        // The first key event through the input system loads keyboard layouts
        // and input methods. Escape is safe to send: it hides a hidden window.
        if let Some(escape) = key_event("\u{1b}", 53, NSEventModifierFlags::empty(), stage) {
            stage.native.window.sendEvent(&escape);
        }
    });
    update(|this, _, cx| this.reset(cx));
    flush();
}

pub fn visible() -> bool {
    with_stage(|stage| stage.native.window.isVisible()).unwrap_or(false)
}

/// How it stands with a newer version, in a few words. Nothing before it was ever looked for.
pub fn update_status(state: &State) -> Option<&'static str> {
    Some(match state {
        State::Idle => return None,
        State::Checking => t("Checking…"),
        State::Current => t("Vela is up to date"),
        State::Failed => t("Could not check for updates"),
        State::Downloading(_) => t("Downloading…"),
        State::Found(_) | State::Ready(_) => t("Update available"),
    })
}

/// Does the steps of getting a newer version one after the other, in the background, and has the
/// launcher and the settings show how it stands after each. With `then`, what they led to is
/// installed in the end.
pub fn updating(cx: &mut App, steps: &'static [fn()], then: bool) {
    cx.spawn(async move |cx| {
        for step in steps {
            cx.background_executor().spawn(async move { step() }).await;
            update_changed(cx);
        }
        if then {
            let _ = cx.update(install);
        }
    })
    .detach();
}

/// Something about a newer version changed: the launcher and the settings show how it stands now.
/// What Vela does about it unasked happens on a thread of its own, which cannot tell them (see `main`).
pub fn update_changed(cx: &mut AsyncApp) {
    update(|this, _, cx| this.news(cx));
    flush(); // the window may have rows to show now that it had not
    let _ = cx.update(settings::redraw);
}

/// Puts the newer version in this one's place and quits for it. If that cannot be done here, or
/// there is nothing to put there, the page of the release opens: there it can be had by hand.
pub fn install(cx: &mut App) {
    if matches!(update::state(), State::Ready(_)) && update::install() {
        return cx.quit();
    }
    update::open_page();
    later(cx, hide);
}

/// What the launcher's hotkey does.
pub fn toggle() {
    if visible() { hide() } else { show() }
}

/// What the clipboard hotkey does: shows the clipboard history, or hides it if that is what is showing.
pub fn toggle_clipboard() {
    let showing = update(|this, _, _| this.mode == Mode::Clipboard).unwrap_or(false);
    match (visible(), showing) {
        (true, true) => hide(),
        (true, false) => show_clipboard(),
        (false, _) => {
            show_clipboard();
            show();
        }
    }
}

/// Turns the launcher, shown or not, to the clipboard history.
pub fn show_clipboard() {
    update(|this, _, cx| this.enter(Mode::Clipboard, cx));
    flush();
}

/// Something was copied: the history, if it is showing, lists it.
pub fn clipboard_changed() {
    if update(|this, _, cx| this.mode == Mode::Clipboard && (this.refresh(cx), true).1).unwrap_or(false) {
        settle();
    }
}

pub fn show() {
    present();
    focus();
}

/// Puts the window on screen. Pixels come first: taking the keyboard focus
/// costs several round trips to the window server, and those can wait the
/// millisecond or two until the window is visible.
pub fn present() {
    update(|this, _, cx| this.prepare(cx));
    flush(); // whatever changed while it was hidden
    place();
    with_stage(|stage| {
        stage.native.window.orderFrontRegardless();
        // SAFETY: a class method without arguments.
        let _: () = unsafe { msg_send![class!(CATransaction), flush] };
    });
}

/// The screen the pointer is on.
fn screen_at(point: NSPoint) -> Option<Retained<NSScreen>> {
    let mtm = objc2::MainThreadMarker::new()?;
    let inside = |screen: &Retained<NSScreen>| {
        let f = screen.frame();
        // As AppKit's own `NSMouseInRect` has it: the pointer's row counts up from above the lower edge to the upper one.
        point.x >= f.origin.x && point.x < f.origin.x + f.size.width && point.y > f.origin.y && point.y <= f.origin.y + f.size.height
    };
    NSScreen::screens(mtm).to_vec().into_iter().find(inside).or_else(|| NSScreen::mainScreen(mtm))
}

/// A rectangle of AppKit's as left, bottom, width and height.
fn edges(rect: objc2_foundation::NSRect) -> [f64; 4] {
    [rect.origin.x, rect.origin.y, rect.size.width, rect.size.height]
}

/// Puts the window where the settings have it, on the screen the pointer is on: by default
/// in the middle of its upper third. The top edge is what is placed, and what stays put
/// when the window grows to show results.
pub fn place() {
    with_stage(|stage| {
        let window = &stage.native.window;
        if native::UNSEEN.load(Ordering::Relaxed) {
            return window.setFrameOrigin(FAR);
        }
        let Some(screen) = screen_at(NSEvent::mouseLocation()) else { return };
        let (f, (across, up)) = (screen.frame(), config::get().position);
        let (x, top, _) = snap(f.origin.x + f.size.width * across - W as f64 / 2.0, f.origin.y + f.size.height * up, edges(screen.visibleFrame()), edges(f), 0.0);
        window.setFrameOrigin(NSPoint::new(x, top - window.frame().size.height));
    });
}

/// How close to one of its fixed places the window has to be dragged to lock in there,
/// and how far those are from the edges of the screen, in points.
const PULL: f64 = 14.0;
const EDGE: f64 = 16.0;

/// Where a window ends up whose top left corner was dragged to `x`, `top`, on a screen with
/// the `frame` of which `visible` is not taken by the menu bar and the Dock. Within `pull`
/// points of one of its fixed places it locks in there: at the left edge, in the middle or
/// at the right edge, and at the top, where it is by default, in the middle or at the bottom.
/// Which of the two directions locked in comes back as well (1 across, 2 up and down).
/// Wherever it is, all of it stays on the screen, also when it is showing results.
fn snap(x: f64, top: f64, visible: [f64; 4], frame: [f64; 4], pull: f64) -> (f64, f64, u8) {
    let lock = |at: f64, places: &[f64]| places.iter().copied().filter(|place| (place - at).abs() <= pull).min_by(|a, b| (a - at).abs().total_cmp(&(b - at).abs()));
    let (left, right) = (visible[0], visible[0] + visible[2] - W as f64);
    let (low, high) = (visible[1] + H as f64, visible[1] + visible[3]);
    let across = lock(x, &[left + EDGE, frame[0] + (frame[2] - W as f64) / 2.0, right - EDGE]);
    let up = lock(top, &[high - EDGE, frame[1] + frame[3] * config::PLACE.1, visible[1] + (visible[3] + H as f64) / 2.0, low + EDGE]);
    let within = |at: f64, least: f64, most: f64| at.min(most).max(least).round(); // a screen smaller than the window keeps its top left corner
    (within(across.unwrap_or(x), left, right), within(up.unwrap_or(top), low, high.max(low)), across.is_some() as u8 | (up.is_some() as u8) << 1)
}

/// Where the pointer is and where the window's top left corner is: what moving the window starts from.
fn hold() -> Option<(NSPoint, NSPoint)> {
    with_stage(|stage| {
        let frame = stage.native.window.frame();
        (NSEvent::mouseLocation(), NSPoint::new(frame.origin.x, frame.origin.y + frame.size.height))
    })
}

/// Moves the window along with the pointer that took `hold` of it, locking in at its fixed places.
fn drag((from, corner): (NSPoint, NSPoint)) {
    thread_local!(static LOCKED: std::cell::Cell<u8> = const { std::cell::Cell::new(0) });
    with_stage(|stage| {
        let (pointer, window) = (NSEvent::mouseLocation(), &stage.native.window);
        let Some(screen) = screen_at(pointer) else { return };
        let (x, top, locked) = snap(corner.x + pointer.x - from.x, corner.y + pointer.y - from.y, edges(screen.visibleFrame()), edges(screen.frame()), PULL);
        if locked & !LOCKED.replace(locked) != 0 {
            // Locking in can be felt on a trackpad: the tick of two things lining up (1), now (1).
            // SAFETY: a class method that returns an object, and a method of it that takes two enumerations.
            unsafe {
                let trackpad: Option<Retained<AnyObject>> = msg_send![class!(NSHapticFeedbackManager), defaultPerformer];
                if let Some(trackpad) = trackpad {
                    let _: () = msg_send![&trackpad, performFeedbackPattern: 1isize, performanceTime: 1usize];
                }
            }
        }
        window.setFrameOrigin(NSPoint::new(x, top - window.frame().size.height));
    });
}

/// Has the pointer carry the app, file or folder at `path` out of the window, as its icon,
/// which lay at `icon` in the window: `event` is what moved the pointer with it. Dropped
/// where it is taken, in the Dock for one, the launcher has done its part and goes. Let go
/// of anywhere else, the icon comes back and the launcher stays.
fn carry(path: &str, icon: NSRect, event: &NSEvent) {
    with_stage(|stage| {
        if let Some(image) = art::file_image(path) {
            native::carry(&stage.native, path, &image, icon, event, hide);
        }
    });
}

/// Writes down where the window is, as parts of its screen, if that is not where it was.
fn keep() {
    let at = with_stage(|stage| {
        let (frame, f) = (stage.native.window.frame(), stage.native.window.screen()?.frame());
        Some(((frame.origin.x + W as f64 / 2.0 - f.origin.x) / f.size.width, (frame.origin.y + frame.size.height - f.origin.y) / f.size.height))
    });
    let was = config::get().position;
    if let Some(at) = at.flatten().filter(|at| (at.0 - was.0).abs() > 0.0005 || (at.1 - was.1).abs() > 0.0005) {
        config::update(|config| config.position = (at.0.clamp(0.0, 1.0), at.1.clamp(0.0, 1.0)));
    }
}

/// Puts the launcher back where it is by default.
pub fn center(cx: &mut App) {
    config::update(|config| config.position = config::PLACE);
    later(cx, place);
}

/// Directs the keyboard to the window.
pub fn focus() {
    if !native::UNSEEN.load(Ordering::Relaxed) {
        with_stage(|stage| stage.native.window.makeKeyWindow());
    }
}

pub fn hide() {
    let shown = with_stage(|stage| {
        let shown = stage.native.window.isVisible();
        if shown {
            stage.native.window.orderOut(None);
        }
        shown
    });
    // Shown by opening Vela while it runs, or over its settings, the launcher was a window of the
    // app in front. If it was the last one, the app that was in front before is again.
    if shown == Some(true) && with_stage(|stage| stage.cx.update(settings::showing).ok()).flatten() == Some(false) {
        native::step_back();
    }
    // That this version is the newer one was to be told once. It was if the row saying so was
    // there to see: not in the clipboard history, and not under a still newer version on offer.
    if shown == Some(true) && update(|this, _, _| matches!(this.first(), Some(Row::Updated))).unwrap_or(false) {
        update::seen();
    }
    // Reset now, off the critical path, so the next show has nothing to do.
    update(|this, _, cx| this.reset(cx));
    settle();
    if !native::UNSEEN.load(Ordering::Relaxed) {
        // What the next show should know, asked while nobody waits.
        std::thread::spawn(|| {
            settings::refresh();
            if access::missing() {
                access::look_for_disk(); // it may have been given since
            }
        });
    }
}

/// Gives the window the height its content asks for, draws whatever changed and commits
/// both to the window server now, instead of at the next screen refresh.
pub fn flush() {
    let expanded = update(|this, _, _| this.expanded()).unwrap_or(true);
    with_stage(|stage| {
        native::resize(&stage.native, if expanded { H } else { INPUT_H } as f64);
        native::flush(&stage.native);
    });
}

fn key_event(characters: &str, code: u16, flags: NSEventModifierFlags, stage: &Stage) -> Option<Retained<NSEvent>> {
    let characters = NSString::from_str(characters);
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::ZERO, flags, 0.0, stage.native.window.windowNumber(), None, &characters, &characters, false, code,
    )
}

/// Benchmark hook: delivers a real key-down event to the window, so it takes the
/// same path as typing does: the key with `code` that types `characters`, with `flags` held.
pub fn press(characters: &str, code: u16, flags: NSEventModifierFlags) {
    with_stage(|stage| match key_event(characters, code, flags, stage) {
        Some(event) if flags.contains(NSEventModifierFlags::Command) => drop(stage.native.window.performKeyEquivalent(&event)), // what the application does with command keys
        Some(event) => stage.native.window.sendEvent(&event),
        None => {}
    });
}

/// A place no screen shows. With `native::UNSEEN` set, windows go there and none takes the
/// keyboard, so that taking their picture or their time disturbs nobody.
pub const FAR: NSPoint = NSPoint::new(-20000.0, -20000.0);

/// Benchmark hook: the window's number in the window server.
pub fn window() -> isize {
    with_stage(|stage| stage.native.window.windowNumber()).unwrap_or(0)
}

/// Benchmark hook: empties the query, returning what was in it.
pub fn clear() -> String {
    update(|this, _, cx| {
        let query = this.query.clone();
        this.put(0..query.len(), "", cx);
        query
    })
    .unwrap_or_default()
}

/// Applies the appearance chosen in the settings.
pub fn theme() {
    native::theme(config::get().theme);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locking_in() {
        // A screen of 1440 by 900 points with a menu bar of 25 and a Dock of 70.
        let (visible, frame, w, h) = ([0.0, 70.0, 1440.0, 805.0], [0.0, 0.0, 1440.0, 900.0], W as f64, H as f64);
        let at = |x, top| snap(x, top, visible, frame, PULL);
        assert_eq!(at(300.0, 600.0), (300.0, 600.0, 0)); // free
        assert_eq!(at((1440.0 - w) / 2.0 + 9.0, 600.0), ((1440.0 - w) / 2.0, 600.0, 1)); // the middle
        assert_eq!(at(300.0, 728.0), (300.0, 720.0, 2)); // where it is by default
        assert_eq!(at(20.0, 868.0), (16.0, 859.0, 3)); // top left
        assert_eq!(at(1440.0 - w - 3.0, 75.0 + h), (1440.0 - w - 16.0, 70.0 + h + 16.0, 3)); // bottom right
        assert_eq!(at(-200.0, 2000.0), (0.0, 875.0, 0)); // not off the screen
        assert_eq!(at(5000.0, -50.0), (1440.0 - w, 70.0 + h, 0)); // and not under the Dock when it shows results
        // Put where the settings say, nothing pulls.
        assert_eq!(snap(371.0, 715.0, visible, frame, 0.0), (371.0, 715.0, 0));
        // A screen too small for the window keeps its top left corner in sight.
        assert_eq!(snap(100.0, 100.0, [0.0, 0.0, 600.0, 400.0], [0.0, 0.0, 600.0, 400.0], PULL).0, 0.0);
    }
}
