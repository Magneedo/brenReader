//! A small immediate-mode toolkit. The whole interface is described anew in
//! every pass: once with an event, so widgets can answer to it, and once
//! without, to be painted. Nothing runs while nothing happens. All sizes are
//! logical pixels.

pub mod draw;
pub mod field;
#[cfg(not(any(target_os = "ios", feature = "kobo")))]
mod fonts;
#[cfg(feature = "kobo")]
#[path = "folders.rs"]
mod fonts;
#[cfg(not(target_os = "ios"))]
mod glyphs;
pub mod icons;
#[cfg(feature = "kobo")]
mod keyboard;
pub mod text;
mod widgets;

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

#[cfg(target_os = "ios")]
use crate::ios as fonts;
#[cfg(target_os = "ios")]
use crate::ios as glyphs;
pub use draw::{Canvas, Picture, Rect, blend, rect};
pub use field::{Field, FieldLook, Typed};
pub use fonts::{families, find as find_font};
pub use text::{Align, CHOSEN, Fonts, Layout, MONO, Run, SANS, SERIF, Shape, Style};
pub use widgets::*;

/// Made for e-ink: black on white, and nothing moves on its way.
pub const PAPER: bool = cfg!(feature = "kobo");

const fn either(screen: u32, paper: u32) -> u32 {
    if PAPER { paper } else { screen }
}

// dwl's palette, as in brendwl, the bar, foot and mako; on paper some of the
// 16 greys it has.
pub const BACK: u32 = either(0xff222222, 0xffffffff);
pub const LINE: u32 = either(0xff444444, 0xffaaaaaa);
pub const ACCENT: u32 = either(0xff005577, 0xffcccccc);
pub const TEXT: u32 = either(0xffeeeeee, 0xff000000);
pub const DIM: u32 = either(0xffbbbbbb, 0xff444444);
pub const URGENT: u32 = either(0xffff0000, 0xff000000);
/// Laid over what the pointer is on, and over what is pressed.
pub const HOVER: u32 = either(0x12eeeeee, 0x12000000);
pub const PRESSED: u32 = either(0x1aeeeeee, 0x1a000000);
/// Around what the keyboard is at: dwl's border width.
pub const BORDER: f32 = 3.0;
/// Around and between everything else.
pub const EDGE: f32 = if PAPER { 3.0 } else { 1.0 };
/// What cards, panels and search fields are filled with.
pub const CARD: u32 = either(0xff292929, 0xffffffff);
/// Blue for thin marks, for which the accent is too dark.
pub const MARK: u32 = either(0xff1a73e8, 0xff000000);

pub type Id = u64;
pub type Point = (f32, f32);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    Char(char),
    Enter,
    Escape,
    Tab,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Backspace,
    Delete,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// A pointer is somewhere: finger number (0 for the mouse) and place.
    Move(u64, Point),
    Down(u64, Point),
    Up(u64),
    /// The right mouse button.
    Secondary,
    /// The system took the touch over.
    Cancel,
    Leave,
    /// Scrolled by this much; `true` while fingers rest on a touchpad.
    Wheel(Point, bool),
    /// Fingers left the touchpad.
    WheelEnd,
    /// Pinched on a touchpad.
    Zoom(f32),
    /// A key, and the text it types.
    Key(Key, String),
    /// Text from an input method, finished or not.
    Commit(String),
    Preedit(String),
    /// A system text field changed (iOS), or was confirmed.
    Replace(String),
    Submit,
}

/// What a region answers to.
pub const TAP: u16 = 1;
/// Dragging: always with the mouse, sideways with a finger.
pub const DRAG: u16 = 2;
/// Dragging with a finger in every direction.
pub const PAN: u16 = 4;
pub const FOCUS: u16 = 8;
/// Shows an I-beam.
pub const WRITE: u16 = 16;
const SCROLL: u16 = 32;
const SCRIM: u16 = 64;
/// Gets the wheel itself, through [`Ui::wheel`].
pub const WHEEL: u16 = 128;
/// Answers to taps, but the pointer doesn't tell.
pub const PLAIN: u16 = 256;
/// What keys act on while nothing has the focus.
pub const HERE: u16 = 512;

/// What a screen reader finds on screen.
pub struct Element {
    /// 0 for mere text.
    pub id: Id,
    pub rect: Rect,
    pub text: String,
    pub sense: u16,
}

/// Text for a screen reader.
struct Said {
    rect: Rect,
    text: String,
    /// Not a part of what lies under it.
    apart: bool,
    layer: usize,
    /// How many regions there were before it.
    hits: usize,
}

#[derive(Clone, Copy)]
struct Hit {
    id: Id,
    rect: Rect,
    sense: u16,
    layer: usize,
    scroll: Option<Id>,
}

#[derive(Clone, Copy, Default)]
pub struct Tap {
    pub id: Id,
    pub over: bool,
    pub down: bool,
    pub clicked: bool,
    /// Right-clicked or held.
    pub secondary: bool,
    /// Has the keyboard focus, and that should be seen.
    pub focused: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Drag {
    pub start: Point,
    pub at: Point,
    /// Pixels per second.
    pub speed: Point,
    pub done: bool,
    pub touch: bool,
    /// Began by holding a finger still.
    pub held: bool,
}

/// Two fingers moved apart by a factor.
#[derive(Clone, Copy, Debug)]
pub struct Pinch {
    pub factor: f32,
    /// The point between them, and how far that moved.
    pub at: Point,
    pub by: Point,
}

#[derive(Clone, Copy)]
struct Press {
    id: Option<Id>,
    sense: u16,
    start: Point,
    at: Point,
    since: f64,
    speed: Point,
    moved_at: f64,
    dragging: bool,
    held: bool,
    scrolling: Option<Id>,
}

#[derive(Clone, Copy, Default)]
struct Scroll {
    offset: f32,
    max: f32,
    view: f32,
    speed: f32,
    /// Pulled beyond its top by this much.
    pull: f32,
    /// When it last moved.
    moved: f64,
    /// On its way: from where, to where and since when.
    aim: Option<(f32, f32, f64)>,
    /// The height of its rows, when they are all the same.
    row: f32,
    /// Where a page back and a page on lead, when it knows better.
    leads: Option<(f32, f32)>,
}

impl Scroll {
    /// A page on (1) or back (-1): by the rows that were all there, or by
    /// nearly what is shown, so that a line is seen twice.
    fn turn(&mut self, step: f32) {
        let to = match self.leads {
            Some((back, on)) => match step < 0.0 {
                true => back,
                false => on,
            },
            None if self.row > 0.0 => {
                let rows = (self.view / self.row).floor().max(1.0);
                ((self.offset / self.row).round() + rows * step) * self.row
            }
            None => self.offset + self.view * 0.9 * step,
        };
        self.offset = to.clamp(0.0, self.max);
    }
}

/// Something on its way to its place.
struct Motion {
    since: f64,
    /// Where it comes from, and what it takes the place of.
    from: Point,
    old: Vec<draw::Item>,
    /// How it looks in its place.
    new: Vec<draw::Item>,
}

pub struct MenuItem {
    pub icon: char,
    pub label: String,
    pub value: usize,
}

enum Popup {
    Menu {
        id: Id,
        at: Rect,
        items: Vec<MenuItem>,
        selected: Option<usize>,
    },
    Ask {
        id: Id,
        text: String,
        action: String,
    },
}

/// What the interface asks of the system it runs on.
pub trait System: Send {
    fn copy(&mut self, text: &str);
    fn paste(&mut self) -> Option<String>;
    fn open(&mut self, url: &str);
    /// Shows the system's file picker, if there is one; the files come later.
    fn pick(&mut self) -> bool {
        false
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Cursor {
    #[default]
    Arrow,
    Hand,
    Beam,
}

/// A text field the system draws itself (iOS).
#[derive(Clone, PartialEq, Debug)]
pub struct Native {
    pub id: Id,
    pub rect: Rect,
    pub text: String,
    pub hint: String,
    pub secret: bool,
    pub address: bool,
    pub lines: bool,
}

pub struct Ui {
    pub fonts: Fonts,
    pub canvas: Canvas,
    pub system: Box<dyn System>,
    pub width: f32,
    pub height: f32,
    /// Room taken by notches and bars: top, right, bottom, left.
    pub insets: [f32; 4],
    /// Height of the on-screen keyboard.
    pub keyboard: f32,
    pub square: bool,
    device: f32,
    zoom: f32,
    /// Text fields are the system's, and nothing is shown as focused.
    pub phone: bool,
    /// Seconds since the start.
    pub now: f64,
    pub mods: Mods,
    pub pointer: Option<Point>,
    pub touch: bool,
    pub cursor: Cursor,
    /// Where text is being typed, for input methods.
    pub writing: Option<Rect>,
    pub native: Option<Native>,
    /// Texts on screen, for screen readers.
    said: Vec<Said>,
    pub listen: bool,
    pub apart: bool,
    /// What the widgets stand on.
    pub surface: u32,
    /// What the field being written to shows, and where its cursor is.
    pub typed: Option<(String, usize)>,
    /// The part of the window drawn to.
    pub clip: Rect,
    /// A row being swiped, and how far.
    pub swipe: Option<(Id, f32)>,

    pulled: Option<Id>,
    key: Option<(Key, String)>,
    commit: Option<String>,
    preedit: String,
    replace: Option<String>,
    submit: bool,
    over: Option<Id>,
    over_since: f64,
    press: Option<Press>,
    fingers: Vec<(u64, Point)>,
    pinch: Option<Pinch>,
    /// How far apart two fingers were, and the point between them.
    spread: Option<(f32, Point)>,
    clicked: Option<Id>,
    secondary: Option<Id>,
    clicks: (u32, f64, Point),
    drag: Option<(Id, Drag)>,
    wheel: Option<(Id, Point)>,
    glide: Option<(Id, f32, f64)>,

    hits: Vec<Hit>,
    before: Vec<Hit>,
    layer: usize,
    top: usize,
    highest: usize,
    focus: Vec<Option<Id>>,
    /// The focus was moved by keyboard and is shown.
    keys: bool,
    reveal: bool,
    typing: bool,
    scope: Id,
    scroll: Option<Id>,
    scrolls: HashMap<Id, Scroll>,
    heights: HashMap<Id, f32>,
    motions: HashMap<Id, Motion>,
    /// How far from its place all is that is drawn now.
    carried: Point,
    popup: Option<Popup>,
    /// A menu's answer, for the pass after it was given.
    chosen: Option<(Id, usize)>,
    answer: Option<(Id, usize)>,
    /// Gets the focus as soon as it is there.
    wanted: Option<Id>,
    #[cfg(feature = "kobo")]
    board: keyboard::Keyboard,
    /// Something that belongs here is about to be there. On paper it is worth
    /// waiting for.
    pub coming: bool,
    toast: Option<(String, f64)>,
    tip: Option<(Rect, String)>,
    again: bool,
    wake: Option<f64>,
}

const SLOP: f32 = 12.0;
const PULL: f32 = 80.0;
const HOLD: f64 = 0.5;
const TIP: f64 = 0.6;
const SLIDE: f64 = 0.18;

impl Ui {
    pub fn new(system: Box<dyn System>) -> Ui {
        Ui {
            fonts: Fonts::default(),
            canvas: Canvas::default(),
            system,
            width: 0.0,
            height: 0.0,
            insets: [0.0; 4],
            keyboard: 0.0,
            square: false,
            device: 1.0,
            zoom: 1.0,
            phone: cfg!(target_os = "ios"),
            now: 0.0,
            mods: Mods::default(),
            pointer: None,
            touch: false,
            cursor: Cursor::Arrow,
            writing: None,
            native: None,
            said: vec![],
            listen: false,
            surface: BACK,
            apart: false,
            typed: None,
            clip: Rect::default(),
            swipe: None,
            pulled: None,
            key: None,
            commit: None,
            preedit: String::new(),
            replace: None,
            submit: false,
            over: None,
            over_since: 0.0,
            press: None,
            fingers: vec![],
            pinch: None,
            spread: None,
            clicked: None,
            secondary: None,
            clicks: (0, 0.0, (0.0, 0.0)),
            drag: None,
            wheel: None,
            glide: None,
            hits: vec![],
            before: vec![],
            layer: 0,
            top: 0,
            highest: 0,
            focus: vec![None],
            keys: false,
            reveal: false,
            typing: false,
            scope: 0,
            scroll: None,
            scrolls: HashMap::new(),
            heights: HashMap::new(),
            motions: HashMap::new(),
            carried: (0.0, 0.0),
            popup: None,
            chosen: None,
            answer: None,
            wanted: None,
            #[cfg(feature = "kobo")]
            board: Default::default(),
            coming: false,
            toast: None,
            tip: None,
            again: false,
            wake: None,
        }
    }

    /// The window is this many pixels large, `device` of them to a point.
    pub fn resize(&mut self, width: i32, height: i32, device: f32) {
        self.device = device;
        self.rescale(width, height);
    }

    /// Makes everything larger or smaller.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom;
        self.rescale(self.canvas.width, self.canvas.height);
        self.again = true;
    }

    fn rescale(&mut self, width: i32, height: i32) {
        // Never narrower than 280 points, so a large zoom can't make a phone
        // unusable.
        let points = width.min(height) as f32 / self.device;
        let zoom = self.zoom.min((points / 280.0).max(1.0));
        let scale = self.device * zoom;
        self.canvas.resize(width, height, scale);
        (self.width, self.height) = (width as f32 / scale, height as f32 / scale);
        self.fonts.scale = scale;
    }

    /// Pixels to a point of the screen.
    pub fn device(&self) -> f32 {
        self.device
    }

    pub fn window(&self) -> Rect {
        rect(0.0, 0.0, self.width, self.height)
    }

    /// `r` moved and sized to whole pixels, where pictures stay sharp.
    pub fn snap(&self, r: Rect) -> Rect {
        let s = self.canvas.scale;
        let whole = |v: f32| (v * s).round() / s;
        rect(whole(r.x), whole(r.y), whole(r.w), whole(r.h))
    }

    /// Width and height in pixels.
    pub fn pixels(&self, r: Rect) -> (usize, usize) {
        let whole = |v: f32| (v * self.canvas.scale).round().max(1.0) as usize;
        (whole(r.w), whole(r.h))
    }

    /// The description is older than what happened since.
    pub fn is_stale(&self) -> bool {
        self.again
    }

    /// Whether a list was pulled down far enough to be loaded again.
    pub fn pulled(&mut self, id: Id) -> bool {
        self.pulled.take_if(|p| *p == id).is_some()
    }

    /// One whole pixel of the screen.
    pub fn pixel(&self) -> f32 {
        1.0 / self.canvas.scale
    }

    // --- Events ---

    /// Takes an event in; true when the interface has to look at it.
    pub fn event(&mut self, event: Event) -> bool {
        #[cfg(feature = "kobo")]
        if let Some(answer) = self.keyboard_event(&event) {
            return answer;
        }
        match event {
            Event::Move(finger, at) => return self.moved(finger, at),
            Event::Down(finger, at) => self.down(finger, at),
            Event::Up(finger) => self.up(finger),
            Event::Secondary => {
                self.close_tip();
                self.secondary = self.under(TAP).map(|h| h.id);
            }
            Event::Cancel => {
                self.fingers.clear();
                self.press = None;
            }
            Event::Leave => {
                if self.press.is_none() {
                    self.pointer = None;
                    self.over = None;
                }
                return false;
            }
            Event::Wheel(by, resting) => return self.wheeled(by, resting),
            Event::WheelEnd => {
                if let Some((id, speed, at)) = self.glide.take()
                    && self.now - at < 0.1
                    && let Some(s) = self.scrolls.get_mut(&id)
                {
                    s.speed = speed;
                }
                return false;
            }
            Event::Zoom(factor) => {
                let by = (0.0, 0.0);
                self.pinch = self.pointer.map(|at| Pinch { factor, at, by });
            }
            Event::Key(key, text) => {
                self.close_tip();
                self.touch = false;
                self.key = Some((key, text));
            }
            Event::Commit(text) => {
                self.preedit.clear();
                self.commit = Some(text);
            }
            Event::Preedit(text) => self.preedit = text,
            Event::Replace(text) => self.replace = Some(text),
            Event::Submit => self.submit = true,
        }
        true
    }

    fn close_tip(&mut self) {
        self.over_since = f64::MAX;
    }

    /// The topmost region under the pointer that answers to one of `senses`.
    fn under(&self, senses: u16) -> Option<Hit> {
        let at = self.pointer?;
        let mut hits = self.hits.iter().rev();
        hits.find(|h| h.sense & (senses | SCRIM) != 0 && h.rect.has(at))
            .copied()
    }

    /// The scrolling region under a point.
    fn scroller(&self) -> Option<Hit> {
        self.under(SCROLL | WHEEL).filter(|h| h.sense & SCRIM == 0)
    }

    fn hover(&mut self) {
        let over = match self.touch {
            true => None,
            false => self.under(TAP | DRAG),
        };
        self.cursor = match over {
            Some(h) if h.sense & WRITE != 0 => Cursor::Beam,
            Some(h) if h.sense & TAP != 0 && h.sense & (SCRIM | PLAIN) == 0 => Cursor::Hand,
            _ => Cursor::Arrow,
        };
        let over = over.map(|h| h.id);
        if over != self.over {
            self.over = over;
            self.over_since = self.now;
            self.again = true;
        }
    }

    fn moved(&mut self, finger: u64, at: Point) -> bool {
        if let Some(f) = self.fingers.iter_mut().find(|f| f.0 == finger) {
            f.1 = at;
        } else if finger > 0 {
            return false;
        }
        if let [a, b, ..] = self.fingers[..] {
            // Two fingers: how far apart they are now against before.
            let spread = ((a.1.0 - b.1.0).powi(2) + (a.1.1 - b.1.1).powi(2)).sqrt();
            let middle = ((a.1.0 + b.1.0) / 2.0, (a.1.1 + b.1.1) / 2.0);
            if let Some((last, at)) = self.spread.replace((spread, middle)) {
                self.pinch = Some(Pinch {
                    factor: spread / last.max(1.0),
                    at: middle,
                    by: (middle.0 - at.0, middle.1 - at.1),
                });
            }
            return true;
        }
        self.pointer = Some(at);
        self.touch = finger > 0;
        let Some(mut p) = self.press else {
            self.hover();
            return false;
        };
        let passed = (self.now - p.moved_at).max(0.001) as f32;
        let by = (at.0 - p.at.0, at.1 - p.at.1);
        let ease = (passed / 0.04).min(1.0);
        p.speed.0 += (by.0 / passed - p.speed.0) * ease;
        p.speed.1 += (by.1 / passed - p.speed.1) * ease;
        (p.at, p.moved_at) = (at, self.now);
        let far = (at.0 - p.start.0, at.1 - p.start.1);
        let slop = if self.touch { SLOP } else { 3.0 };
        if !p.dragging && p.scrolling.is_none() && far.0.abs().max(far.1.abs()) > slop {
            let sideways = far.0.abs() > far.1.abs();
            let wanted = match self.touch {
                true => p.sense & PAN != 0 || p.sense & DRAG != 0 && sideways,
                false => p.sense & (PAN | DRAG) != 0,
            };
            if wanted || p.held {
                p.dragging = true;
            } else if self.touch {
                let start = self.pointer.replace(p.start);
                p.scrolling = self.scroller().map(|h| h.id);
                self.pointer = start;
                p.id = None;
                self.again = true;
            }
        }
        if !PAPER && let Some(s) = p.scrolling.and_then(|id| self.scrolls.get_mut(&id)) {
            let next = s.offset - by.1 - s.pull;
            s.pull = if s.pull > 0.0 || s.offset == 0.0 {
                -next.min(0.0)
            } else {
                0.0
            };
            s.offset = next.clamp(0.0, s.max);
            s.moved = self.now;
            self.again = true;
        }
        self.press = Some(p);
        if p.dragging {
            self.send_drag(p, false);
        }
        p.dragging
    }

    fn send_drag(&mut self, p: Press, done: bool) {
        if let Some(id) = p.id {
            let drag = Drag {
                start: p.start,
                at: p.at,
                speed: if self.now - p.moved_at < 0.1 {
                    p.speed
                } else {
                    (0.0, 0.0)
                },
                done,
                touch: self.touch,
                held: p.held,
            };
            self.drag = Some((id, drag));
        }
    }

    fn down(&mut self, finger: u64, at: Point) {
        self.close_tip();
        self.touch = finger > 0;
        self.keys = false;
        self.fingers.retain(|f| f.0 != finger);
        self.fingers.push((finger, at));
        if self.fingers.len() > 1 {
            // Not a tap any more; whatever was dragged ends here.
            if let Some(p) = self.press.take().filter(|p| p.dragging) {
                self.send_drag(p, true);
            }
            self.spread = None;
            return;
        }
        self.pointer = Some(at);
        // A finger on something that glides stops it and does nothing else.
        let gliding = self.scrolls.values_mut();
        let gliding = gliding.filter(|s| s.speed != 0.0 || s.aim.is_some());
        let stopped = gliding.map(|s| (s.speed, s.aim) = (0.0, None)).count() > 0;
        let hit = self.under(TAP | DRAG | PAN).filter(|_| !stopped);
        let (count, when, place) = self.clicks;
        let near = (place.0 - at.0).abs() + (place.1 - at.1).abs() < 12.0;
        let count = if near && self.now - when < 0.4 {
            count + 1
        } else {
            1
        };
        self.clicks = (count, self.now, at);
        if hit.is_none_or(|h| h.sense & FOCUS == 0 || h.sense & WRITE != 0) {
            self.focus[self.top] = None;
        }
        self.press = Some(Press {
            id: hit.map(|h| h.id),
            sense: hit.map_or(0, |h| h.sense),
            start: at,
            at,
            since: self.now,
            speed: (0.0, 0.0),
            moved_at: self.now,
            dragging: false,
            held: false,
            scrolling: None,
        });
    }

    fn up(&mut self, finger: u64) {
        let count = self.fingers.len();
        self.fingers.retain(|f| f.0 != finger);
        if count > 1 {
            return;
        }
        let Some(p) = self.press.take() else { return };
        if p.dragging {
            self.send_drag(p, true);
        } else if let Some(id) = p.scrolling {
            let still = self.now - p.moved_at > 0.05;
            if let Some(s) = self.scrolls.get_mut(&id) {
                let by = p.at.1 - p.start.1;
                if PAPER && (s.offset > 0.0 || by < 0.0) {
                    // A swipe is a page.
                    s.turn(-by.signum());
                } else if PAPER {
                    self.pulled = (by > PULL).then_some(id);
                } else if std::mem::take(&mut s.pull) > PULL {
                    self.pulled = Some(id);
                } else if !still {
                    s.speed = -p.speed.1;
                }
            }
        } else if !p.held && self.under(TAP | DRAG | PAN).map(|h| h.id) == p.id {
            self.clicked = p.id;
        }
        self.hover();
    }

    fn wheeled(&mut self, by: Point, resting: bool) -> bool {
        self.close_tip();
        let Some(hit) = self.scroller() else {
            return false;
        };
        if hit.sense & WHEEL != 0 || self.mods.ctrl {
            self.wheel = Some((hit.id, by));
            return true;
        }
        let now = self.now;
        if let Some(s) = self.scrolls.get_mut(&hit.id) {
            (s.speed, s.aim) = (0.0, None);
            s.offset = (s.offset - by.1).clamp(0.0, s.max);
            let passed = (now - s.moved).clamp(0.004, 0.1) as f32;
            s.moved = now;
            if resting {
                let last = self.glide.filter(|g| g.0 == hit.id && now - g.2 < 0.1);
                let speed = last.map_or(0.0, |g| g.1);
                self.glide = Some((hit.id, speed + (-by.1 / passed - speed) * 0.4, now));
            }
        }
        // Another thing is under the pointer now, and must be found again.
        self.again = true;
        false
    }

    /// Called when the time asked for has come; true when a pass with an
    /// event is needed.
    pub fn tick(&mut self) -> bool {
        self.again = true;
        if let Some(mut p) = self.press
            && self.touch
            && !p.held
            && !p.dragging
            && p.scrolling.is_none()
            && self.now - p.since >= HOLD
        {
            p.held = true;
            self.press = Some(p);
            self.secondary = p.id;
            if p.sense & (DRAG | PAN) != 0 {
                self.send_drag(p, false);
            }
            return true;
        }
        false
    }

    // --- Passes ---

    pub fn begin(&mut self) {
        self.canvas.clear();
        self.said.clear();
        self.clip = self.window();
        self.wake = None;
        self.again = false;
        self.coming = false;
        self.chosen = self.answer.take();
        self.tip = None;
        self.writing = None;
        self.typed = None;
        self.native = None;
        self.typing = false;
        std::mem::swap(&mut self.hits, &mut self.before);
        self.hits.clear();
        self.top = self.highest;
        self.highest = 0;
        self.focus.resize(self.top + 1, None);
        self.glide_on();
        if let Some(p) = self.press.filter(|p| self.touch && !p.held && !p.dragging) {
            self.wake_at(p.since + HOLD);
        }
    }

    /// Moves what was let go of while scrolling.
    fn glide_on(&mut self) {
        let now = self.now;
        let mut moving = false;
        for s in self.scrolls.values_mut() {
            if let Some((from, to, since)) = s.aim {
                let part = ((now - since) / 0.12).clamp(0.0, 1.0) as f32;
                s.offset = from + (to - from) * (1.0 - (1.0 - part) * (1.0 - part));
                s.moved = now;
                s.aim = s.aim.filter(|_| part < 1.0);
                moving = true;
            }
        }
        for s in self.scrolls.values_mut().filter(|s| s.speed != 0.0) {
            let passed = (now - s.moved).clamp(0.0, 0.05) as f32;
            let next = s.offset + s.speed * passed;
            s.offset = next.clamp(0.0, s.max);
            // As far as iOS lets things glide, and half as far elsewhere.
            let drag = if self.phone { 1.0 } else { 2.0 };
            s.speed *= 0.135f32.powf(passed * drag);
            s.moved = now;
            if s.speed.abs() < 20.0 || s.offset != next {
                s.speed = 0.0;
            }
            moving |= s.speed != 0.0;
        }
        if moving {
            self.again_soon();
        }
    }

    /// Ends a pass; true when another one has to follow before painting.
    pub fn end(&mut self) -> bool {
        self.popups();
        self.notices();
        #[cfg(feature = "kobo")]
        self.keyboard_pass();
        self.move_focus();
        self.key = None;
        self.commit = None;
        self.replace = None;
        self.submit = false;
        self.clicked = None;
        self.secondary = None;
        self.drag = None;
        self.wheel = None;
        self.pinch = None;
        self.reveal &= self.again;
        self.pulled = None;
        if self.press.is_none() && self.swipe.take().is_some() {
            self.again = true;
        }
        if self.pointer.is_some() && self.press.is_none() {
            let again = self.again;
            self.hover();
            self.again |= again;
        }
        std::mem::take(&mut self.again)
    }

    /// Asks for another pass before anything is painted.
    pub fn again(&mut self) {
        self.again = true;
    }

    /// Asks for the next frame, for something that moves.
    pub fn again_soon(&mut self) {
        self.wake_at(self.now);
    }

    pub fn wake_at(&mut self, time: f64) {
        self.wake = Some(self.wake.map_or(time, |w| w.min(time)));
    }

    /// When the next pass is due without an event.
    pub fn next(&self) -> Option<f64> {
        self.wake
    }

    // --- What widgets ask ---

    pub fn id(&self, seed: impl Hash) -> Id {
        let mut hasher = DefaultHasher::new();
        (self.scope, seed).hash(&mut hasher);
        hasher.finish() | 1
    }

    /// Runs `body` with ids of its own.
    pub fn scoped<R>(&mut self, seed: impl Hash, body: impl FnOnce(&mut Ui) -> R) -> R {
        let inner = self.id(seed);
        let scope = std::mem::replace(&mut self.scope, inner);
        let result = body(self);
        self.scope = scope;
        result
    }

    pub fn clipped<R>(&mut self, r: Rect, body: impl FnOnce(&mut Ui) -> R) -> R {
        let clip = self.clip;
        self.clip = clip.common(&r);
        let result = body(self);
        self.clip = clip;
        result
    }

    /// Draws what [`Ui::slide`] moves.
    pub fn moving<R>(&mut self, id: Id, view: Rect, body: impl FnOnce(&mut Ui) -> R) -> R {
        let start = (self.canvas.count(), self.hits.len(), self.said.len());
        let by = self.shifted(id);
        let carried = std::mem::replace(&mut self.carried, by);
        let result = self.clipped(view, body);
        self.carried = carried;
        self.canvas.group(id, start.0);
        let left = self.way(id);
        if left > 0.0
            && let Some(m) = self.motions.get_mut(&id)
        {
            m.new = self.canvas.slide(start.0, m.from, left, &m.old, view);
            // Fingers and screen readers find things where they are seen.
            let by = (by.0 - carried.0, by.1 - carried.1);
            let hits = self.hits[start.1..].iter_mut().map(|h| &mut h.rect);
            let said = self.said[start.2..].iter_mut().map(|s| &mut s.rect);
            for r in hits.chain(said) {
                (r.x, r.y) = (r.x + by.0, r.y + by.1);
                *r = r.common(&view);
            }
            self.again_soon();
        } else {
            self.motions.remove(&id);
        }
        result
    }

    /// How far from its place something still is.
    pub fn shifted(&self, id: Id) -> Point {
        let left = self.way(id);
        let from = self.motions.get(&id).map_or((0.0, 0.0), |m| m.from);
        let (x, y) = self.carried;
        (x + from.0 * left, y + from.1 * left)
    }

    /// How much of its way something still has to go, from 1 to 0.
    fn way(&self, id: Id) -> f32 {
        if PAPER {
            return 0.0;
        }
        let since = self.motions.get(&id).map_or(f64::MIN, |m| m.since);
        (1.0 - (self.now - since) / SLIDE).max(0.0).powi(3) as f32
    }

    /// Has what is drawn next come from the right (`step` 1) or left (-1), and
    /// what is there make room. A held key is not kept waiting.
    pub fn slide(&mut self, id: Id, step: isize) {
        if PAPER {
            return;
        }
        let moves = self.way(id) > 0.0;
        let old = match self.motions.remove(&id) {
            _ if moves => vec![],
            Some(m) => m.new,
            None => self.canvas.shown(id),
        };
        let step = if old.is_empty() { 0 } else { step };
        self.start(id, (self.width * step as f32, 0.0), old);
    }

    fn start(&mut self, id: Id, from: Point, old: Vec<draw::Item>) {
        let (since, new) = (self.now, vec![]);
        self.motions.insert(
            id,
            Motion {
                since,
                from,
                old,
                new,
            },
        );
    }

    /// Whether `r` can be seen at all.
    pub fn sees(&self, r: Rect) -> bool {
        !self.clip.common(&r).is_empty()
    }

    /// Runs `body` above everything so far, which gets no events meanwhile.
    pub fn above<R>(&mut self, body: impl FnOnce(&mut Ui) -> R) -> R {
        let clip = self.clip;
        self.clip = self.window();
        let scroll = self.scroll.take();
        self.layer += 1;
        self.highest = self.highest.max(self.layer);
        let result = body(self);
        self.layer -= 1;
        self.scroll = scroll;
        self.clip = clip;
        result
    }

    pub fn is_top(&self) -> bool {
        self.layer == self.top
    }

    pub fn sense(&mut self, id: Id, r: Rect, sense: u16) -> Tap {
        let visible = self.clip.common(&r);
        let focus = sense & FOCUS != 0;
        if focus && self.wanted == Some(id) {
            self.wanted = None;
            self.focus
                .resize(self.focus.len().max(self.layer + 1), None);
            self.focus[self.layer] = Some(id);
            self.reveal = true;
            self.again = true;
        }
        let has = focus && self.is_top() && self.focus[self.top] == Some(id);
        if visible.is_empty() && !focus {
            return Tap {
                id,
                ..Default::default()
            };
        }
        self.hits.push(Hit {
            id,
            rect: if visible.is_empty() { r } else { visible },
            sense: if visible.is_empty() { FOCUS } else { sense },
            layer: self.layer,
            scroll: self.scroll,
        });
        if has && self.reveal {
            self.show(r);
        }
        let entered = has
            && sense & WRITE == 0
            && matches!(self.key, Some((Key::Enter | Key::Char(' '), _)))
            && !(self.mods.ctrl || self.mods.alt || self.mods.logo);
        if entered {
            self.key = None;
        }
        let clicked = entered || self.clicked == Some(id);
        if clicked && focus && self.is_top() && (!self.phone || sense & WRITE != 0) {
            self.focus[self.top] = Some(id);
        }
        Tap {
            id,
            over: self.over == Some(id) && self.press.is_none_or(|p| p.id == Some(id)),
            down: !PAPER && self.press.is_some_and(|p| p.id == Some(id) && !p.dragging),
            clicked,
            secondary: self.secondary == Some(id),
            focused: has && self.keys && !self.phone,
        }
    }

    pub fn tap(&mut self, id: Id, r: Rect) -> Tap {
        self.sense(id, r, TAP | FOCUS)
    }

    /// Scrolls the surrounding region so that `r` is in view.
    pub fn show(&mut self, r: Rect) {
        let Some(s) = self.scroll.and_then(|id| self.scrolls.get_mut(&id)) else {
            return;
        };
        // The clip is the part of the window the region shows.
        let (above, below) = (self.clip.y - r.y, r.bottom() - self.clip.bottom());
        let by = if above > 0.0 { -above } else { below.max(0.0) };
        let offset = (s.offset + by).clamp(0.0, s.max);
        if offset != s.offset {
            s.offset = offset;
            s.speed = 0.0;
            self.again = true;
        }
    }

    pub fn drag(&self, id: Id) -> Option<Drag> {
        self.drag.filter(|d| d.0 == id).map(|d| d.1)
    }

    /// Whether a button or finger rests on this since it was pressed there.
    /// Whether something with this id was clicked, wherever it is.
    pub fn was_clicked(&self, id: Id) -> bool {
        self.clicked == Some(id)
    }

    pub fn holds(&self, id: Id) -> bool {
        self.press.is_some_and(|p| p.id == Some(id))
    }

    pub fn wheel(&self, id: Id) -> Option<Point> {
        self.wheel.filter(|w| w.0 == id).map(|w| w.1)
    }

    pub fn pinch(&self) -> Option<Pinch> {
        self.pinch.filter(|_| self.is_top())
    }

    /// Where the pointer was pressed, and how often in a row.
    pub fn clicks(&self) -> (Point, u32) {
        (self.clicks.2, self.clicks.0)
    }

    fn plain(&self) -> bool {
        !(self.mods.ctrl || self.mods.alt || self.mods.logo)
    }

    /// Whether `key` was pressed alone and nothing else wants it.
    pub fn pressed(&mut self, key: Key) -> bool {
        let hit = self.is_top()
            && self.plain()
            && (!self.typing() || key == Key::Escape)
            && self.key.as_ref().is_some_and(|k| k.0 == key);
        if hit {
            self.key = None;
        }
        hit
    }

    /// Whether `key` was pressed with Ctrl.
    pub fn ctrl(&mut self, key: Key) -> bool {
        let hit = self.mods.ctrl
            && !self.mods.alt
            && !self.mods.logo
            && self.key.as_ref().is_some_and(|k| k.0 == key);
        if hit {
            self.key = None;
        }
        hit
    }

    /// Whether the keyboard is writing into a text field.
    pub fn typing(&self) -> bool {
        let focus = self.focus[self.top];
        let mut fields = self.hits.iter().chain(&self.before);
        focus.is_some() && fields.any(|h| h.sense & WRITE != 0 && Some(h.id) == focus)
    }

    pub fn focused(&self) -> Option<Id> {
        self.focus[self.top]
    }

    /// Moves the keyboard to a widget as soon as it is there.
    pub fn focus_on(&mut self, id: Id) {
        self.wanted = Some(id);
        self.again = true;
    }

    pub fn unfocus(&mut self) {
        self.focus[self.top] = None;
        self.again = true;
    }

    /// Tab and the arrow keys, when nothing else took them.
    fn move_focus(&mut self) {
        let Some((key, _)) = self.key else { return };
        if self.mods.ctrl || self.mods.alt || self.mods.logo || self.phone {
            return;
        }
        let spots = self
            .hits
            .iter()
            .filter(|h| h.sense & FOCUS != 0 && h.layer == self.top);
        let spots: Vec<Hit> = spots.copied().collect();
        if spots.is_empty() {
            return;
        }
        let current = self.focus[self.top];
        let current = spots.iter().position(|h| Some(h.id) == current);
        let next = match (key, current) {
            (Key::Tab, None) if self.mods.shift => spots.len() - 1,
            (Key::Tab | Key::Down | Key::Right, None) => 0,
            (Key::Up | Key::Left, None) => spots.len() - 1,
            (Key::Tab, Some(i)) if self.mods.shift => (i + spots.len() - 1) % spots.len(),
            (Key::Tab, Some(i)) => (i + 1) % spots.len(),
            (Key::Down | Key::Right | Key::Up | Key::Left, Some(i)) => {
                match nearest(&spots, i, key) {
                    Some(next) => next,
                    None => return,
                }
            }
            _ => return,
        };
        self.keys = true;
        self.focus[self.top] = Some(spots[next].id);
        self.reveal = true;
        self.again = true;
    }

    // --- Popups ---

    /// Opens a menu next to `at`; the choice arrives through [`Ui::chosen`].
    pub fn menu(&mut self, id: Id, at: Rect, items: Vec<MenuItem>, selected: Option<usize>) {
        self.popup = Some(Popup::Menu {
            id,
            at,
            items,
            selected,
        });
        self.again = true;
    }

    /// Asks before something that cannot be undone; [`Ui::chosen`] is 1 then.
    pub fn ask(&mut self, id: Id, text: &str, action: &str) {
        self.popup = Some(Popup::Ask {
            id,
            text: text.into(),
            action: action.into(),
        });
        self.again = true;
    }

    pub fn chosen(&mut self, id: Id) -> Option<usize> {
        self.chosen.take_if(|c| c.0 == id).map(|c| c.1)
    }

    /// A short message at the bottom of the window.
    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), self.now + 4.0));
        self.again = true;
    }

    /// The same, for as long as it is asked for.
    pub fn notice(&mut self, text: &str) {
        self.toast_panel(text);
    }

    /// No finger is down, and nothing waits for an answer.
    #[cfg(feature = "kobo")]
    pub fn is_idle(&self) -> bool {
        self.press.is_none() && self.fingers.is_empty() && self.popup.is_none()
    }

    /// Something to say about `r` when the pointer rests on it.
    pub fn tip(&mut self, tap: &Tap, r: Rect, text: &str) {
        self.say(r, text);
        if !tap.over || self.touch {
            return;
        }
        if self.now - self.over_since >= TIP {
            self.tip = Some((r, text.to_string()));
        } else if self.over_since <= self.now {
            self.wake_at(self.over_since + TIP);
        }
    }

    /// Tells a screen reader what is written in `r`.
    pub fn say(&mut self, r: Rect, text: &str) {
        let r = self.clip.common(&r);
        if self.listen && !r.is_empty() {
            self.said.push(Said {
                rect: r,
                text: text.to_string(),
                apart: self.apart,
                layer: self.layer,
                hits: self.hits.len(),
            });
        }
    }

    /// What a screen reader can go through, from top to bottom: regions that
    /// can be activated with the texts in them, and other texts (with id 0).
    pub fn elements(&self) -> Vec<Element> {
        let top = self.highest;
        let hits = self.hits.iter().enumerate();
        let hits = hits.filter(|(_, h)| h.layer == top && h.sense != SCROLL);
        let mut all: Vec<_> = hits.map(|(i, h)| (i, h, String::new())).collect();
        let button = |h: &Hit| h.sense & (TAP | SCRIM) == TAP;
        let mut other = vec![];
        let said = self.said.iter().filter(|s| s.layer == top);
        for said in said.filter(|s| !s.rect.is_empty()) {
            let r = said.rect;
            let middle = (r.x + r.w / 2.0, r.y + r.h / 2.0);
            // Regions that came later lie over the text.
            let under = all.iter_mut().rev().filter(|e| e.0 < said.hits);
            let under = { under }.find(|e| e.1.rect.has(middle));
            match under.filter(|e| !said.apart && button(e.1)) {
                Some(e) if e.2.is_empty() || e.2 == said.text => e.2 = said.text.clone(),
                Some(e) => e.2 = format!("{}, {}", e.2, said.text),
                None => other.push(Element {
                    id: 0,
                    rect: r,
                    text: said.text.clone(),
                    sense: 0,
                }),
            }
        }
        let all = all.into_iter().filter(|e| !e.2.is_empty());
        let all = all.map(|(_, h, text)| Element {
            id: h.id,
            rect: h.rect,
            text,
            sense: h.sense,
        });
        let mut all: Vec<_> = all.collect();
        all.append(&mut other);
        let order = |a: &Rect, b: &Rect| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x));
        all.sort_by(|a, b| order(&a.rect, &b.rect));
        all
    }

    /// Where the keyboard is, or else what is chosen or the page that is read.
    pub fn reading(&self) -> Option<Id> {
        let mut hits = self.hits.iter();
        let main = hits.find(|h| h.layer == self.highest && h.sense & (PLAIN | HERE) != 0);
        self.focused().or(main.map(|h| h.id))
    }

    /// Whether a dialog or menu is open.
    pub fn is_covered(&self) -> bool {
        self.highest > 0
    }

    /// The message at the bottom of the window.
    pub fn toasted(&self) -> Option<&str> {
        self.toast.as_ref().map(|t| &*t.0)
    }

    /// Activates a region as if it was tapped.
    pub fn activate(&mut self, id: Id) {
        self.clicked = Some(id);
    }

    fn popups(&mut self) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        let mut done = None;
        // Over whatever else is open.
        self.layer = self.highest;
        let id = match &popup {
            Popup::Menu {
                id,
                at,
                items,
                selected,
            } => {
                done = self.above(|ui| ui.menu_panel(*id, *at, items, *selected));
                *id
            }
            Popup::Ask { id, text, action } => {
                let mut answer = None;
                let closed = self.modal(self.id(("ask", id)), 400.0, |ui, mut r| {
                    let from = r.y;
                    let look = Style::new(15.0);
                    r.y += ui.paragraph(r, text, look, TEXT, usize::MAX) + 20.0;
                    r.h = 40.0;
                    answer = ui.actions(r, &["Cancel", action]);
                    r.y + 40.0 - from
                });
                if closed || answer.is_some() {
                    done = Some(answer.filter(|a| *a == 1));
                }
                *id
            }
        };
        self.layer = 0;
        match done {
            None if self.popup.is_none() => self.popup = Some(popup),
            None => {}
            Some(choice) => {
                self.answer = choice.map(|c| (id, c));
                self.again = true;
            }
        }
    }

    fn notices(&mut self) {
        if let Some((text, until)) = self.toast.take()
            && until > self.now
        {
            self.wake_at(until);
            self.toast_panel(&text);
            self.toast = Some((text, until));
        }
        if let Some((at, text)) = self.tip.take() {
            self.tip_panel(at, &text);
        }
    }

    // --- Drawing ---

    pub fn fill(&mut self, r: Rect, radius: f32, color: u32) {
        let radius = self.round(radius);
        self.canvas.fill(r, self.clip, radius, color);
    }

    /// A line between things. Rounding alone would make some of them a pixel
    /// thicker than others where the scale is not whole.
    pub fn line(&mut self, r: Rect) {
        if PAPER {
            return self.fill(r, 0.0, LINE);
        }
        let scale = self.canvas.scale;
        let whole = |v: f32| (v * scale).round();
        let thick = |v: f32| whole(v).max(1.0) / scale;
        let (w, h) = match r.w < r.h {
            true => (thick(r.w), r.h),
            false => (r.w, thick(r.h)),
        };
        let (right, bottom) = (whole(r.right()) / scale, whole(r.bottom()) / scale);
        self.fill(rect(right - w, bottom - h, w, h), 0.0, LINE);
    }

    pub fn border(&mut self, r: Rect, radius: f32, color: u32, width: f32) {
        let radius = self.round(radius);
        self.canvas.border(r, self.clip, radius, color, width);
    }

    pub fn picture(&mut self, r: Rect, radius: f32, picture: &Arc<Picture>) {
        let radius = self.round(radius);
        self.canvas.picture(r, self.clip, radius, picture);
    }

    fn round(&self, radius: f32) -> f32 {
        if self.square { 0.0 } else { radius }
    }

    /// Draws laid-out text with its top left corner at (x, y).
    pub fn draw(&mut self, layout: &Layout, x: f32, y: f32) {
        self.draw_lines(layout, 0..layout.lines.len(), x, y);
    }

    /// The same for some of its lines, which stay where they are.
    pub fn draw_lines(&mut self, layout: &Layout, lines: Range<usize>, x: f32, y: f32) {
        let clip = self.clip;
        let lines = &layout.lines[lines];
        let first = lines.partition_point(|l| y + l.top + l.height < clip.y);
        let line = self.pixel().max(1.0);
        for l in &lines[first..] {
            if y + l.top > clip.bottom() {
                break;
            }
            let base = y + l.top + l.baseline;
            for (i, p) in l.pieces.iter().enumerate() {
                let run = &layout.runs[p.run as usize];
                let size = run.style.size;
                // Lines and backing go on under the space between two words.
                let next = l.pieces.get(i + 1).filter(|n| n.from == p.end);
                let next = next.map(|n| &layout.runs[n.run as usize]);
                let width = |on: bool| p.word.width + if on { p.space } else { 0.0 };
                if run.back != 0 {
                    let w = width(next.is_some_and(|n| n.back == run.back));
                    let r = rect(x + p.x, base - size, w, size * 1.3);
                    self.canvas.fill(r, clip, 0.0, run.back);
                }
                if run.underline {
                    let w = width(next.is_some_and(|n| n.underline));
                    let r = rect(x + p.x, base + size * 0.12, w, line);
                    self.canvas.fill(r, clip, 0.0, run.color);
                }
                if run.strike {
                    let w = width(next.is_some_and(|n| n.strike));
                    let r = rect(x + p.x, base - size * 0.3, w, line);
                    self.canvas.fill(r, clip, 0.0, run.color);
                }
                let at = (x + p.x, base - run.rise);
                self.canvas.word(&p.word, size, run.color, at.0, at.1, clip);
            }
        }
    }
}

/// The region reached from `from` with an arrow key.
fn nearest(spots: &[Hit], from: usize, key: Key) -> Option<usize> {
    let at = spots[from].rect;
    let middle = |r: &Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
    let (x, y) = middle(&at);
    let mut best = (f32::MAX, None);
    for (i, spot) in spots.iter().enumerate().filter(|s| s.0 != from) {
        let r = spot.rect;
        let (sx, sy) = middle(&r);
        // Distance ahead, and how far off to the side it starts.
        let aside_x = (r.x - at.right()).max(at.x - r.right()).max(0.0);
        let aside_y = (r.y - at.bottom()).max(at.y - r.bottom()).max(0.0);
        let (ahead, aside) = match key {
            Key::Down => (sy - y, aside_x),
            Key::Up => (y - sy, aside_x),
            Key::Right => (sx - x, aside_y),
            _ => (x - sx, aside_y),
        };
        // What lies in the same row or column wins, and the same list too.
        let other = spot.scroll != spots[from].scroll;
        let score = ahead + aside * 8.0 + if other { 40.0 } else { 0.0 };
        if ahead > 1.0 && score < best.0 {
            best = (score, Some(i));
        }
    }
    best.1
}
