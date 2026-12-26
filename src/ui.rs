//! Reuse one panel and prepare it while hidden to keep the hotkey fast.

use crate::art::{self, Sprite};
use crate::files::{self, Found, Pass};
use crate::index::{Action, Command, Hit, Index, Kind, Setting};
use crate::lang::{self, t};
use crate::native::{self, Native, later};
use crate::update::{self, State};
use crate::{access, calc, clipboard, config, hotkey, settings, windows};
use gpui::prelude::*;
use gpui::{
    App, AsyncApp, Bounds, ContentMask, Context, Div, ElementInputHandler, EntityInputHandler, FocusHandle, FontWeight, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollWheelEvent, ShapedLine, SharedString, TextRun, UTF16Selection, UnderlineStyle, Window, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, canvas, div, fill, img, point, px, rgb, size, white,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSPopUpMenuWindowLevel, NSScreen, NSWindowAnimationBehavior, NSWindowStyleMask, NSWorkspace};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::cell::OnceCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

const W: f32 = 680.0;
const INPUT_H: f32 = 58.0;
const ROW_H: f32 = 44.0;
const ROWS: usize = 8;
const PAD: f32 = 8.0;
const LIST_Y: f32 = INPUT_H + PAD;
const LIST_H: f32 = ROWS as f32 * ROW_H;
const FOOTER_H: f32 = 38.0;
const H: f32 = LIST_Y + LIST_H + PAD + FOOTER_H;
const ICON: f32 = 32.0;
const ICON_X: f32 = PAD + 12.0;
const TEXT_X: f32 = ICON_X + ICON + 10.0;
const TOOLS_W: f32 = 88.0;
const TEXT_SIZE: f32 = 17.0; // System font layout slows down at 18 pt.
const CARET_H: f32 = 22.0;
const BLINK: Duration = Duration::from_millis(530);
const LINGER: Duration = Duration::from_millis(800); // How long the scroll bar stays, and
const FADE: Duration = Duration::from_millis(250); // how long it takes to go.
const LOOK: Duration = Duration::from_millis(80); // Between two searches with Spotlight.
const ROOM: f32 = 4.0;
const RADIUS: f32 = 15.0;
const LIFT: f32 = 4.0;

pub struct Palette {
    pub window: Hsla,
    pub glass: Hsla,
    pub raised: Hsla,
    pub primary: Hsla,
    pub secondary: Hsla,
    pub warning: Hsla,
    pub quiet: Hsla,
    pub faint: Hsla,
    pub line: Hsla,
    pub selection: Hsla,
    pub highlight: Hsla,
}

pub fn palette(dark: bool, accent: Hsla, solid: bool) -> Palette {
    let ink = if dark { white() } else { rgb(0x121522).into() };
    let window: Hsla = rgb(if dark { 0x191b22 } else { 0xf3f5fa }).into();
    let highlight = accent.blend(ink.opacity(if dark { 0.34 } else { 0.18 }));
    Palette {
        window,
        glass: window.opacity(if solid { 1.0 } else { 0.94 }),
        raised: if dark { rgb(0x252831).into() } else { white() },
        primary: ink.opacity(0.96),
        secondary: ink.opacity(0.78),
        warning: rgb(if dark { 0xff6961 } else { 0xd70015 }).into(),
        quiet: ink.opacity(0.68),
        faint: ink.opacity(if dark { 0.08 } else { 0.05 }),
        line: ink.opacity(if dark { 0.105 } else { 0.09 }),
        selection: highlight.opacity(if dark { 0.24 } else { 0.14 }),
        highlight,
    }
}

// Keep the panel and result selection neutral regardless of the system accent.
fn launcher_palette(dark: bool, solid: bool) -> Palette {
    let window: Hsla = rgb(if dark { 0x202021 } else { 0xfafafa }).into();
    let base = palette(dark, window, solid);
    Palette {
        window,
        glass: window.opacity(if solid { 1.0 } else { 0.94 }),
        selection: base.primary.opacity(if dark { 0.115 } else { 0.085 }),
        ..base
    }
}

pub fn is_dark(window: &Window) -> bool {
    matches!(window.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Search,
    Clipboard,
}

// Only the background travels. Actions follow sel immediately.
struct SelectionMotion {
    started: Instant,
    shift: f32,
    inset: f32,
}

impl SelectionMotion {
    const DURATION: Duration = Duration::from_millis(130);

    fn start(previous: Option<&Self>, from: usize, to: usize, now: Instant) -> Self {
        let (shift, inset) = previous.map_or((0.0, 0.0), |motion| motion.sample(now));
        let distance = (from as f32 - to as f32) * ROW_H + shift;
        // Expand in place on large jumps instead of sweeping over unrelated results.
        if distance.abs() > ROW_H * 1.75 {
            Self { started: now, shift: 0.0, inset: 5.0 }
        } else {
            Self { started: now, shift: distance, inset }
        }
    }

    fn sample(&self, now: Instant) -> (f32, f32) {
        let t = (now.duration_since(self.started).as_secs_f32() / Self::DURATION.as_secs_f32()).min(1.0);
        let remaining = (1.0 - t).powi(3);
        (self.shift * remaining, self.inset * remaining)
    }
}

pub struct Launcher {
    focus: FocusHandle,
    index: Index,
    reindex: Option<gpui::Task<()>>,
    finding: Option<gpui::Task<()>>,
    mode: Mode,
    query: String,
    cursor: usize,
    anchor: usize,
    marked: Option<Range<usize>>, // IME composition in UTF-8 bytes
    line: Option<ShapedLine>,
    field: Bounds<Pixels>,
    caret: Bounds<Pixels>,
    caret_visible: bool,
    edited: Instant,
    blink: Option<gpui::Task<()>>,
    shift: f32,
    dragging: bool,
    moving: Option<(NSPoint, NSPoint)>,
    held: Option<(String, Point<Pixels>)>,
    recalled: usize,
    hits: Vec<Hit>,
    good: usize,
    answer: Option<Row>,
    update: State,
    arrived: bool,
    files: Vec<Found>,
    asked: u64,
    pending: bool,
    wanted: Option<files::Query>,
    looked: Option<Instant>,
    waiting: Option<gpui::Task<()>>,
    looking: Option<gpui::Task<()>>,
    clips: Vec<usize>,
    paste_target: Option<i32>,
    sel: usize,
    motion: Option<SelectionMotion>,
    reduce_motion: bool,
    offset: f32,
    target: f32,
    bar: f32,
    scrolled: Option<Instant>,
    ticked: Option<Instant>,
    lingering: Option<gpui::Task<()>>,
    hover: Option<Option<usize>>,
    icons: Vec<Option<Sprite>>,
    stale: Vec<Sprite>,
    kinds: HashMap<String, Option<Sprite>>,
    dates: Option<clipboard::DateFormat>,
    stamps: HashMap<u64, SharedString>,
    clip_lines: HashMap<usize, SharedString>,
    shortcuts: HashMap<usize, SharedString>,
    art: HashMap<&'static str, Option<Sprite>>,
    rendering: Option<gpui::Task<()>>,
    dark: bool,
    accent: Hsla,
    solid: bool,
    scale: f32,
}

#[derive(Clone)]
enum Row {
    Update,
    Updated,
    Calc(SharedString),
    Link(SharedString),
    Entry(usize),
    File(usize),
    Clip(usize),
}

enum IconSource {
    App(String),
    File(String),
    Command(&'static Command),
}

impl IconSource {
    fn render(&self) -> Option<Sprite> {
        let side = ICON as f64;
        match self {
            Self::Command(command) if command.symbol.is_empty() => art::icon_sprite(side),
            Self::Command(command) => art::tile(command.symbol, command.color, side),
            Self::App(path) => art::file_icon(path, side),
            Self::File(path) => {
                let enabled = {
                    let config = config::get();
                    config.files && config.history
                };
                enabled.then(|| art::file_icon(path, side)).flatten()
            }
        }
    }
}

// Return the number of index hits to display above Spotlight.
fn search_index(index: &Index, text: &str, query: Option<&files::Query>, hits: &mut Vec<Hit>) -> usize {
    let length = index.search(text, hits);
    if query.is_some_and(files::Query::hinted) {
        return index.prioritize_exact_nonfiles(text, hits);
    }
    let strong = |hit: &Hit| hit.above_files(length);
    if let Some(query) = query.filter(|q| q.predicting()) {
        // A shortcut learned for "x folder" also fires for "x folde".
        // Keep real matches ahead of guesses, even without a Spotlight copy.
        let above = |hit: &Hit| {
            let entry = &index.entries[hit.entry as usize];
            match entry.kind {
                Kind::File(_) => query.exact_name(&entry.name),
                _ => strong(hit),
            }
        };
        hits.sort_by_cached_key(|hit| !above(hit));
        return hits.partition_point(above);
    }
    hits.iter().take_while(|hit| strong(hit)).count()
}

// Keep strong index hits in place. Below them, a preferred Spotlight copy
// takes precedence over a learned shortcut to the same file.
fn deduplicate(index: &Index, hits: &mut Vec<Hit>, good: usize, files: &mut Vec<Found>) {
    files.retain(|file| {
        let keep = if file.preferred() { good } else { hits.len() };
        !hits[..keep].iter().any(|hit| matches!(&index.entries[hit.entry as usize].kind, Kind::File(path) if *path == file.path))
    });
    if files.first().is_some_and(Found::preferred) {
        hits.retain(|hit| match &index.entries[hit.entry as usize].kind {
            Kind::File(path) => !files.iter().any(|file| file.preferred() && *path == file.path),
            _ => true,
        });
    }
}

fn brief(folder: &str) -> String {
    let letters: Vec<char> = folder.chars().collect();
    if letters.len() <= 44 {
        return folder.to_string();
    }
    letters[..18].iter().chain(&['…']).chain(&letters[letters.len() - 24..]).collect()
}

const LONGEST: usize = 1000;

// Look no further than `room` bytes: someone may paste a whole book.
fn typed(text: &str, room: usize) -> String {
    let mut line = String::new();
    for c in text.chars().map(|c| if c == '\n' || c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()) {
        if line.len() + c.len_utf8() > room {
            break;
        }
        line.push(c);
    }
    line
}

fn web_link(query: &str) -> Option<url::Url> {
    let text = query.trim();
    let explicit = text.split_once("://").filter(|(scheme, _)| scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"));
    let rest = explicit.map_or(text, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') || authority.ends_with(':') || text.contains('\\') || text.contains(char::is_whitespace) {
        return None;
    }
    let url = if explicit.is_some() {
        url::Url::parse(text).ok()?
    } else {
        let host = authority.split(':').next()?;
        let (_, suffix) = host.rsplit_once('.')?;
        // URL parsers also accept decimals like 1.5 as IPs.
        if host.parse::<std::net::Ipv4Addr>().is_err() && (suffix.len() < 2 || !suffix.chars().all(char::is_alphabetic)) {
            return None;
        }
        // Keep ordinary filenames in file search. An explicit scheme or path disambiguates them.
        if text == host && files::common_extension(&suffix.to_lowercase()) {
            return None;
        }
        url::Url::parse(&format!("https://{text}")).ok()?
    };
    if let Some(domain) = url.domain() {
        let invalid = |label: &str| {
            label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') || !label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        };
        if domain.split('.').any(invalid) {
            return None;
        }
    }
    Some(url)
}

fn answer(query: &str) -> Option<Row> {
    let english = lang::code() == "en";
    if let Some(result) = calc::eval(query, english) {
        return Some(Row::Calc(if english { result } else { result.replace('.', ",") }.into()));
    }
    web_link(query).map(|url| Row::Link(String::from(url).into()))
}

impl Launcher {
    fn new(index: Index, window: &mut Window, cx: &mut Context<Self>) -> Launcher {
        let focus = cx.focus_handle();
        window.focus(&focus);
        cx.observe_window_appearance(window, |this, window, _| {
            for (icon, entry) in this.icons.iter_mut().zip(&this.index.entries) {
                if matches!(entry.kind, Kind::Command(_)) {
                    this.stale.extend(icon.take());
                }
            }
            this.stale.extend(this.art.drain().filter_map(|(_, image)| image));
            (this.dark, this.accent) = (is_dark(window), native::accent());
            redraw();
        })
        .detach();
        // GPUI redraws what it changes itself, such as a button under the pointer.
        cx.observe_self(|_, _| redraw()).detach();
        cx.observe_window_bounds(window, |this, window, _| {
            if this.scale != window.scale_factor() {
                this.scale = window.scale_factor();
                redraw();
            }
        })
        .detach();
        cx.observe_window_activation(window, |_, window, cx| {
            // GPUI lays out the window again after this. Do it now rather than for the first key.
            redraw();
            if !window.is_window_active() {
                // A second hotkey press may have reopened the panel before this runs.
                later(cx, || {
                    if with_stage(|stage| stage.native.window.isVisible() && !stage.native.window.isKeyWindow()) == Some(true) {
                        hide();
                    }
                });
            }
        })
        .detach();
        let mut launcher = Launcher {
            focus,
            icons: Vec::new(),
            stale: Vec::new(),
            kinds: HashMap::new(),
            dates: None,
            stamps: HashMap::new(),
            clip_lines: HashMap::new(),
            shortcuts: HashMap::new(),
            art: HashMap::new(),
            rendering: None,
            index: Index::default(),
            reindex: None,
            finding: None,
            mode: Mode::Search,
            query: String::new(),
            cursor: 0,
            anchor: 0,
            marked: None,
            line: None,
            field: Bounds::default(),
            caret: Bounds::default(),
            caret_visible: true,
            edited: Instant::now(),
            blink: None,
            shift: 0.0,
            dragging: false,
            moving: None,
            held: None,
            recalled: 0,
            hits: Vec::new(),
            good: 0,
            answer: None,
            update: State::Idle,
            arrived: false,
            files: Vec::new(),
            asked: 0,
            pending: false,
            wanted: None,
            looked: None,
            waiting: None,
            looking: None,
            clips: Vec::new(),
            paste_target: None,
            sel: 0,
            motion: None,
            reduce_motion: false,
            offset: 0.0,
            target: 0.0,
            bar: 0.0,
            scrolled: None,
            ticked: None,
            lingering: None,
            hover: None,
            dark: is_dark(window),
            accent: native::accent(),
            solid: NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency(),
            scale: window.scale_factor(),
        };
        launcher.load(index, cx);
        launcher
    }

    fn load(&mut self, index: Index, cx: &mut Context<Self>) {
        // A language change invalidates both the formatter and its output.
        self.dates = None;
        self.stamps.clear();
        self.reindex = None;
        let old = std::mem::replace(&mut self.icons, vec![None; index.entries.len()]);
        self.stale.extend(old.into_iter().flatten());
        self.index = index;
        self.render_icons(cx);
        self.refresh(cx);
        self.find_files(cx);
    }

    // Read the index again if apps came or went, or if the language is another. The panel never waits for this.
    fn check_index(&mut self, cx: &mut Context<Self>) {
        let check = self.index.check_for_changes();
        self.reindex = Some(cx.spawn(async move |this, cx| {
            let fresh = cx.background_executor().spawn(async move { check() }).await;
            let _ = this.update(cx, |this, cx| {
                this.reindex = None;
                if let Some(index) = fresh && !this.navigating() {
                    this.load(index, cx);
                }
            });
        }));
    }

    // Add the files Vela learned about, once it knows that they still exist.
    fn find_files(&mut self, cx: &mut Context<Self>) {
        let find = self.index.learned_files();
        self.finding = Some(cx.spawn(async move |this, cx| {
            let files = cx.background_executor().spawn(async move { find() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.navigating() {
                    // Try again the next time the panel opens.
                    this.finding = None;
                } else if !files.is_empty() {
                    this.change_index(|index| index.add(files), cx);
                    this.refresh(cx);
                }
            });
        }));
    }

    // Don't move the selection while someone goes through the results.
    fn navigating(&self) -> bool {
        self.sel != self.home() || self.held.is_some()
    }

    // Entries can come and go. Match icons by stable ID instead of reusing
    // their old positions or rasterizing them again.
    fn change_index(&mut self, change: impl FnOnce(&mut Index), cx: &mut Context<Self>) {
        let mut cached: HashMap<_, _> = self.index.entries.iter().zip(self.icons.drain(..))
            .filter_map(|(entry, icon)| Some((entry.id().to_owned(), icon?))).collect();
        change(&mut self.index);
        self.icons.extend(self.index.entries.iter().map(|entry| cached.remove(entry.id())));
        self.stale.extend(cached.into_values());
        self.render_icons(cx);
    }

    fn reconfigure(&mut self, setting: Setting, cx: &mut Context<Self>) {
        self.reindex = None;
        self.recalled = 0;
        if setting == Setting::RememberQueries {
            let remember = config::get().remember_queries;
            self.index.remember_queries(remember);
            return self.refresh(cx);
        }
        self.change_index(|index| index.reconfigure(setting), cx);
        if matches!(setting, Setting::History | Setting::Files) {
            self.find_files(cx);
        }
        if self.mode == Mode::Clipboard && !config::get().clipboard {
            self.reset(cx);
        } else {
            self.refresh(cx);
        }
    }

    // Work in small batches, most used first. Replacing the task cancels
    // pending batches for the previous index without a polling timer.
    fn render_icons(&mut self, cx: &mut Context<Self>) {
        let mut missing: Vec<_> = self.index.entries.iter().enumerate().filter_map(|(i, entry)| {
            if self.icons[i].is_some() {
                return None;
            }
            let source = match &entry.kind {
                Kind::App(path) | Kind::Pane { path, .. } => IconSource::App(path.clone()),
                Kind::File(path) => IconSource::File(path.clone()),
                Kind::Command(command) => IconSource::Command(command),
            };
            Some((entry.usage, i, source))
        }).collect();
        missing.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| {
            matches!(b.2, IconSource::Command(_)).cmp(&matches!(a.2, IconSource::Command(_)))
        }));
        self.rendering = (!missing.is_empty()).then(|| cx.spawn(async move |this, cx| {
            let mut work = missing.into_iter();
            while work.len() > 0 {
                let batch: Vec<_> = work.by_ref().take(16).collect();
                let ready: Vec<_> = cx.background_executor().spawn(async move {
                    batch.into_iter().filter_map(|(_, i, source)| {
                        objc2::rc::autoreleasepool(|_| Some((i, source.render()?)))
                    }).collect()
                }).await;
                if this.update(cx, |this, _| {
                    // A batch outside the visible range needs no redraw.
                    let first = (this.offset / ROW_H) as usize;
                    let shown = this.mode == Mode::Search && this.expanded() && (first..first + ROWS + 1).any(|row| {
                        matches!(this.row(row), Some(Row::Entry(i)) if this.icons[i].is_none() && ready.iter().any(|(at, _)| *at == i))
                    });
                    for (i, icon) in ready {
                        this.icons[i].get_or_insert(icon);
                    }
                    if shown {
                        redraw();
                    }
                }).is_err() {
                    break;
                }
            }
        }));
    }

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
            return self.first();
        }
        let Some(row) = row.checked_sub(self.above()) else { return self.answer.clone() };
        // Files fall between strong and weak matches.
        let hit = |at: usize| self.hits.get(at).map(|hit| Row::Entry(hit.entry as usize));
        match row.checked_sub(self.good) {
            None => hit(row),
            Some(file) if file < self.files.len() => Some(Row::File(file)),
            Some(_) => hit(row - self.files.len()),
        }
    }

    fn first(&self) -> Option<Row> {
        if self.update.offered().is_some() { Some(Row::Update) } else { self.arrived.then_some(Row::Updated) }
    }

    fn notices(&self) -> usize {
        self.first().is_some() as usize
    }

    fn above(&self) -> usize {
        self.notices() + self.answer.is_some() as usize
    }

    // Skip notices on Return unless there are no results.
    fn home(&self) -> usize {
        if self.rows() > self.notices() { self.notices() } else { 0 }
    }

    fn known(&self) -> State {
        if self.mode == Mode::Search { update::state() } else { State::Idle }
    }

    fn renewed(&self) -> bool {
        self.mode == Mode::Search && update::arrived()
    }

    // Preserve selection and scroll position when an update row appears or disappears.
    fn news(&mut self) {
        let before = self.notices();
        (self.update, self.arrived) = (self.known(), self.renewed());
        let after = self.notices();
        if after != before {
            self.motion = None;
            self.sel = if self.sel >= before { self.sel + after - before } else { self.sel }.min(self.rows().saturating_sub(1));
            if self.target > 0.0 {
                let moved = (after as f32 - before as f32) * ROW_H;
                (self.target, self.offset) = ((self.target + moved).clamp(0.0, self.limit()), (self.offset + moved).max(0.0));
            }
        }
        redraw();
    }

    fn upgrade(&mut self, cx: &mut Context<Self>) {
        match update::state() {
            State::Ready(_) => install(cx),
            State::Found(_) if update::claim() => {
                self.news();
                updating(cx, &[update::download], true);
            }
            _ => {}
        }
    }

    fn limit(&self) -> f32 {
        self.rows().saturating_sub(ROWS) as f32 * ROW_H
    }

    // Move the list and its scroll bar on by one frame. Return how long nothing changes after that, if anything still will.
    fn step(&mut self, dt: f32) -> Option<Duration> {
        let gap = self.target - self.offset;
        self.offset = if self.reduce_motion || gap.abs() < 0.3 { self.target } else { self.offset + gap * (1.0 - (-dt / 0.055).exp()) };
        let idle = self.scrolled.map_or(LINGER + FADE, |at| at.elapsed());
        if self.offset != self.target {
            self.bar = 1.0;
            return Some(Duration::ZERO);
        }
        self.bar = 1.0 - (idle.saturating_sub(LINGER).as_secs_f32() / FADE.as_secs_f32()).min(1.0);
        (self.bar > 0.0).then(|| LINGER.saturating_sub(idle))
    }

    fn glide(&mut self, cx: &mut Context<Self>) {
        let rest = self.ticked.and_then(|last| self.step(last.elapsed().as_secs_f32().min(0.05)));
        self.ticked = rest.map(|_| Instant::now());
        if self.motion.as_ref().is_some_and(|motion| motion.started.elapsed() >= SelectionMotion::DURATION) {
            self.motion = None;
        }
        if self.motion.is_some() || rest == Some(Duration::ZERO) {
            redraw();
        } else if let Some(rest) = rest && self.lingering.is_none() {
            // Sleep until the scroll bar starts to fade. Scrolling on needs no new timer.
            self.lingering = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(rest).await;
                let _ = this.update(cx, |this, _| {
                    this.lingering = None;
                    redraw();
                });
            }));
        }
    }

    fn art(&mut self, name: &'static str, make: impl FnOnce() -> Option<Sprite>) -> Option<Sprite> {
        self.art.entry(name).or_insert_with(make).clone()
    }

    // An icon takes a few milliseconds, and new results can bring eight. Show the row without one until then.
    fn kind_icon(&mut self, file: usize, cx: &mut Context<Self>) -> Option<Sprite> {
        let kind = &self.files[file].kind;
        if let Some(icon) = self.kinds.get(kind) {
            return icon.clone();
        }
        let kind = kind.clone();
        self.kinds.insert(kind.clone(), None);
        cx.spawn(async move |this, cx| {
            let drawing = cx.background_executor().spawn(async move { (objc2::rc::autoreleasepool(|_| art::type_icon(&kind, ICON as f64)), kind) });
            let (icon, kind) = drawing.await;
            let _ = this.update(cx, |this, _| {
                this.kinds.insert(kind, icon);
                redraw();
            });
        })
        .detach();
        None
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.clip_lines.clear();
        self.asked += 1;
        files::supersede(self.asked);
        (self.wanted, self.looking) = (None, None);
        (self.update, self.arrived) = (self.known(), self.renewed());
        match self.mode {
            Mode::Search => {
                let query = (!config::preview() && config::get().files && self.query.trim().len() >= 2).then(|| files::Query::new(&self.query));
                self.good = search_index(&self.index, &self.query, query.as_ref(), &mut self.hits);
                self.answer = answer(&self.query);
                self.clips.clear();
                self.pending = query.is_some();
                if let Some(query) = query {
                    // Keep matching files visible while Spotlight catches up.
                    query.refresh(&mut self.files);
                    deduplicate(&self.index, &mut self.hits, self.good, &mut self.files);
                    self.look(query, cx);
                } else {
                    self.files.clear();
                }
            }
            Mode::Clipboard => {
                self.hits.clear();
                self.files.clear();
                (self.answer, self.pending, self.good) = (None, false, 0);
                clipboard::with(|clips| clipboard::search(clips, &self.query, &mut self.clips));
            }
        }
        self.motion = None;
        (self.sel, self.offset, self.target, self.bar, self.scrolled, self.ticked) = (self.home(), 0.0, 0.0, 0.0, None, None);
        redraw();
    }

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
            self.restart_caret(cx);
        }
        back > 1 || !self.query.is_empty()
    }

    // Ask at once after a pause. While keys keep coming, only the newest text is worth a search now and then.
    fn look(&mut self, query: files::Query, cx: &mut Context<Self>) {
        self.wanted = Some(query);
        let wait = self.looked.map_or(Duration::ZERO, |at| LOOK.saturating_sub(at.elapsed()));
        if wait.is_zero() {
            self.search_files(cx);
        } else if self.waiting.is_none() {
            self.waiting = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    this.waiting = None;
                    this.search_files(cx);
                });
            }));
        }
    }

    fn search_files(&mut self, cx: &mut Context<Self>) {
        let Some(query) = self.wanted.take() else { return };
        self.looked = Some(Instant::now());
        let (asked, query, taste) = (self.asked, std::sync::Arc::new(query), self.index.taste.clone());
        self.looking = Some(cx.spawn(async move |this, cx| {
            let threads = cx.background_executor().clone();
            let ask = |pass| files::ask(query.clone(), pass, taste.clone(), asked);
            let (first, quick) = (ask(Pass::First), ask(Pass::Quick));
            let (found, _) = first.await;
            if !this.update(cx, |this, _| this.found(asked, found, 0)).unwrap_or(false) {
                return;
            }
            let (found, more) = quick.await;
            let Ok(Some(any)) = this.update(cx, |this, _| this.found(asked, found, 1).then_some(!this.files.is_empty())) else { return };
            threads.timer(query.patience(any)).await;
            if this.update(cx, |this, _| this.asked != asked).unwrap_or(true) {
                return;
            }
            let (found, _) = ask(if more { Pass::Recent } else { Pass::Full }).await;
            let _ = this.update(cx, |this, _| this.found(asked, found, 2));
        }));
    }

    fn found(&mut self, asked: u64, found: Vec<Found>, round: u8) -> bool {
        if self.asked != asked {
            return false;
        }
        let (selected, home) = (self.sel, self.home());
        // A learned file can move from the index into the preferred Spotlight
        // results. Follow explicit selections by identity across both groups.
        let chosen = match self.row(selected).filter(|_| selected != home) {
            Some(Row::File(at)) => Some(self.files[at].path.clone()),
            Some(Row::Entry(i)) => Some(self.index.entries[i].id().to_string()),
            _ => None,
        };
        let mut found = if round == 0 { found } else { files::merge(std::mem::take(&mut self.files), found) };
        deduplicate(&self.index, &mut self.hits, self.good, &mut found);
        (self.pending, self.files) = (round < 2 && found.is_empty(), found);
        if let Some(id) = chosen {
            if let Some(at) = self.files.iter().position(|file| file.path == id) {
                self.sel = self.above() + self.good + at;
            } else if let Some(at) = self.hits.iter().position(|hit| self.index.entries[hit.entry as usize].id() == id) {
                self.sel = self.above() + at + if at >= self.good { self.files.len() } else { 0 };
            }
        }
        self.sel = self.sel.min(self.rows().saturating_sub(1));
        if home == 0 && self.sel == 0 {
            self.sel = self.home();
        }
        if self.sel != selected {
            self.motion = None;
            self.follow();
        }
        redraw();
        true
    }

    fn enter(&mut self, mode: Mode, cx: &mut Context<Self>) {
        (self.mode, self.cursor, self.anchor, self.marked, self.shift) = (mode, 0, 0, None, 0.0);
        self.paste_target = if mode == Mode::Clipboard && access::look_for_keys() {
            native::front_pid().filter(|pid| *pid != std::process::id() as i32)
        } else {
            None
        };
        self.query.clear();
        self.restart_caret(cx);
        self.dates = None;
        self.stamps.clear();
        self.refresh(cx);
    }

    fn replacement(&self, range: Option<Range<usize>>) -> Range<usize> {
        range.map(|range| byte_range(&self.query, range)).or_else(|| self.marked.clone()).unwrap_or_else(|| self.selection())
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    // Give each edit a full visible interval and leave no timer running while
    // hidden or selecting. One timer serves all edits, however fast they come.
    fn restart_caret(&mut self, cx: &mut Context<Self>) {
        (self.caret_visible, self.edited) = (true, Instant::now());
        if self.reduce_motion || !self.selection().is_empty() || self.marked.is_some() || !visible() {
            self.blink = None;
        } else if self.blink.is_none() {
            self.blink = Some(cx.spawn(async move |this, cx| {
                let mut wait = BLINK;
                loop {
                    cx.background_executor().timer(wait).await;
                    let next = this.update(cx, |this, _| {
                        let rest = BLINK.saturating_sub(this.edited.elapsed());
                        if !rest.is_zero() {
                            return rest;
                        }
                        this.caret_visible = !this.caret_visible;
                        redraw();
                        BLINK
                    });
                    let Ok(next) = next else { break };
                    wait = next;
                }
            }));
        }
    }

    fn point(&mut self, to: usize, select: bool, cx: &mut Context<Self>) {
        self.cursor = to;
        if !select {
            self.anchor = to;
        }
        self.restart_caret(cx);
        redraw();
    }

    fn room(&self, range: &Range<usize>) -> usize {
        LONGEST.saturating_sub(self.query.len() - range.len())
    }

    fn put(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        let text = typed(text, self.room(&range));
        self.query.replace_range(range.clone(), &text);
        (self.cursor, self.anchor, self.marked) = (range.start + text.len(), range.start + text.len(), None);
        self.restart_caret(cx);
        self.refresh(cx);
    }

    fn before(&self, at: usize) -> usize {
        self.query.grapheme_indices(true).rev().find_map(|(start, _)| (start < at).then_some(start)).unwrap_or(0)
    }

    fn after(&self, at: usize) -> usize {
        self.query.grapheme_indices(true).find_map(|(start, _)| (start > at).then_some(start)).unwrap_or(self.query.len())
    }

    fn word_before(&self, at: usize) -> usize {
        let head = self.query[..at].trim_end_matches(|c: char| !c.is_alphanumeric());
        head.char_indices().rev().find(|(_, c)| !c.is_alphanumeric()).map_or(0, |(start, c)| start + c.len_utf8())
    }

    fn word_after(&self, at: usize) -> usize {
        let tail = &self.query[at..];
        let word = tail.trim_start_matches(|c: char| !c.is_alphanumeric());
        self.query.len() - word.len() + word.find(|c: char| !c.is_alphanumeric()).unwrap_or(word.len())
    }

    fn select(&mut self, row: usize) {
        if row != self.sel {
            self.motion = (!self.reduce_motion).then(|| SelectionMotion::start(self.motion.as_ref(), self.sel, row, Instant::now()));
            self.sel = row;
        }
    }

    fn move_selection(&mut self, by: isize) {
        self.select(self.sel.saturating_add_signed(by).min(self.rows().saturating_sub(1)));
        self.follow();
        redraw();
    }

    fn follow(&mut self) {
        let (top, before) = (self.sel as f32 * ROW_H, self.target);
        self.target = self.target.clamp(top + ROW_H - LIST_H, top).clamp(0.0, self.limit());
        if self.target != before {
            self.scroll(before);
        }
    }

    // A list at rest draws no frames. Count time from now, or it would jump as if it had missed them.
    fn scroll(&mut self, before: f32) {
        self.scrolled = Some(Instant::now());
        if self.ticked.is_none() || self.offset == before {
            self.ticked = self.scrolled;
        }
    }

    fn prepare(&mut self, cx: &mut Context<Self>) {
        self.reduce_motion = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        let solid = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency();
        if self.solid != solid {
            self.solid = solid;
            redraw();
        }
        if self.mode == Mode::Search && self.reindex.is_none() {
            self.check_index(cx);
        }
        if self.finding.is_none() {
            self.find_files(cx);
        }
        if self.update != self.known() || self.arrived != self.renewed() {
            self.refresh(cx);
        }
        (self.hover, self.dragging, self.moving, self.held) = (None, false, None, None);
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.files.clear();
        self.shortcuts.clear();
        self.recalled = 0;
        self.enter(Mode::Search, cx);
    }

    fn activate(&mut self, cx: &mut Context<Self>) {
        // A pending snapshot predates any usage learned by this activation.
        self.reindex = None;
        let real = !config::preview() && !native::UNSEEN.load(Ordering::Relaxed);
        let open = |address: String, cx: &App| later(cx, move || {
            hide();
            if real {
                native::open(address);
            }
        });
        match self.row(self.sel) {
            Some(Row::Update) if real => return self.upgrade(cx),
            Some(Row::Updated) if real => update::open_notes(update::VERSION),
            Some(Row::Link(url)) => return open(url.into(), cx),
            Some(Row::Update | Row::Updated) => {}
            Some(Row::Calc(result)) if real => _ = clipboard::copy(&result),
            Some(Row::Clip(at)) if real => {
                let Some(count) = clipboard::copy_entry(at) else { return };
                if let Some(target) = self.paste_destination() {
                    // Allow focus to return. If the destination or pasteboard
                    // changed in the meantime, leave this as a copy only.
                    cx.spawn(async move |_, cx| {
                        cx.background_executor().timer(Duration::from_millis(80)).await;
                        if !visible() && access::look_for_keys() && native::front_pid() == Some(target) && clipboard::unchanged(count)
                        {
                            access::paste();
                        }
                    })
                    .detach();
                }
            }
            Some(Row::Calc(_) | Row::Clip(_)) => {}
            Some(Row::File(at)) => {
                let path = self.files[at].path.clone();
                if real && self.index.opened(&path, &self.query) {
                    self.icons.push(None);
                    self.render_icons(cx);
                }
                return open(path, cx);
            }
            Some(Row::Entry(i)) => {
                if real {
                    self.index.used(i, &self.query);
                }
                match &self.index.entries[i].kind {
                    Kind::App(path) if real => {
                        let path = path.clone();
                        return later(cx, move || {
                            hide();
                            native::open_app(&path);
                        });
                    }
                    Kind::App(_) => {}
                    Kind::File(path) => return open(path.clone(), cx),
                    Kind::Pane { id, .. } => return open(format!("x-apple.systempreferences:{id}"), cx),
                    Kind::Command(command) => match &command.action {
                        Action::Toggle(setting) => {
                            settings::set(*setting, !settings::state(*setting), cx);
                            return redraw();
                        }
                        Action::Theme(theme) => {
                            settings::set_theme(*theme, cx);
                            return redraw();
                        }
                        Action::Shell(argv) if real => drop(std::process::Command::new(argv[0]).args(&argv[1..]).spawn()),
                        Action::Settings => settings::open(cx),
                        Action::Quit => cx.quit(),
                        Action::Clipboard => return self.enter(Mode::Clipboard, cx),
                        Action::Center => return center(cx),
                        Action::Update if real => {
                            update::begin();
                            self.news();
                            return updating(cx, &[update::look, update::follow], false);
                        }
                        Action::Window(at) if real => {
                            let at = *at;
                            later(cx, hide);
                            return later(cx, move || windows::act(at));
                        }
                        Action::Shell(_) | Action::Update | Action::Window(_) => {}
                    },
                }
            }
            None => {}
        }
        later(cx, hide);
    }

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

    fn reveal(&mut self, cx: &mut Context<Self>) {
        if config::preview() {
            return;
        }
        let Some(path) = self.path(self.sel).map(str::to_owned) else { return };
        later(cx, move || {
            hide();
            native::reveal(path);
        });
    }

    fn paste_destination(&self) -> Option<i32> {
        self.paste_target.filter(|_| config::get().clipboard_paste && access::allowed(access::KEYS))
    }

    fn copy_clip(&self, cx: &mut Context<Self>) {
        if let Some(Row::Clip(at)) = self.row(self.sel)
            && !native::UNSEEN.load(Ordering::Relaxed) && clipboard::copy_entry(at).is_some()
        {
            later(cx, hide);
        }
    }

    fn remove_clip(&mut self, cx: &mut Context<Self>) {
        let Some(Row::Clip(at)) = self.row(self.sel) else { return };
        clipboard::remove(at);
        self.refresh_clips(None, cx);
        settings::redraw(cx);
    }

    fn refresh_clips(&mut self, change: Option<clipboard::Change>, cx: &mut Context<Self>) {
        // The selection indexes a filtered list. Follow the same copy across
        // insertions. On removal prefer the following row, then the previous one.
        let (row, offset) = (self.sel, self.offset);
        let keep = change.and_then(|change| self.clips.get(row).map(|&at| change.position(at)));
        self.refresh(cx);
        self.sel = keep.and_then(|at| self.clips.iter().position(|&i| i == at))
            .unwrap_or_else(|| row.min(self.clips.len().saturating_sub(1)));
        self.offset = offset.min(self.limit());
        self.target = self.offset;
        self.follow();
    }

    // Leave unhandled keys to EntityInputHandler for composition and dead keys.
    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        let (page, end, selected, select) = (ROWS as isize - 1, self.query.len(), self.selection(), held.shift);
        if !self.expanded() && (matches!(key, "enter" | "down" | "tab" | "pagedown" | "pageup") || held.control && matches!(key, "n" | "p")) {
            return cx.stop_propagation();
        }
        match (held.platform, key) {
            (true, "p") if self.mode == Mode::Clipboard && !held.shift && !held.alt && !held.control => {
                if !event.is_held {
                    settings::toggle_recording(cx);
                    redraw();
                }
            }
            (true, "backspace") if self.mode == Mode::Clipboard && held.shift && !held.alt && !held.control => {
                if !event.is_held && self.marked.is_none() {
                    self.remove_clip(cx);
                }
            }
            (true, "a") => {
                self.anchor = 0;
                self.point(end, true, cx);
            }
            (true, "c") if selected.is_empty() && self.mode == Mode::Clipboard => self.copy_clip(cx),
            (true, "c" | "x") if selected.is_empty() => {}
            (true, "c" | "x") => {
                clipboard::copy(&self.query[selected.clone()]);
                if key == "x" {
                    self.put(selected, "", cx);
                }
            }
            (true, "v") if config::preview() => {}
            (true, "v") => {
                self.put(selected, &clipboard::paste().unwrap_or_default(), cx);
            }
            // Holding Return down must not open something again and again.
            (_, "enter") if event.is_held => {}
            (true, "enter") => self.reveal(cx),
            (true, ",") => self.open_settings(cx),
            (true, "w") | (false, "escape") => later(cx, hide),
            (true, "backspace") => self.put(0..selected.end, "", cx),
            (true, "left") | (false, "home") => self.point(0, select, cx),
            (true, "right") | (false, "end") => self.point(end, select, cx),
            (true, _) => return,
            (false, "down") => self.move_selection(1),
            (false, "up") if self.recall(cx) => {}
            (false, "up") => self.move_selection(-1),
            (false, "tab") => self.move_selection(if held.shift { -1 } else { 1 }),
            (false, "n" | "p") if held.control => self.move_selection(if key == "n" { 1 } else { -1 }),
            (false, "pagedown") => self.move_selection(page),
            (false, "pageup") => self.move_selection(-page),
            (false, "left") if held.alt => self.point(self.word_before(self.cursor), select, cx),
            (false, "right") if held.alt => self.point(self.word_after(self.cursor), select, cx),
            (false, "left") => self.point(if select || selected.is_empty() { self.before(self.cursor) } else { selected.start }, select, cx),
            (false, "right") => self.point(if select || selected.is_empty() { self.after(self.cursor) } else { selected.end }, select, cx),
            (false, "a" | "e") if held.control => self.point(if key == "a" { 0 } else { end }, select, cx),
            (false, "enter") => self.activate(cx),
            (false, "backspace") if end == 0 && self.mode == Mode::Clipboard => self.enter(Mode::Search, cx),
            (false, "backspace" | "delete") if !selected.is_empty() => self.put(selected, "", cx),
            (false, "backspace") => self.put(if held.alt { self.word_before(self.cursor) } else { self.before(self.cursor) }..self.cursor, "", cx),
            (false, "delete") => self.put(self.cursor..if held.alt { self.word_after(self.cursor) } else { self.after(self.cursor) }, "", cx),
            _ => return,
        }
        cx.stop_propagation();
        redraw();
    }

    fn row_at(&self, position: Point<Pixels>) -> Option<usize> {
        let y = f32::from(position.y) - LIST_Y;
        (self.expanded() && (0.0..LIST_H).contains(&y)).then(|| ((y + self.offset) / ROW_H) as usize).filter(|row| *row < self.rows())
    }

    fn place_at(&self, position: Point<Pixels>) -> usize {
        let x = position.x - self.field.left() - px(ROOM - self.shift);
        // The last painted line may predate the current query.
        let at = self.line.as_ref().map_or(0, |line| line.closest_index_for_x(x)).min(self.query.len());
        (0..=at).rev().find(|at| self.query.is_char_boundary(*at)).unwrap_or(0)
    }

    fn pointer(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(hold) = self.moving {
            if event.pressed_button == Some(MouseButton::Left) {
                return later(cx, move || drag(hold));
            }
            self.let_go(cx);
        }
        if let Some(from) = self.held.as_ref().map(|held| held.1) {
            if event.pressed_button != Some(MouseButton::Left) {
                self.held = None;
            } else {
                let moved = f32::from(event.position.x - from.x).hypot(f32::from(event.position.y - from.y));
                if moved >= LIFT && let Some(moving) = native::dragged() && let Some((path, _)) = self.held.take() {
                    let top = LIST_Y + ((f32::from(from.y) - LIST_Y + self.offset) / ROW_H).floor() * ROW_H - self.offset + (ROW_H - ICON) / 2.0;
                    let icon = NSRect::new(NSPoint::new(ICON_X as f64, top as f64), NSSize::new(ICON as f64, ICON as f64));
                    later(cx, move || carry(&path, icon, &moving));
                }
                return;
            }
        }
        if self.dragging && event.pressed_button != Some(MouseButton::Left) {
            self.dragging = false;
            redraw();
        }
        if self.dragging {
            return self.point(self.place_at(event.position), true, cx);
        }
        let row = self.row_at(event.position);
        let entered = self.hover.is_some_and(|before| before != row);
        self.hover = Some(row);
        if let Some(row) = row.filter(|row| entered && self.sel != *row) {
            self.select(row);
            redraw();
        }
    }

    fn click(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.row_at(event.position) {
            self.select(row);
            match self.path(row).map(String::from) {
                Some(path) => self.held = Some((path, event.position)),
                None => return self.activate(cx),
            }
            redraw();
        } else if f32::from(event.position.y) < INPUT_H {
            let at = self.place_at(event.position);
            match event.click_count {
                1 => self.point(at, event.modifiers.shift, cx),
                2 => (self.anchor, self.cursor) = (self.word_before(self.after(at).min(self.query.len())), self.word_after(at)),
                _ => (self.anchor, self.cursor) = (0, self.query.len()),
            }
            if event.click_count > 1 {
                self.restart_caret(cx);
            }
            let x = event.position.x - self.field.left() - px(ROOM - self.shift);
            let beside = self.line.as_ref().is_none_or(|line| x < px(-8.0) || x > line.width + px(12.0));
            self.moving = if event.click_count == 1 && beside && config::get().drag { hold() } else { None };
            self.dragging = event.click_count == 1 && self.moving.is_none();
            redraw();
        }
    }

    fn release(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.dragging) {
            redraw();
        }
        self.let_go(cx);
        if let Some((path, _)) = self.held.take()
            && let Some(row) = self.row_at(event.position).filter(|row| self.path(*row) == Some(&path))
        {
            self.select(row);
            self.activate(cx);
        }
    }

    fn let_go(&mut self, cx: &mut Context<Self>) {
        if self.moving.take().is_some() {
            redraw();
            later(cx, keep);
        }
    }

    fn wheel(&mut self, event: &ScrollWheelEvent, _: &mut Window, _: &mut Context<Self>) {
        self.motion = None;
        let before = self.target;
        match event.delta {
            // Trackpads supply their own momentum.
            ScrollDelta::Pixels(delta) => {
                self.target = (self.target - f32::from(delta.y)).clamp(0.0, self.limit());
                self.offset = self.target;
            }
            ScrollDelta::Lines(delta) => self.target = (self.target - delta.y * ROW_H).clamp(0.0, self.limit()),
        }
        let (first, end) = ((self.target / ROW_H).ceil() as usize, ((self.target + LIST_H) / ROW_H) as usize);
        self.sel = self.sel.clamp(first, end.saturating_sub(1).max(first)).min(self.rows().saturating_sub(1));
        self.scroll(before);
        redraw();
    }

    fn input(&self, colors: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entity = cx.entity();
        let (primary, quiet, accent) = (colors.primary, colors.quiet, self.accent);
        let paint = move |bounds: Bounds<Pixels>, _: (), window: &mut Window, cx: &mut App| {
            let this = entity.read(cx);
            let caret_visible = this.caret_visible;
            let (focus, selected, cursor, marked, empty) = (this.focus.clone(), this.selection(), this.cursor, this.marked.clone(), this.query.is_empty());
            let run = |len: usize, color: Hsla, underline: Option<UnderlineStyle>| TextRun { len, font: window.text_style().font(), color, background_color: None, underline, strikethrough: None };
            let line = if empty {
                let hint: SharedString = match this.mode {
                    Mode::Clipboard if config::get().clipboard_paused && !this.clips.is_empty() => {
                        format!("{} · {}", t("launcher.clipboard.placeholder"), t("state.paused")).into()
                    }
                    Mode::Clipboard => t("launcher.clipboard.placeholder").into(),
                    Mode::Search => t("launcher.search.placeholder").into(),
                };
                window.text_system().shape_line(hint.clone(), px(TEXT_SIZE), &[run(hint.len(), quiet, None)], None)
            } else {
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
            // Keep the drag cursor even when the pointer leaves the text bounds.
            if this.moving.is_some() {
                window.set_window_cursor_style(gpui::CursorStyle::ClosedHand);
            } else if this.dragging {
                window.set_window_cursor_style(gpui::CursorStyle::IBeam);
            }
            window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                if !selected.is_empty() {
                    let chosen = Bounds::new(point(left + px(x(selected.start)), top), size(px(x(selected.end) - x(selected.start)), px(CARET_H)));
                    window.paint_quad(fill(chosen, accent.opacity(0.35)));
                }
                let origin = if empty { left + px(3.0) } else { left };
                let _ = line.paint(point(origin, bounds.top()), bounds.size.height, window, cx);
                if selected.is_empty() && caret_visible {
                    window.paint_quad(fill(caret, accent));
                }
            });
            entity.update(cx, |this, _| (this.caret, this.field, this.shift, this.line) = (caret, bounds, shift, (!empty).then_some(line)));
        };
        div().absolute().top_0().left(px(TEXT_X - ROOM)).right(px(TOOLS_W)).h(px(INPUT_H))
            .cursor(gpui::CursorStyle::IBeam)
            .child(canvas(|_, _, _| (), paint).size_full())
    }

    fn open_settings(&self, cx: &mut Context<Self>) {
        later(cx, hide);
        if self.mode == Mode::Clipboard {
            settings::open_clipboard(cx);
        } else {
            settings::open(cx);
        }
    }

    fn tools(&mut self, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let (dark, hover) = (self.dark, colors.faint);
        let sliders = self.art("sliders", || art::glyph("slider.horizontal.3", 15.0, 20.0, dark, 0.72));
        let settings = div().id("settings").cursor_pointer().h(px(30.0)).px(px(6.0)).flex().items_center().gap(px(5.0)).rounded(px(8.0))
            .hover(move |style| style.bg(hover))
            .children(sliders.map(|icon| img(icon).size(px(20.0))))
            .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx)));
        let mut tools = div().absolute().top(px((INPUT_H - 30.0) / 2.0)).right(px(14.0)).flex().items_center().gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        if !self.query.is_empty() {
            let clear = self.art("clear", || art::glyph("xmark.circle.fill", 15.0, 20.0, dark, 0.56));
            let button = div().id("clear").cursor_pointer().size(px(30.0)).flex().items_center().justify_center().rounded_full()
                .hover(move |style| style.bg(hover))
                .children(clear.map(|icon| img(icon).size(px(20.0))))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.put(0..this.query.len(), "", cx);
                }));
            tools = tools.child(button);
        }
        tools.child(settings)
    }

    fn search_symbol(&mut self) -> Div {
        let (key, symbol) = if self.mode == Mode::Clipboard { ("clipboard", "doc.on.clipboard") } else { ("magnifier", "magnifyingglass") };
        let dark = self.dark;
        let icon = self.art(key, || art::glyph(symbol, 18.0, 26.0, dark, 0.62));
        div().absolute().top(px((INPUT_H - 26.0) / 2.0)).left(px(ICON_X + (ICON - 26.0) / 2.0)).size(px(26.0))
            .children(icon.map(|icon| img(icon).size(px(26.0))))
    }

    fn highlight(&self, offset: f32, colors: &Palette) -> Div {
        let (shift, inset) = self.motion.as_ref().map_or((0.0, 0.0), |motion| motion.sample(Instant::now()));
        div()
            .absolute()
            .top(px(self.sel as f32 * ROW_H - offset + shift + inset))
            .left(px(PAD + inset))
            .w(px(W - 2.0 * (PAD + inset)))
            .h(px(ROW_H - 2.0 * inset))
            .rounded(px(7.0))
            .bg(colors.selection)
    }

    fn result(&mut self, row: usize, y: f32, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let (selected, dark) = (row == self.sel, self.dark);
        let result = self.row(row);
        let mut swatch = None;
        let (title, detail, icon): (SharedString, SharedString, Option<Sprite>) = match result {
            Some(Row::Entry(i)) => {
                let entry = &self.index.entries[i];
                if let (Kind::Command(command), None) = (&entry.kind, &self.icons[i]) {
                    self.icons[i] = IconSource::Command(command).render();
                }
                let detail: SharedString = match &entry.kind {
                    Kind::App(_) => t("launcher.result.application").into(),
                    Kind::File(path) => brief(&files::folder(path)).into(),
                    Kind::Pane { .. } => self.index.system.clone().into(),
                    Kind::Command(command) => match command.action {
                        Action::Toggle(setting) => if settings::state(setting) { t("state.on") } else { t("state.off") }.into(),
                        Action::Theme(theme) => if config::get().theme == theme { "✓" } else { "" }.into(),
                        Action::Window(at) => {
                            let shortcut = || Some(hotkey::chosen(hotkey::WINDOWS + at)).filter(|chosen| !chosen.is_empty()).map_or(t("launcher.result.command").into(), |chosen| hotkey::label(&chosen).into());
                            self.shortcuts.entry(at).or_insert_with(shortcut).clone()
                        }
                        Action::Settings => "⌘ ,".into(),
                        Action::Update => update_status(&self.update).into(),
                        _ => t("launcher.result.command").into(),
                    },
                };
                (entry.name.clone().into(), detail, self.icons[i].clone())
            }
            Some(Row::File(at)) => {
                let icon = self.kind_icon(at, cx);
                let file = &self.files[at];
                (file.name.clone().into(), brief(&file.folder).into(), icon)
            }
            Some(Row::Clip(at)) => {
                let Some((line, time, kind)) = clipboard::with(|clips| {
                    let clip = clips.get(at)?;
                    let line = self.clip_lines.entry(at).or_insert_with(|| clip.line(&self.query).into());
                    Some((line.clone(), clip.time, clip.kind))
                }) else { return div() };
                let dates = self.dates.get_or_insert_with(clipboard::DateFormat::new);
                let stamp = self.stamps.entry(time).or_insert_with(|| dates.stamp(time).into()).clone();
                let symbol = match kind {
                    clipboard::Kind::Link => Some("link"),
                    clipboard::Kind::Text => Some("text.alignleft"),
                    clipboard::Kind::Color(color) => {
                        swatch = Some(div().size(px(19.0)).rounded(px(5.0)).bg(rgb(color)).border_1().border_color(colors.primary.opacity(0.2)));
                        None
                    }
                };
                (line, stamp, symbol.and_then(|symbol| self.art(symbol, || art::glyph(symbol, 14.0, ICON as f64, dark, 0.8))))
            }
            Some(Row::Update) => {
                let detail: SharedString = match &self.update {
                    State::Downloading(_) => update_status(&self.update).into(),
                    State::Found(_) if update::held() => t("updates.status.download_failed").into(),
                    state => format!("Vela {}", state.offered().unwrap_or_default()).into(),
                };
                (t("updates.status.available").into(), detail, self.art("update", || art::tile("arrow.down.circle.fill", 0x0a84ff, ICON as f64)))
            }
            Some(Row::Updated) => (t("updates.status.updated").into(), update::LABEL.into(), self.art("updated", || art::tile("checkmark.circle.fill", 0x34c759, ICON as f64))),
            Some(Row::Calc(result)) => (format!("= {result}").into(), t("launcher.result.calculator").into(), self.art("equals", || art::tile("equal", 0xff9500, ICON as f64))),
            Some(Row::Link(url)) => (url, t("action.open_in_browser").into(), self.art("globe", || art::tile("globe", 0x0a84ff, ICON as f64))),
            None => return div(),
        };
        let icon = div().ml(px(ICON_X - PAD)).size(px(ICON)).flex_none().flex().items_center().justify_center()
            .when(self.mode == Mode::Clipboard, |icon| icon.rounded(px(9.0)).bg(colors.faint))
            .children(swatch)
            .children(icon.map(|icon| img(icon).size(px(ICON))));
        let item = div()
            .absolute()
            .top(px(y))
            .left(px(PAD))
            .w(px(W - 2.0 * PAD))
            .h(px(ROW_H))
            .flex()
            .items_center()
            .child(icon);
        let label = div().ml(px(TEXT_X - ICON_X - ICON)).min_w_0().flex_1();
        let detail = div().mr(px(14.0)).truncate().text_size(px(12.0)).text_color(if selected { colors.secondary } else { colors.quiet }).child(detail);
        let style = gpui::HighlightStyle { font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
        let title = if self.mode == Mode::Clipboard {
            let matched = clipboard_matches(&title, &self.query).into_iter().map(|range| (range, style));
            gpui::StyledText::new(title).with_highlights(matched)
        } else {
            let matched = title_match(&title, &self.query).map(|range| (range, style));
            gpui::StyledText::new(title).with_highlights(matched)
        };
        item.child(label.text_ellipsis().line_clamp(1).text_size(px(15.0)).font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL }).child(title))
            .child(detail.ml(px(12.0)).flex_none().max_w(px(330.0)))
    }

    fn footer(&mut self, colors: &Palette, cx: &mut Context<Self>) -> Div {
        let (action, finder) = match self.row(self.sel) {
            Some(Row::Clip(_)) if self.paste_destination().is_some() => (t("action.paste"), false),
            Some(Row::Calc(_) | Row::Clip(_)) => (t("action.copy"), false),
            Some(Row::Link(_)) => (t("action.open"), false),
            Some(Row::File(_)) => (t("action.open"), true),
            Some(Row::Entry(i)) => match self.index.entries[i].kind {
                Kind::App(_) | Kind::File(_) => (t("action.open"), true),
                Kind::Pane { .. } => (t("action.open"), false),
                Kind::Command(_) => (t("action.run"), false),
            },
            Some(Row::Update) => (if matches!(self.update, State::Ready(_)) { t("updates.action.install") } else if matches!(self.update, State::Found(_)) { t("updates.action.download") } else { "" }, false),
            Some(Row::Updated) => (t("updates.action.whats_new"), false),
            None => ("", false),
        };
        let hover = colors.faint;
        let button = |id: &'static str| div().id(id).cursor_pointer().px(px(8.0)).h(px(26.0)).flex().items_center().gap(px(6.0)).rounded(px(5.0)).hover(move |style| style.bg(hover));
        let mut bar = div()
            .absolute()
            .bottom(px(1.0))
            .left(px(1.0))
            .right(px(1.0))
            .h(px(FOOTER_H))
            .flex()
            .items_center()
            .rounded_b(px(RADIUS - 1.0))
            .px(px(12.0))
            .border_t_1()
            .border_color(colors.line)
            .text_size(px(12.0))
            .text_color(colors.secondary);
        if self.mode == Mode::Clipboard {
            if clipboard::disk_error() || config::save_failed() {
                let warning = if clipboard::disk_error() { settings::history_warning() } else { settings::settings_warning() };
                return bar.child(button("clipboard warning").min_w_0().text_color(colors.warning).child(div().truncate().child(warning))
                    .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))));
            }
            let paused = config::get().clipboard_paused;
            let symbol = if paused { "play.circle" } else { "pause.circle" };
            let dark = self.dark;
            let icon = self.art(symbol, || art::glyph(symbol, 14.0, 18.0, dark, 0.8));
            let pause = button("pause clips")
                .children(icon.map(|icon| img(icon).size(px(18.0))))
                .child(settings::recording_action(paused))
                .child(keycap("⌘ P", colors))
                .on_click(cx.listener(|_, _, _, cx| {
                    settings::toggle_recording(cx);
                    redraw();
                }));
            bar = bar.child(pause).child(div().flex_1());
            if !self.clips.is_empty() {
                bar = bar.child(button("remove clip").child(t("action.remove")).child(keycap("⇧ ⌘ ⌫", colors))
                    .on_click(cx.listener(|this, _, _, cx| this.remove_clip(cx))));
                if self.paste_destination().is_some() && self.selection().is_empty() {
                    bar = bar.child(button("copy clip").child(t("action.copy")).child(keycap("⌘ C", colors))
                        .on_click(cx.listener(|this, _, _, cx| this.copy_clip(cx))));
                }
                bar = bar.child(div().mx(px(5.0)).h(px(14.0)).w(px(1.0)).bg(colors.line));
            }
        } else {
            bar = bar.child(div().ml(px(8.0)).text_color(colors.quiet).child(config::name())).child(div().flex_1());
        }
        if finder {
            bar = bar.child(button("finder").child(t("action.show_in_finder")).child(keycap("⌘ ↵", colors)).on_click(cx.listener(|this, _, _, cx| this.reveal(cx))))
                .child(div().mx(px(5.0)).h(px(14.0)).w(px(1.0)).bg(colors.line));
        }
        if !action.is_empty() {
            bar = bar.child(button("activate").text_color(colors.primary).font_weight(FontWeight::MEDIUM).child(action)
                .child(keycap("↵", colors))
                .on_click(cx.listener(|this, _, _, cx| this.activate(cx))));
        }
        bar
    }
}

// Highlight literal matches only. Lowercasing the entire title can change byte
// offsets (e.g. İ), so compare graphemes and return offsets in the original.
fn title_match(title: &str, query: &str) -> Option<Range<usize>> {
    let query = query.trim();
    if query.is_empty() || query.len() > 128 {
        return None;
    }
    if title.is_ascii() && query.is_ascii() {
        let start = title.as_bytes().windows(query.len()).position(|s| s.eq_ignore_ascii_case(query.as_bytes()))?;
        return Some(start..start + query.len());
    }
    let lower: String = query.chars().flat_map(char::to_lowercase).collect();
    let count = query.graphemes(true).count();
    let mut ends = title.grapheme_indices(true).map(|(i, _)| i).chain([title.len()]).skip(count);
    for ((start, _), end) in title.grapheme_indices(true).zip(&mut ends) {
        if title[start..end].chars().flat_map(char::to_lowercase).eq(lower.chars()) {
            return Some(start..end);
        }
    }
    None
}

// Clipboard words can match in any order. GPUI requires disjoint runs in
// display order, including for overlapping terms such as "note notebook".
fn clipboard_matches(title: &str, query: &str) -> Vec<Range<usize>> {
    let mut ranges: Vec<_> = query.split_whitespace().take(8).filter_map(|word| title_match(title, word)).collect();
    ranges.sort_unstable_by_key(|range| range.start);
    ranges.dedup_by(|next, current| {
        if next.start > current.end {
            return false;
        }
        current.end = current.end.max(next.end);
        true
    });
    ranges
}

fn keycap(keys: &'static str, colors: &Palette) -> Div {
    div().h(px(18.0)).min_w(px(21.0)).px(px(4.0)).flex().flex_none().items_center().justify_center()
        .rounded(px(4.0)).bg(colors.faint).text_size(px(12.0)).text_color(colors.secondary).child(keys)
}

fn byte_range(text: &str, range: Range<usize>) -> Range<usize> {
    byte(text, range.start)..byte(text, range.end)
}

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

impl EntityInputHandler for Launcher {
    fn text_for_range(&mut self, range: Range<usize>, adjusted: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let range = byte_range(&self.query, range);
        *adjusted = Some(utf16(&self.query, &range));
        Some(self.query[range].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: utf16(&self.query, &self.selection()), reversed: self.cursor < self.anchor })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|marked| utf16(&self.query, marked))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        self.restart_caret(cx);
        redraw();
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.replacement(range);
        self.put(range, text, cx);
    }

    fn replace_and_mark_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.replacement(range);
        let (text, start) = (typed(text, self.room(&range)), range.start);
        self.query.replace_range(range, &text);
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        let selected = selected.map_or(text.len()..text.len(), |selected| byte_range(&text, selected));
        (self.anchor, self.cursor) = (start + selected.start, start + selected.end);
        self.restart_caret(cx);
        self.refresh(cx);
    }

    fn bounds_for_range(&mut self, _: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        Some(self.caret)
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(utf16(&self.query, &(0..self.place_at(point))).end)
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        FRAMES.fetch_add(1, Ordering::Relaxed);
        self.glide(cx);
        for image in self.stale.drain(..) {
            let _ = window.drop_image(image);
        }
        let dark = self.dark;
        let colors = launcher_palette(dark, self.solid);
        let root = div()
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(colors.glass)
            .rounded(px(RADIUS))
            .border_1()
            .border_color(white().opacity(if dark { 0.22 } else { 0.72 }))
            .text_color(colors.primary)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_move(cx.listener(Self::pointer))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::click))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .on_scroll_wheel(cx.listener(Self::wheel))
            .child(self.search_symbol())
            .child(self.input(&colors, cx))
            .child(self.tools(&colors, cx));
        if !self.expanded() {
            return root;
        }
        let offset = (self.offset * 2.0).round() / 2.0;
        let mut list = div().absolute().top(px(LIST_Y)).left_0().w_full().h(px(LIST_H)).overflow_hidden();
        if self.sel < self.rows() {
            list = list.child(self.highlight(offset, &colors));
        }
        for row in (offset / ROW_H) as usize..self.rows() {
            let y = row as f32 * ROW_H - offset;
            if y >= LIST_H {
                break;
            }
            list = list.child(self.result(row, y, &colors, cx));
        }
        if self.rows() == self.notices() && !self.pending {
            let (symbol, message) = if self.mode == Mode::Clipboard && self.query.is_empty() {
                if config::get().clipboard_paused {
                    ("pause.circle", t("launcher.clipboard.paused"))
                } else {
                    ("doc.on.clipboard", t("launcher.clipboard.empty"))
                }
            } else {
                ("magnifyingglass", t("launcher.no_results"))
            };
            let nothing = self.art(message, || art::glyph(symbol, 26.0, 48.0, dark, 0.46));
            let center = (LIST_H + self.notices() as f32 * ROW_H) / 2.0;
            list = list
                .child(div().absolute().top(px(center - 38.0)).left(px((W - 48.0) / 2.0)).size(px(48.0)).children(nothing.map(|nothing| img(nothing).size(px(48.0)))))
                .child(div().absolute().top(px(center + 10.0)).w_full().h(px(24.0)).flex().items_center().justify_center().text_size(px(15.0)).font_weight(FontWeight::MEDIUM).text_color(colors.secondary).child(message));
        }
        if self.bar > 0.0 && self.rows() > ROWS {
            let length = (LIST_H * ROWS as f32 / self.rows() as f32).max(24.0);
            let start = (LIST_H - length) * offset / self.limit();
            list = list.child(div().absolute().top(px(start)).left(px(W - 6.0)).w(px(3.0)).h(px(length)).rounded(px(1.5)).bg(colors.primary.opacity(0.3 * self.bar)));
        }
        // Keep the entire results area and its footer opaque even when blur is unavailable.
        let body = div().absolute().top(px(INPUT_H)).bottom_0().left_0().right_0().rounded_b(px(RADIUS - 1.0)).bg(colors.window);
        let divider = div().absolute().top(px(INPUT_H)).left(px(1.0)).right(px(1.0)).h(px(1.0)).bg(colors.line);
        root.child(body).child(divider).child(list).child(self.footer(&colors, cx))
    }
}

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

// Call from outside GPUI to avoid re-entry.
fn update<R>(f: impl FnOnce(&mut Launcher, &mut Window, &mut Context<Launcher>) -> R) -> Option<R> {
    with_stage(|stage| stage.cx.update(|cx| stage.launcher.update(cx, f).ok()).ok().flatten()).flatten()
}

/// Whether GPUI is in the middle of something and can't draw.
pub fn busy() -> bool {
    with_stage(|stage| stage.launcher.update(&mut stage.cx.clone(), |_, _, _| ()).is_err()) == Some(true)
}

pub fn with_app(f: impl FnOnce(&mut App)) {
    with_stage(|stage| stage.cx.update(f).ok());
}

pub fn init(cx: &mut App, index: std::thread::JoinHandle<Index>) -> Option<WindowHandle<Launcher>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.0), px(0.0)), size(px(W), px(H))))),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let index = index.join().unwrap_or_else(|_| Index::load());
    cx.open_window(options, |window, cx| cx.new(|cx| Launcher::new(index, window, cx))).ok()
}

pub fn adopt(cx: &mut AsyncApp, launcher: WindowHandle<Launcher>) -> Option<()> {
    let view = launcher.update(cx, |_, window, _| native::view(window)).ok()??;
    let window = view.window()?;
    window.setStyleMask(NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel);
    window.setLevel(NSPopUpMenuWindowLevel);
    window.setAnimationBehavior(NSWindowAnimationBehavior::None);
    window.setAcceptsMouseMovedEvents(true);
    window.makeFirstResponder(Some(&view));
    window.unregisterDraggedTypes();
    let native = native::adopt(view, RADIUS as f64, flush)?;
    STAGE.with(|stage| stage.set(Stage { cx: cx.clone(), launcher, native }).ok())
}

pub fn reload(cx: &mut App) {
    later(cx, || _ = update(|this, _, cx| this.check_index(cx)));
}

pub fn reconfigure(setting: Setting, cx: &mut App) {
    later(cx, move || {
        update(|this, _, cx| this.reconfigure(setting, cx));
        if matches!(setting, Setting::History | Setting::RememberQueries) {
            with_app(settings::redraw);
        }
    });
}

/// Something in the panel changed. It gets a frame even while hidden, which keeps showing it cheap.
/// Don't notify GPUI instead: it would lay out the panel again for every key that comes before that frame.
pub fn redraw() {
    with_stage(|stage| stage.native.frames.ask());
}

pub fn warm() {
    flush();
    update(|this, _, cx| this.put(0..0, "a", cx));
    flush();
    // Escape primes input methods without changing the query.
    press("\u{1b}", 53, NSEventModifierFlags::empty());
    update(|this, _, cx| this.reset(cx));
    flush();
}

pub fn visible() -> bool {
    with_stage(|stage| stage.native.window.isVisible()).unwrap_or(false)
}

fn update_status(state: &State) -> &'static str {
    match state {
        State::Idle => t("launcher.result.command"),
        State::Checking => t("updates.status.checking"),
        State::Current => t("updates.status.current"),
        State::Failed => t("updates.status.check_failed"),
        State::Downloading(_) => t("updates.status.downloading"),
        State::Found(_) | State::Ready(_) => t("updates.status.available"),
    }
}

pub fn updating(cx: &mut App, steps: &'static [fn()], then: bool) {
    if config::preview() {
        return;
    }
    cx.spawn(async move |cx| {
        for step in steps {
            cx.background_executor().spawn(async move { step() }).await;
        }
        if then {
            let _ = cx.update(install);
        }
    })
    .detach();
}

pub fn update_changed(cx: &mut AsyncApp) {
    update(|this, _, _| this.news());
    let _ = cx.update(settings::redraw);
}

pub fn install(cx: &mut App) {
    if config::preview() {
        return;
    }
    if matches!(update::state(), State::Ready(_)) && update::install() {
        return cx.quit();
    }
    update::open_page();
    later(cx, hide);
}

pub fn toggle() {
    // orderOut can lag behind resignation. A shortcut in that gap means reopen.
    if with_stage(|stage| stage.native.window.isVisible() && stage.native.window.isKeyWindow()) == Some(true) {
        hide();
    } else {
        show();
    }
}

pub fn toggle_clipboard() {
    let showing = update(|this, _, _| this.mode == Mode::Clipboard).unwrap_or(false);
    match (visible(), showing) {
        (true, true) => hide(),
        (true, false) => show_clipboard(),
        (false, _) => {
            // Don't wait for the timer to notice the latest copy.
            with_stage(|stage| crate::take_copy(&stage.cx));
            show_clipboard();
            show();
        }
    }
}

pub fn show_clipboard() {
    update(|this, _, cx| this.enter(Mode::Clipboard, cx));
}

pub fn clipboard_changed(change: Option<clipboard::Change>) {
    update(|this, _, cx| {
        if this.mode == Mode::Clipboard {
            this.refresh_clips(change, cx);
        }
    });
}

pub fn show() {
    present();
    focus();
    update(|this, _, cx| this.restart_caret(cx));
}

// Present before focus, which takes several window server round trips.
pub fn present() {
    update(|this, _, cx| this.prepare(cx));
    if with_stage(|stage| stage.native.frames.stale()) == Some(true) {
        flush();
    }
    place();
    with_stage(|stage| {
        stage.native.window.orderFrontRegardless();
        // SAFETY: a class method without arguments.
        let _: () = unsafe { msg_send![class!(CATransaction), flush] };
    });
}

fn screen_at(point: NSPoint) -> Option<Retained<NSScreen>> {
    let mtm = objc2::MainThreadMarker::new()?;
    let inside = |screen: &Retained<NSScreen>| {
        let f = screen.frame();
        point.x >= f.origin.x && point.x < f.origin.x + f.size.width && point.y > f.origin.y && point.y <= f.origin.y + f.size.height
    };
    NSScreen::screens(mtm).to_vec().into_iter().find(inside).or_else(|| NSScreen::mainScreen(mtm))
}

fn edges(rect: NSRect) -> [f64; 4] {
    [rect.origin.x, rect.origin.y, rect.size.width, rect.size.height]
}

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

const PULL: f64 = 14.0;
const EDGE: f64 = 16.0;

// Clamp the full panel to the screen. Snap bits are 1 for horizontal and 2 for vertical.
fn snap(x: f64, top: f64, visible: [f64; 4], frame: [f64; 4], pull: f64) -> (f64, f64, u8) {
    let lock = |at: f64, places: &[f64]| places.iter().copied().filter(|place| (place - at).abs() <= pull).min_by(|a, b| (a - at).abs().total_cmp(&(b - at).abs()));
    let (left, right) = (visible[0], visible[0] + visible[2] - W as f64);
    let (low, high) = (visible[1] + H as f64, visible[1] + visible[3]);
    let across = lock(x, &[left + EDGE, frame[0] + (frame[2] - W as f64) / 2.0, right - EDGE]);
    let up = lock(top, &[high - EDGE, frame[1] + frame[3] * config::PLACE.1, visible[1] + (visible[3] + H as f64) / 2.0, low + EDGE]);
    let within = |at: f64, least: f64, most: f64| at.min(most).max(least).round();
    (within(across.unwrap_or(x), left, right), within(up.unwrap_or(top), low, high.max(low)), across.is_some() as u8 | (up.is_some() as u8) << 1)
}

fn hold() -> Option<(NSPoint, NSPoint)> {
    with_stage(|stage| {
        let frame = stage.native.window.frame();
        (NSEvent::mouseLocation(), NSPoint::new(frame.origin.x, frame.origin.y + frame.size.height))
    })
}

fn drag((from, corner): (NSPoint, NSPoint)) {
    thread_local!(static LOCKED: std::cell::Cell<u8> = const { std::cell::Cell::new(0) });
    with_stage(|stage| {
        let (pointer, window) = (NSEvent::mouseLocation(), &stage.native.window);
        let Some(screen) = screen_at(pointer) else { return };
        let (x, top, locked) = snap(corner.x + pointer.x - from.x, corner.y + pointer.y - from.y, edges(screen.visibleFrame()), edges(screen.frame()), PULL);
        if locked & !LOCKED.replace(locked) != 0 {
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

fn carry(path: &str, icon: NSRect, event: &NSEvent) {
    with_stage(|stage| {
        if let Some(image) = art::file_image(path) {
            native::carry(&stage.native, path, &image, icon, event, hide);
        }
    });
}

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

pub fn center(cx: &mut App) {
    config::update(|config| config.position = config::PLACE);
    later(cx, place);
}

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
    if shown == Some(true) && with_stage(|stage| stage.cx.update(settings::showing).ok()).flatten() == Some(false) {
        native::step_back();
    }
    // Acknowledge the update only if its row was visible.
    if shown == Some(true) && update(|this, _, _| matches!(this.first(), Some(Row::Updated))).unwrap_or(false) {
        update::seen();
    }
    update(|this, _, cx| this.reset(cx));
}

/// Draw now. Changes that can wait for the screen use redraw().
pub fn flush() {
    with_stage(|stage| {
        let expanded = stage.launcher.update(&mut stage.cx.clone(), |this, window, _| {
            window.refresh();
            this.expanded()
        });
        // Fails if GPUI is in the middle of something, such as a menu with an event loop of its own.
        let Ok(expanded) = expanded else { return stage.native.frames.retry() };
        native::resize(&stage.native, if expanded { H } else { INPUT_H } as f64);
        native::flush(&stage.native);
    });
}

pub fn key_event(characters: &str, code: u16, flags: NSEventModifierFlags, window: isize) -> Option<Retained<NSEvent>> {
    let characters = NSString::from_str(characters);
    NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown, NSPoint::ZERO, flags, 0.0, window, None, &characters, &characters, false, code,
    )
}

pub fn press(characters: &str, code: u16, flags: NSEventModifierFlags) {
    with_stage(|stage| match key_event(characters, code, flags, stage.native.window.windowNumber()) {
        Some(event) if flags.contains(NSEventModifierFlags::Command) => drop(stage.native.window.performKeyEquivalent(&event)),
        Some(event) => stage.native.window.sendEvent(&event),
        None => {}
    });
}

pub const FAR: NSPoint = NSPoint::new(-20000.0, -20000.0);

// Frames drawn since launch, for --stress.
pub static FRAMES: AtomicU64 = AtomicU64::new(0);

pub fn window() -> isize {
    with_stage(|stage| stage.native.window.windowNumber()).unwrap_or(0)
}

pub fn text() -> String {
    update(|this, _, _| this.query.clone()).unwrap_or_default()
}

pub fn clear() -> String {
    update(|this, _, cx| {
        let query = this.query.clone();
        this.put(0..query.len(), "", cx);
        query
    })
    .unwrap_or_default()
}

pub fn theme() {
    native::theme(config::get().theme);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_in_a_long_title_stays_above_spotlight_and_popular_substrings() {
        use crate::index::Entry;

        let title = format!("{} Art", "A".repeat(60));
        let mut index = Index::with(vec![Entry::new(title.clone(), &[], Kind::App("/test/Art.app".into()))]);
        index.opened("/test/Chart.pdf", "chart");
        let mut hits = vec![];
        let good = search_index(&index, "art", Some(&files::Query::new("art")), &mut hits);
        assert_eq!(good, 2);
        assert_eq!(index.entries[hits[0].entry as usize].name, title);
        let mut files = vec![Found::sample("Chart.pdf", false, 100.0), Found::sample("Art.pdf", false, 10.0)];
        deduplicate(&index, &mut hits, good, &mut files);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "Art.pdf");
    }

    #[test]
    fn exact_localized_app_aliases_stay_above_hinted_images() {
        use crate::index::Entry;

        let mut learned_file = Entry::new("Image Capture".into(), &[], Kind::File("/test/Image Capture".into()));
        learned_file.usage = 20.0;
        let index = Index::with(vec![
            Entry::new("Digitale Bilder".into(), &["Image Capture".into()], Kind::App("/test/Image Capture.app".into())),
            learned_file,
        ]);
        let mut hits = vec![];
        for text in ["Image Capture", "  IMAGE CAPTURE ", "Image Captur"] {
            assert!(files::Query::new(text).hinted(), "{text}");
            index.search(text, &mut hits);
            assert!(matches!(index.entries[hits[0].entry as usize].kind, Kind::File(_)));
            let good = index.prioritize_exact_nonfiles(text, &mut hits);
            if text == "Image Captur" {
                assert_eq!(good, 0);
            } else {
                assert_eq!(good, 1);
                assert_eq!(index.entries[hits[0].entry as usize].name, "Digitale Bilder");
            }
        }
    }

    #[test]
    fn learned_type_shortcuts_cannot_hide_a_literal_filename() {
        let mut index = Index::default();
        index.remember_queries(true);
        for _ in 0..5 {
            index.opened("/test/X", "x folder");
        }
        let mut hits = vec![];
        let query = files::Query::new("x folde");
        for learned in [false, true] {
            if learned {
                index.opened("/test/X folde.md", "x folde");
            }
            let good = search_index(&index, "x folde", Some(&query), &mut hits);
            assert_eq!(good, usize::from(learned));
            let mut files = vec![Found::sample("X", true, 500.0), Found::sample("X folde.md", false, 1.0)];
            query.refresh(&mut files);
            deduplicate(&index, &mut hits, good, &mut files);
            assert_eq!(hits.len(), good);
            assert_eq!(hits.len() + files.len(), 2);
            if learned {
                assert_eq!(index.entries[hits[0].entry as usize].name, "X folde.md");
            } else {
                assert_eq!(files[0].name, "X folde.md");
            }
            assert_eq!(files.last().unwrap().name, "X");
        }
    }

    #[test]
    fn learned_matches_appear_once_in_the_right_group() {
        let mut index = Index::default();
        index.remember_queries(true);
        for path in ["/test/PalCase", "/test/PalCase.pdf"] {
            index.opened(path, "palcase folder");
        }
        let mut hits = vec![];
        let query = files::Query::new("palcase folder");
        let good = search_index(&index, "palcase folder", Some(&query), &mut hits);
        assert_eq!(hits.len(), 2);
        let mut files = vec![Found::sample("PalCase.pdf", false, 200.0), Found::sample("PalCase", true, 0.0)];
        query.refresh(&mut files);
        deduplicate(&index, &mut hits, good, &mut files);
        assert_eq!(hits.len(), 1);
        assert_eq!(index.entries[hits[0].entry as usize].name, "PalCase.pdf");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "PalCase");
    }

    #[test]
    fn highlight_reverses_from_its_current_position() {
        let start = Instant::now();
        let down = SelectionMotion::start(None, 1, 2, start);
        assert_eq!(down.sample(start), (-ROW_H, 0.0));
        let now = start + SelectionMotion::DURATION / 2;
        let (shift, _) = down.sample(now);
        assert!(shift > -ROW_H && shift < 0.0);
        let up = SelectionMotion::start(Some(&down), 2, 1, now);
        assert_eq!(up.sample(now).0, ROW_H + shift);
        assert_eq!(up.sample(now + SelectionMotion::DURATION), (0.0, 0.0));
    }

    #[test]
    fn highlight_expands_at_the_destination_on_long_jumps() {
        let start = Instant::now();
        let jump = SelectionMotion::start(None, 7, 0, start);
        let (shift, inset) = jump.sample(start);
        assert_eq!(shift, 0.0);
        assert!(inset > 0.0 && inset < ROW_H / 2.0);
        assert_eq!(jump.sample(start + SelectionMotion::DURATION), (0.0, 0.0));
    }

    #[test]
    fn reduced_transparency_keeps_the_window_opaque() {
        for dark in [false, true] {
            let normal = launcher_palette(dark, false);
            let reduced = launcher_palette(dark, true);
            assert_eq!(normal.window.a, 1.0);
            assert!((0.94..1.0).contains(&normal.glass.a));
            assert_eq!(reduced.glass.a, 1.0);
            assert_eq!(reduced.glass, normal.window);
            assert_eq!(reduced.selection, normal.selection);
        }
    }

    #[test]
    fn matching_titles() {
        assert_eq!(title_match("System Settings", " SET "), Some(7..10));
        assert_eq!(title_match("İ • Bücher", "BÜ"), Some(7..10));
        assert_eq!(title_match("✈️ Travel", "✈"), None);
        assert_eq!(title_match("Music", ""), None);
        assert_eq!(clipboard_matches("Design notebook", "book sign note notebook"), [2..6, 7..15]);
        assert_eq!(clipboard_matches("İ • Bücher", "BÜ İ bü"), [0..2, 7..10]);
        assert!(clipboard_matches("✈️ Travel", "✈").is_empty());
    }

    #[test]
    fn direct_links() {
        for (query, expected) in [
            (" youtube.com ", "https://youtube.com/"),
            ("www.youtube.com/watch?v=AbC&t=42#clip", "https://www.youtube.com/watch?v=AbC&t=42#clip"),
            ("HTTP://Example.org:8080/Path", "http://example.org:8080/Path"),
            ("https://example.com/report.pdf", "https://example.com/report.pdf"),
            ("https://example.md", "https://example.md/"),
            ("127.0.0.1:8080", "https://127.0.0.1:8080/"),
            ("bücher.de", "https://xn--bcher-kva.de/"),
        ] {
            assert!(matches!(answer(query), Some(Row::Link(url)) if url.as_str() == expected), "{query}");
        }
    }

    #[test]
    fn keep_non_links_in_search() {
        for query in [
            "youtube", "find youtube.com", "user@example.com", "report.PDF", "main.rs", "/tmp/file.com", "1.5", "1.2.3",
            "https://", "ftp://example.com", "file:///tmp/test", "javascript:alert(1)", "https://example.com@other.com",
            "bad..com", "-bad.com", "example.com:99999", "example.com\\file",
        ] {
            assert!(web_link(query).is_none(), "{query}");
        }
        assert!(matches!(answer("1.5*2"), Some(Row::Calc(_))));
    }

    #[test]
    fn locking_in() {
        let (visible, frame, w, h) = ([0.0, 70.0, 1440.0, 805.0], [0.0, 0.0, 1440.0, 900.0], W as f64, H as f64);
        let at = |x, top| snap(x, top, visible, frame, PULL);
        assert_eq!(at(300.0, 600.0), (300.0, 600.0, 0));
        assert_eq!(at((1440.0 - w) / 2.0 + 9.0, 600.0), ((1440.0 - w) / 2.0, 600.0, 1));
        assert_eq!(at(300.0, 728.0), (300.0, 720.0, 2));
        assert_eq!(at(20.0, 868.0), (16.0, 859.0, 3));
        assert_eq!(at(1440.0 - w - 3.0, 75.0 + h), (1440.0 - w - 16.0, 70.0 + h + 16.0, 3));
        assert_eq!(at(-200.0, 2000.0), (0.0, 875.0, 0));
        assert_eq!(at(5000.0, -50.0), (1440.0 - w, 70.0 + h, 0));
        assert_eq!(snap(371.0, 715.0, visible, frame, 0.0), (371.0, 715.0, 0));
        assert_eq!(snap(100.0, 100.0, [0.0, 0.0, 600.0, 400.0], [0.0, 0.0, 600.0, 400.0], PULL).0, 0.0);
    }
}
