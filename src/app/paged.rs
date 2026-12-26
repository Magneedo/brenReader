//! Reads PDFs, XPS, fixed-layout EPUBs and comics: pages of a fixed shape, one at a time, two
//! side by side or below each other.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{Value, json};

use super::feeds::dialog_id;
use super::reader::{Act, Answers, Common, Do, Sheet, View, color_of, number, open_list};
use super::*;
use crate::book::Book;
use crate::comic::Comic;
use crate::image::{self, Fit};
use crate::library::Mark;
use crate::pages::{self, Doc, Line, Link, Look};

enum Source {
    Pages(Doc),
    Comic(Arc<Comic>),
}

/// Left, top, right and bottom on a page, in its own units.
type Area = pages::Rect;

/// The text and the links of a page.
type Text = (Vec<Line>, Vec<Link>);

/// A letter on a page: line, and place in it.
type Spot = (usize, usize);

/// A page as it was drawn: the picture, and how.
struct Shown {
    picture: Arc<Picture>,
    look: Look,
}

pub struct Paged {
    /// Tells this reader from others when an answer arrives late.
    run: u32,
    source: Source,
    count: usize,
    page: usize,
    right_to_left: bool,
    /// Sizes known so far.
    sizes: Vec<Option<[f32; 2]>>,
    zoom: f32,
    /// How far the view is into what it shows, and where that goes to or how
    /// fast it glides.
    at: Point,
    aim: Option<(f32, f32, f64)>,
    speed: Point,
    ticked: f64,
    /// The end of the page rather than its top, once it is laid out.
    end: bool,
    /// Moves the view to the page, once it is laid out.
    settle: bool,
    /// Where the page began in the column when last drawn.
    top: f32,
    /// The last place of a finger that moves the view.
    finger: Option<Point>,
    wheel: f32,

    shown: HashMap<usize, Shown>,
    /// The pages being drawn, and how.
    drawing: Vec<(usize, Look)>,
    errors: HashMap<usize, String>,
    texts: HashMap<usize, Option<Text>>,

    selection: Option<(usize, Spot, Spot)>,
    anchor: Option<(usize, Spot, Spot)>,
    /// Part of a page without text: where it began, and all of it.
    region: Option<(usize, Point, Area)>,

    query: String,
    hits: Vec<(usize, Area)>,
    hit: usize,
    /// Counts searches, to tell when one was given up.
    search: u32,
    /// The first match just arrived.
    found: bool,
    back: Option<usize>,
    sliding: Option<usize>,
    /// This pass is only to see another page; nothing is drawn for it.
    peeking: bool,
}

/// Pixels in a page at most, however far it is zoomed in.
const LARGEST: f32 = 16e6;
const GAP: f32 = 8.0;

/// A size in pixels, or a smaller one with no more than that.
fn limited((w, h): (usize, usize)) -> (usize, usize) {
    let less = (LARGEST / (w * h) as f32).sqrt().min(1.0);
    let size = |v: usize| ((v as f32 * less) as usize).max(1);
    (size(w), size(h))
}

/// How much larger pages are shown than they are.
fn fitted((w, h): Point, room: Point, zoom: f32) -> f32 {
    (room.0 / w).min(room.1 / h) * zoom
}

/// Where the pages on screen are: the size of everything, and each page.
struct Placed {
    size: Point,
    pages: Vec<(usize, Rect)>,
}

impl Placed {
    fn top(&self, page: usize) -> f32 {
        let page = self.pages.iter().find(|p| p.0 == page);
        page.map_or(0.0, |p| p.1.y)
    }
}

impl Paged {
    fn new(source: Source, count: usize, place: &Value) -> Paged {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        Paged {
            run: RUNS.fetch_add(1, Ordering::Relaxed),
            source,
            count,
            page: match (&place["p"], place["far"]["all"].as_f64()) {
                // Kept by a program that counts no pages.
                (Value::Null, Some(all)) => (all * count.max(1) as f64) as usize,
                _ => number(place, "p"),
            }
            .min(count.max(1) - 1),
            right_to_left: place["rtl"].as_bool().unwrap_or(false),
            sizes: vec![None; count],
            zoom: 1.0,
            at: (0.0, 0.0),
            aim: None,
            speed: (0.0, 0.0),
            ticked: 0.0,
            end: false,
            settle: true,
            top: 0.0,
            finger: None,
            wheel: 0.0,
            shown: HashMap::new(),
            drawing: vec![],
            errors: HashMap::new(),
            texts: HashMap::new(),
            selection: None,
            anchor: None,
            region: None,
            query: String::new(),
            hits: vec![],
            hit: 0,
            search: 0,
            found: false,
            back: None,
            sliding: None,
            peeking: false,
        }
    }

    pub fn comic(comic: Arc<Comic>, place: &Value) -> Paged {
        let right_to_left = place["rtl"].as_bool().unwrap_or(comic.right_to_left);
        let count = comic.count();
        Paged {
            right_to_left,
            ..Paged::new(Source::Comic(comic), count, place)
        }
    }

    /// An EPUB whose files are pages. Places in its text count them as
    /// chapters.
    pub fn book(doc: Doc, place: &Value, book: &Book) -> Paged {
        let mut paged = Paged::doc(doc, place);
        let from = match &place["far"] {
            Value::Null => place,
            far => far,
        };
        if place["p"].is_null() && !from["c"].is_null() {
            paged.page = number(from, "c").min(paged.count - 1);
        }
        let right_to_left = place["rtl"].as_bool();
        paged.right_to_left = right_to_left.unwrap_or(book.outline.right_to_left);
        paged
    }

    fn doc(doc: Doc, place: &Value) -> Paged {
        let (count, first) = (doc.pages, doc.first);
        let mut paged = Paged::new(Source::Pages(doc), count, place);
        paged.sizes[0] = Some(first);
        // The pages around the one being read, then all others.
        paged.find_sizes(paged.page.saturating_sub(8), 24, false);
        paged.find_sizes(0, 256, true);
        paged
    }

    pub fn pages(doc: Doc, place: &Value, path: PathBuf) -> Paged {
        let paged = Paged::doc(doc, place);
        let run = paged.run;
        action(
            move || pages::outline(&path).unwrap_or_default(),
            move |app, toc| {
                if let Some(reader) = &mut app.reader
                    && matches!(&reader.view, View::Pages(p) if p.run == run)
                {
                    reader.common.toc = toc;
                }
            },
        );
        paged
    }

    /// Runs `done` on the reader with number `run`, if it is still open.
    fn reply(run: u32, done: impl FnOnce(&mut Paged, &mut App) + Send + 'static) {
        jobs::reply(move |app: &mut App| {
            let Some(mut reader) = app.reader.take() else {
                return;
            };
            if let View::Pages(paged) = &mut reader.view
                && paged.run == run
            {
                done(paged, app);
            }
            app.reader = Some(reader);
        });
    }

    fn find_sizes(&self, from: usize, count: usize, on: bool) {
        let Source::Pages(doc) = &self.source else {
            return;
        };
        let run = self.run;
        doc.sizes(from, count, move |sizes| {
            Paged::reply(run, move |paged, _| {
                for (i, size) in sizes.unwrap_or_default().into_iter().enumerate() {
                    paged.sizes[from + i] = Some(size);
                }
                if on && from + count < paged.count {
                    paged.find_sizes(from + count, count, true);
                }
            });
        });
    }

    fn size_of(&self, page: usize) -> [f32; 2] {
        let known = self.sizes[page].or_else(|| self.sizes.iter().find_map(|s| *s));
        let size = known.unwrap_or([2.0, 3.0]);
        [size[0].max(1.0), size[1].max(1.0)]
    }

    // --- Layout ---

    /// The pages shown together with page `p`. The first page stands alone,
    /// like a cover.
    fn group(&self, app: &App, p: usize) -> Range<usize> {
        if app.prefs.layout != 1 || p == 0 {
            return p..p + 1;
        }
        let left = p - 1 + p % 2;
        left..(left + 2).min(self.count)
    }

    /// Where the pages next to page `p` are, before anything is scrolled.
    fn place(&self, app: &App, view: Rect, p: usize) -> Placed {
        let mut pages = vec![];
        if app.prefs.layout == 2 {
            let width = view.w.min(900.0) * self.zoom;
            let x = ((view.w - width) / 2.0).max(0.0);
            let mut y = 0.0;
            for i in 0..self.count {
                let size = self.size_of(i);
                let h = width * size[1] / size[0];
                pages.push((i, rect(x, y, width, h)));
                y += h + GAP;
            }
            let size = (width, y - GAP);
            return Placed { size, pages };
        }
        let group: Vec<usize> = self.group(app, p).collect();
        let sizes: Vec<[f32; 2]> = group.iter().map(|i| self.size_of(*i)).collect();
        // Pages of a spread are equally tall.
        let height = sizes.iter().fold(0.0, |h: f32, s| h.max(s[1]));
        let widths = sizes.iter().map(|s| s[0] * height / s[1]);
        let all: f32 = widths.clone().sum();
        let scale = fitted((all, height), self.room(app, view), self.zoom);
        let size = (all * scale, height * scale);
        let mut x = ((view.w - size.0) / 2.0).max(0.0);
        let y = ((view.h - size.1) / 2.0).max(0.0);
        let mut placed: Vec<(usize, f32)> = group.into_iter().zip(widths).collect();
        if self.right_to_left {
            placed.reverse();
        }
        for (i, w) in placed {
            pages.push((i, rect(x, y, w * scale, size.1)));
            x += w * scale;
        }
        Placed { size, pages }
    }

    /// Where the pages are shown. On paper that is all of it: pages made for
    /// this screen fit without a pixel to spare, and the bars tell the rest.
    fn view(ui: &Ui) -> Rect {
        if PAPER { ui.window() } else { Common::body(ui) }
    }

    /// What a page has to fit in.
    fn room(&self, app: &App, view: Rect) -> Point {
        let whole = app.prefs.fits_page();
        (view.w, if whole { view.h } else { f32::INFINITY })
    }

    /// How far the view can move.
    fn reach(placed: &Placed, view: Rect) -> Point {
        let (w, h) = placed.size;
        ((w - view.w).max(0.0), (h - view.h).max(0.0))
    }

    /// Moves the view on its own: turned, let go of, or a page elsewhere.
    fn moves(&mut self, ui: &mut Ui, placed: &Placed, view: Rect) {
        let reach = Paged::reach(placed, view);
        if self.settle {
            self.at.1 = match placed.pages.len() > 2 {
                true => placed.top(self.page),
                false if self.end => reach.1,
                false => 0.0,
            };
            (self.settle, self.end) = (false, false);
            (self.aim, self.speed) = (None, (0.0, 0.0));
        }
        let passed = (ui.now - self.ticked).clamp(0.0, 0.05) as f32;
        self.ticked = ui.now;
        if let Some((from, to, since)) = self.aim {
            let part = ((ui.now - since) / 0.12).clamp(0.0, 1.0) as f32;
            self.at.1 = from + (to - from) * (1.0 - (1.0 - part) * (1.0 - part));
            self.aim = self.aim.filter(|_| part < 1.0);
            ui.again_soon();
        } else if self.speed != (0.0, 0.0) {
            self.at.0 += self.speed.0 * passed;
            self.at.1 += self.speed.1 * passed;
            let slower = 0.135f32.powf(passed * 2.0);
            self.speed = (self.speed.0 * slower, self.speed.1 * slower);
            if self.speed.0.abs().max(self.speed.1.abs()) < 20.0 {
                self.speed = (0.0, 0.0);
            }
            ui.again_soon();
        }
        self.at.0 = self.at.0.clamp(0.0, reach.0);
        self.at.1 = self.at.1.clamp(0.0, reach.1);
    }

    /// Zooms by a factor around a point of the view.
    fn zoom_by(&mut self, app: &App, view: Rect, factor: f32, around: Point) {
        let on = |placed: &Placed, at: Point| {
            let first = placed.pages[0].1;
            let left = first.x - at.0;
            let top = if placed.pages.len() > 2 { 0.0 } else { first.y } - at.1;
            (left, top)
        };
        let point = (around.0 - view.x, around.1 - view.y);
        let before = self.place(app, view, self.page);
        let (left, top) = on(&before, self.at);
        self.zoom = (self.zoom * factor).clamp(0.5, 6.0);
        if (self.zoom - 1.0).abs() < 0.01 {
            self.zoom = 1.0;
        }
        let after = self.place(app, view, self.page);
        let part = (
            (point.0 - left) / before.size.0,
            (point.1 - top) / before.size.1,
        );
        let (left, top) = on(&after, (0.0, 0.0));
        self.at.0 = left + part.0 * after.size.0 - point.0;
        self.at.1 = top + part.1 * after.size.1 - point.1;
        let reach = Paged::reach(&after, view);
        self.at.0 = self.at.0.clamp(0.0, reach.0);
        self.at.1 = self.at.1.clamp(0.0, reach.1);
        self.top = after.top(self.page);
        (self.aim, self.speed) = (None, (0.0, 0.0));
    }

    // --- Moving ---

    fn go(&mut self, ui: &mut Ui, common: &mut Common, page: usize) {
        self.page = page.min(self.count - 1);
        self.selection = None;
        self.region = None;
        self.settle = true;
        common.moved(ui);
        ui.again();
    }

    /// Goes to a page elsewhere, and offers the way back.
    fn visit(&mut self, ui: &mut Ui, common: &mut Common, page: usize) {
        self.back = Some(self.page);
        common.back = Some(format!("Back to page {}", self.page + 1));
        common.since = 0;
        self.go(ui, common, page);
    }

    fn return_back(&mut self, ui: &mut Ui, common: &mut Common) {
        common.back = None;
        if let Some(page) = self.back.take() {
            self.go(ui, common, page);
        }
    }

    /// Forward or back: moves on while the page continues, then turns.
    fn turn(&mut self, app: &App, ui: &mut Ui, common: &mut Common, step: isize) {
        common.since += 1;
        ui.again();
        let view = Paged::view(ui);
        let reach = Paged::reach(&self.place(app, view, self.page), view).1;
        let to = (self.at.1 + view.h * 0.9 * step as f32).clamp(0.0, reach);
        if (to - self.at.1).abs() > 1.0 {
            if PAPER {
                self.at.1 = to;
                return;
            }
            self.aim = Some((self.at.1, to, ui.now));
            return;
        }
        if app.prefs.layout == 2 {
            return;
        }
        let group = self.group(app, self.page);
        let next = if step > 0 {
            Some(group.end).filter(|p| *p < self.count)
        } else {
            group.start.checked_sub(1)
        };
        if let Some(next) = next {
            self.go(ui, common, next);
            self.end = step < 0;
            let side = if self.right_to_left { -step } else { step };
            let page = ui.id("page");
            ui.slide(page, side);
        }
    }

    pub fn selects(&self) -> bool {
        self.selection.is_some()
    }

    pub fn save(&mut self, common: &mut Common) {
        let place = json!({"p": self.page, "rtl": self.right_to_left});
        let progress = match self.count {
            0 | 1 => 1.0,
            count => self.page as f32 / (count - 1) as f32,
        };
        common.save(place, progress);
    }

    // --- Pictures ---

    /// How a page in this place is to be drawn.
    fn look(&self, app: &App, ui: &Ui, r: Rect) -> Look {
        let colors = app.prefs.recolor && matches!(self.source, Source::Pages(_));
        Look {
            size: limited(ui.pixels(r)),
            colors: colors.then(|| (app.prefs.paper() & 0xffffff, app.prefs.ink() & 0xffffff)),
        }
    }

    /// Draws the pages in `wanted` at their size, the first ones first.
    fn render(&mut self, app: &App, ui: &Ui, wanted: &[(usize, Rect)]) {
        self.shown
            .retain(|page, _| wanted.iter().any(|w| w.0 == *page));
        self.texts
            .retain(|page, _| wanted.iter().any(|w| w.0 == *page));
        for (page, r) in wanted {
            // One is drawn while the next waits for its turn.
            if self.drawing.len() >= 2 {
                return;
            }
            let look = self.look(app, ui, *r);
            let have = self.shown.get(page).is_some_and(|s| s.look == look)
                || self.drawing.contains(&(*page, look));
            if have || self.errors.contains_key(page) {
                continue;
            }
            // Where a page of unknown size goes when it is on its own.
            let alone = self.sizes[*page].is_none() && app.prefs.layout == 0;
            let room = self.room(app, Paged::view(ui));
            let room = alone.then(|| (room, self.zoom, 1.0 / ui.pixel()));
            self.draw(*page, look, room);
        }
    }

    fn draw(&mut self, page: usize, look: Look, room: Option<(Point, f32, f32)>) {
        let run = self.run;
        self.drawing.push((page, look));
        let done = move |result: Result<(Picture, Option<[f32; 2]>)>| {
            Paged::reply(run, move |paged, _| {
                paged.drawing.retain(|d| *d != (page, look));
                match result {
                    Ok((picture, size)) => {
                        let mut look = look;
                        if room.is_some() {
                            look.size = (picture.width, picture.height);
                        }
                        paged.sizes[page] = size.or(paged.sizes[page]);
                        let picture = Arc::new(picture);
                        paged.shown.insert(page, Shown { picture, look });
                    }
                    Err(e) => {
                        let text = format!("Could not load page {}: {e}", page + 1);
                        paged.errors.insert(page, text);
                    }
                }
            });
        };
        match &self.source {
            Source::Pages(doc) => {
                doc.render(page, look, move |p| done(p.map(|p| (p, None))));
                if let std::collections::hash_map::Entry::Vacant(e) = self.texts.entry(page) {
                    e.insert(None);
                    doc.text(page, move |text| {
                        Paged::reply(run, move |paged, _| {
                            if let Some(slot) = paged.texts.get_mut(&page) {
                                *slot = text.ok();
                            }
                        });
                    });
                }
            }
            Source::Comic(comic) => {
                let comic = comic.clone();
                let known = self.sizes[page].is_some();
                jobs::run(Kind::Action, move || {
                    done(comic.page(page).and_then(|bytes| {
                        // The size decides how large it is wanted; the next
                        // pass asks again when this was not right.
                        let size = image::size(&bytes)?;
                        let size = [size.0 as f32, size.1 as f32];
                        let (w, h) = look.size;
                        let fit = match room {
                            _ if known => Fit::Exact(w, h),
                            Some((room, zoom, pixels)) => {
                                let scale = fitted((size[0], size[1]), room, zoom);
                                let whole = |v: f32| (v * scale * pixels).round().max(1.0);
                                let (w, h) = (whole(size[0]) as usize, whole(size[1]) as usize);
                                let (w, h) = limited((w, h));
                                Fit::Exact(w, h)
                            }
                            None => Fit::Within(w, h),
                        };
                        let picture = image::decode(&bytes, fit)?;
                        Ok((picture, Some(size)))
                    }));
                });
            }
        }
    }

    // --- Pointing at text ---

    fn text(&self, page: usize) -> Option<&(Vec<Line>, Vec<Link>)> {
        self.texts.get(&page)?.as_ref()
    }

    /// The letter nearest to a point on a page.
    fn spot(&self, page: usize, (x, y): Point) -> Option<Spot> {
        let lines = &self.text(page)?.0;
        let far = |l: &Line| {
            let [left, top, right, bottom] = l.rect;
            let down = (top - y).max(y - bottom).max(0.0);
            down * 4.0 + (left - x).max(x - right).max(0.0)
        };
        let (i, line) = lines
            .iter()
            .enumerate()
            .min_by(|a, b| far(a.1).total_cmp(&far(b.1)))?;
        let middles = line.edges.windows(2).map(|e| (e[0] + e[1]) / 2.0);
        Some((i, middles.take_while(|m| *m < x).count()))
    }

    fn word(&self, page: usize, (l, c): Spot) -> (Spot, Spot) {
        let Some(line) = self.text(page).and_then(|t| t.0.get(l)) else {
            return ((l, c), (l, c));
        };
        let letters: Vec<char> = line.text.chars().collect();
        let part = |c: &&char| c.is_alphanumeric() || "'’-".contains(**c);
        let c = c.min(letters.len());
        let before = letters[..c].iter().rev().take_while(part).count();
        let after = letters[c..].iter().take_while(part).count();
        ((l, c - before), (l, c + after))
    }

    /// What a selection covers, and its text.
    fn covered(&self, (page, from, to): (usize, Spot, Spot)) -> (Vec<Area>, String) {
        let Some((lines, _)) = self.text(page) else {
            return (vec![], String::new());
        };
        let mut areas = vec![];
        let mut texts = vec![];
        for (l, line) in lines.iter().enumerate().take(to.0 + 1).skip(from.0) {
            let last = line.edges.len() - 1;
            let a = if l == from.0 { from.1.min(last) } else { 0 };
            let b = if l == to.0 { to.1.min(last) } else { last };
            let [_, top, _, bottom] = line.rect;
            areas.push([line.edges[a], top, line.edges[b], bottom]);
            texts.push(line.text.chars().skip(a).take(b - a).collect::<String>());
        }
        (areas, texts.join(" "))
    }

    // --- Actions ---

    fn act(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common, what: Do) {
        ui.again();
        match what {
            Do::Device => {
                #[cfg(feature = "kobo")]
                app.device.open();
            }
            Do::Search => {
                let mut field = Field::new(&*self.query);
                field.select_all();
                common.sheet = Some(Sheet::Search(field));
                ui.focus_on(dialog_id("name"));
            }
            Do::Contents => {
                let at = self.entry(common).unwrap_or(0);
                open_list(ui, at as f32 * 48.0);
                common.sheet = Some(Sheet::Contents);
            }
            Do::Bookmark => {
                let page = self.page;
                let here = |m: &&Mark| m.bookmark && number(&m.pos, "p") == page;
                if let Some(id) = common.marks.iter().find(here).map(|m| m.id) {
                    let count = common.marks.len();
                    common.delete_mark(app, ui, id);
                    if common.marks.len() < count {
                        app.say("Bookmark removed");
                    }
                } else {
                    let place = json!({"p": page, "label": format!("Page {}", page + 1)});
                    common.add_mark(app, true, place, "", "");
                    app.say("Bookmarked");
                }
            }
            Do::Marks => {
                open_list(ui, 0.0);
                common.sheet = Some(Sheet::Marks);
            }
            Do::Settings => app.reading_settings(super::prefs::What::Pages),
            Do::RightToLeft => {
                self.right_to_left = !self.right_to_left;
                common.moved(ui);
            }
            _ => {}
        }
    }

    fn entry(&self, common: &Common) -> Option<usize> {
        common.toc.iter().rposition(|t| t.chapter <= self.page)
    }

    fn mark_selection(&mut self, app: &mut App, common: &mut Common, note: &str) {
        let (page, areas, text) = if let Some(selection) = self.selection.take() {
            let (areas, text) = self.covered(selection);
            (selection.0, areas, text)
        } else if let Some((page, _, area)) = self.region.take() {
            (
                page,
                vec![area],
                format!("Selected area on page {}", page + 1),
            )
        } else {
            return;
        };
        let place = json!({
            "p": page,
            "r": areas,
            "label": format!("Page {}", page + 1),
            "color": app.prefs.highlight,
        });
        common.add_mark(app, false, place, &text, note);
    }

    fn act_on_selection(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common, act: Act) {
        ui.again();
        let text = self
            .selection
            .map(|s| self.covered(s).1)
            .unwrap_or_default();
        match act {
            Act::Highlight => self.mark_selection(app, common, ""),
            Act::Note => {
                common.sheet = Some(Sheet::Note(None, Field::default()));
                return ui.focus_on(dialog_id("note"));
            }
            Act::Copy => {
                ui.system.copy(&text);
                app.say("Copied");
            }
            Act::LookUp => common.look_up(&text),
            Act::Clear => {}
        }
        self.selection = None;
        self.region = None;
    }

    // --- Search ---

    fn start_search(&mut self, q: String) {
        self.search += 1;
        self.query = q;
        self.hits.clear();
        self.hit = 0;
        if !self.query.is_empty() {
            let from = self.page;
            self.search_on(from, from);
        }
    }

    /// Looks through a few pages at a time, from the current page around to
    /// it again: matches show at once, and pages are still drawn meanwhile.
    fn search_on(&self, from: usize, start: usize) {
        const PAGES: usize = 16;
        let Source::Pages(doc) = &self.source else {
            return;
        };
        let end = if from < start { start } else { self.count };
        let count = PAGES.min(end - from);
        let (run, search) = (self.run, self.search);
        doc.search(&self.query, from, count, move |found| {
            Paged::reply(run, move |paged, app| {
                if paged.search != search {
                    return;
                }
                let found = found.unwrap_or_default();
                let first = paged.hits.is_empty() && !found.is_empty();
                let at = paged.hits.partition_point(|h| h.0 < from);
                if at <= paged.hit && !first {
                    paged.hit += found.len();
                }
                paged.hits.splice(at..at, found);
                paged.found |= first;
                let next = from + count;
                if next < end {
                    paged.search_on(next, start);
                } else if from >= start && start > 0 {
                    paged.search_on(0, start);
                } else if paged.hits.is_empty() {
                    app.say(format!("No matches for “{}”", paged.query));
                }
            });
        });
    }

    /// Shows a match, a third from the top when the page doesn't fit.
    fn show_hit(&mut self, app: &App, ui: &mut Ui, common: &mut Common, i: usize) {
        let Some((page, area)) = self.hits.get(i).copied() else {
            return;
        };
        self.hit = i;
        self.page = page;
        self.selection = None;
        self.region = None;
        let view = Paged::view(ui);
        let placed = self.place(app, view, page);
        if let Some((_, r)) = placed.pages.iter().find(|p| p.0 == page) {
            let scale = r.w / self.size_of(page)[0];
            let reach = Paged::reach(&placed, view);
            let (x, y) = (r.x + area[0] * scale, r.y + area[1] * scale);
            self.at.0 = (x - view.w / 3.0).clamp(0.0, reach.0);
            self.at.1 = (y - view.h / 3.0).clamp(0.0, reach.1);
            self.top = r.y;
        }
        (self.aim, self.speed, self.settle) = (None, (0.0, 0.0), false);
        common.moved(ui);
        ui.again();
    }

    // --- Keys ---

    /// False when the reader should close.
    fn keys(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) -> bool {
        let selected = self.selection.is_some() || self.region.is_some();
        if ui.pressed(Key::Escape) {
            ui.again();
            if !selected && self.hits.is_empty() {
                return false;
            }
            self.selection = None;
            self.region = None;
            self.hits.clear();
            self.search += 1;
        }
        if ui.pressed(Key::Char('q')) {
            return false;
        }
        let shift = ui.mods.shift;
        let pdf = matches!(self.source, Source::Pages(_));
        let mut step = 0;
        if ui.pressed(Key::Char(' ')) {
            step = if shift { -1 } else { 1 };
        }
        for key in [Key::PageDown, Key::Char('j'), Key::Down] {
            step += ui.pressed(key) as isize;
        }
        for key in [Key::PageUp, Key::Char('k'), Key::Up] {
            step -= ui.pressed(key) as isize;
        }
        let right = ui.pressed(Key::Right) || ui.pressed(Key::Char('l'));
        let sideways = right as isize - ui.pressed(Key::Left) as isize;
        step += if self.right_to_left {
            -sideways
        } else {
            sideways
        };
        if step != 0 {
            self.turn(app, ui, common, step);
        }
        if ui.pressed(Key::Home) {
            self.go(ui, common, 0);
        }
        if ui.pressed(Key::End) {
            self.go(ui, common, self.count - 1);
        }
        if ui.pressed(Key::Char('g')) {
            common.sheet = Some(Sheet::Page(Field::default()));
            ui.focus_on(dialog_id("name"));
        }
        let view = Paged::view(ui);
        let middle = (view.x + view.w / 2.0, view.y + view.h / 2.0);
        let larger = ui.pressed(Key::Char('=')) || ui.pressed(Key::Char('+'));
        if larger {
            self.zoom_by(app, view, 1.25, middle);
        }
        if ui.pressed(Key::Char('-')) {
            self.zoom_by(app, view, 0.8, middle);
        }
        if ui.pressed(Key::Char('0')) {
            self.zoom_by(app, view, 1.0 / self.zoom, middle);
        }
        let before = app.prefs.clone();
        if ui.pressed(Key::Char('w')) {
            app.prefs.set_fit(false);
        }
        if ui.pressed(Key::Char('p')) {
            app.prefs.set_fit(true);
        }
        if ui.pressed(Key::Char('d')) {
            app.prefs.layout = (app.prefs.layout + 1) % 3;
        }
        if pdf && ui.pressed(Key::Char('i')) {
            app.prefs.recolor = !app.prefs.recolor;
        }
        if app.prefs != before {
            app.prefs.save();
        }
        let keys = [
            ('/', Do::Search, pdf),
            ('t', Do::Contents, !common.toc.is_empty()),
            ('b', Do::Bookmark, true),
            ('m', Do::Marks, true),
            ('r', Do::RightToLeft, true),
            ('s', Do::Settings, true),
        ];
        for (key, what, _) in keys.iter().filter(|k| k.2) {
            if ui.pressed(Key::Char(*key)) {
                self.act(app, ui, common, *what);
            }
        }
        // Shift changes what the key types.
        let next = !self.hits.is_empty() && ui.pressed(Key::Char('n'));
        let last = !self.hits.is_empty() && ui.pressed(Key::Char('N'));
        if next || last {
            let count = self.hits.len();
            let by = if last || shift { count - 1 } else { 1 };
            self.show_hit(app, ui, common, (self.hit + by) % count);
        }
        if common.back.is_some() && ui.pressed(Key::Backspace) {
            self.return_back(ui, common);
        }
        if selected && ui.pressed(Key::Char('h')) {
            self.act_on_selection(app, ui, common, Act::Highlight);
        }
        if self.selection.is_some() && ui.pressed(Key::Char('c')) {
            self.act_on_selection(app, ui, common, Act::Copy);
        }
        if ui.pressed(Key::Tab) {
            common.chrome = !common.chrome;
        }
        if ui.pressed(Key::Char('?')) {
            app.keys = Some(vec![
                ("Space  →  PgDn  j", "Forward"),
                ("Shift+Space  ←  PgUp  k", "Back"),
                ("Home  End", "First / last page"),
                ("g", "Go to a page"),
                ("+  -  0", "Zoom in / out / reset"),
                ("w  p", "Fit width / whole page"),
                ("d", "Single page, spread, scroll"),
                ("r", "Right-to-left (manga)"),
                ("i", "Page colors: original or theme"),
                ("t", "Contents"),
                ("/  n  N", "Search, next / previous match"),
                ("b  m", "Bookmark / bookmarks and highlights"),
                ("Backspace", "Back to the page before a jump"),
                ("h  c", "Highlight / copy the selection"),
                ("s", "Reading settings"),
                ("Tab", "Show or hide the bars"),
                ("Esc  q", "Close"),
            ]);
            ui.again();
        }
        true
    }

    // --- Drawing ---

    /// Shows the page that `app.peek` leads to, and stays where it is.
    #[cfg(feature = "kobo")]
    pub fn peek(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) -> Option<bool> {
        let still = self.selection.is_none() && self.region.is_none() && !self.found;
        if app.prefs.layout == 2 || self.settle || !still || !common.is_bare() {
            return None;
        }
        let here = (self.page, self.at, self.top);
        let kept = (common.touched, common.since, common.save_at.take());
        self.turn(app, ui, common, app.peek);
        let turned = (self.page, self.at.1) != (here.0, here.1.1);
        self.peeking = true;
        let found = turned.then(|| {
            self.pass(app, ui, common);
            !ui.coming
        });
        self.peeking = false;
        (self.page, self.at, self.top) = here;
        (self.settle, self.end) = (false, false);
        (common.touched, common.since, common.save_at) = kept;
        found
    }

    /// False when the reader should close.
    pub fn pass(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) -> bool {
        if std::mem::take(&mut self.found) {
            // The first match on or after the page the search began at.
            let page = self.page;
            let at = self.hits.iter().position(|h| h.0 >= page).unwrap_or(0);
            self.back = Some(page);
            common.back = Some(format!("Back to page {}", page + 1));
            common.since = 0;
            self.show_hit(app, ui, common, at);
        }
        let layout = (app.prefs.layout, app.prefs.fits_page());
        let mut stay = self.keys(app, ui, common);
        let view = Paged::view(ui);
        self.settle |= layout != (app.prefs.layout, app.prefs.fits_page());

        let body = ui.id("body");
        let window = ui.window();
        let tap = ui.sense(body, window, TAP | PAN | WHEEL | PLAIN);
        let placed = self.place(app, view, self.page);
        self.wheeled(app, ui, common, view, &placed);
        if let Some(pinch) = ui.pinch().filter(|_| !common.sheet.is_some()) {
            self.zoom_by(app, view, pinch.factor, pinch.at);
            self.at = (self.at.0 - pinch.by.0, self.at.1 - pinch.by.1);
        }
        let placed = self.place(app, view, self.page);
        if app.prefs.layout == 2 && !self.settle {
            // Other pages turned out larger or smaller than thought.
            self.at.1 += placed.top(self.page) - self.top;
        }
        self.moves(ui, &placed, view);
        let mut on: Vec<(usize, Rect)> = placed
            .pages
            .iter()
            .map(|(i, r)| (*i, self.on_screen(*r, view)))
            .collect();
        let seen = |r: &Rect| r.bottom() > view.y && r.y < view.bottom();
        let from = on.partition_point(|p| p.1.bottom() <= view.y);
        let to = on.partition_point(|p| p.1.y < view.bottom()).max(from + 1);
        // The pages next to those on screen are drawn too, once those are.
        let mut wanted: Vec<(usize, Rect)> = vec![];
        if app.prefs.layout == 2 {
            wanted.extend(on.get(to));
            wanted.extend(from.checked_sub(1).and_then(|i| on.get(i)));
            on = on[from..to.min(on.len())].to_vec();
            let third = view.y + view.h / 3.0;
            let page = on.iter().find(|p| p.1.bottom() + GAP > third).or(on.last());
            if let Some((page, _)) = page
                && *page != self.page
            {
                self.page = *page;
                common.moved(ui);
            }
        } else {
            let group = self.group(app, self.page);
            let after = Some(group.end).filter(|p| *p < self.count);
            // A Kobo takes longer to draw a page than to turn it.
            let more = after.filter(|_| cfg!(feature = "kobo"));
            let more = more.map(|p| self.group(app, p).end);
            let more = more.filter(|p| *p < self.count);
            for next in [after, group.start.checked_sub(1), more] {
                let pages = next.map(|p| self.place(app, view, p).pages);
                wanted.extend(pages.unwrap_or_default());
            }
        }
        let first: Vec<(usize, Rect)> = on.iter().filter(|p| seen(&p.1)).copied().collect();
        self.top = placed.top(self.page);
        let ready = |(page, r): &(usize, Rect)| {
            let look = self.look(app, ui, *r);
            let shown = self.shown.get(page).is_some_and(|s| s.look == look);
            shown || self.errors.contains_key(page)
        };
        let ready = first.iter().all(ready);
        ui.coming |= !ready;
        if !self.peeking {
            wanted.splice(0..0, first);
            self.render(app, ui, &wanted);
        }

        let page = ui.id("page");
        ui.moving(page, view, |ui| {
            for (page, r) in &on {
                self.draw_page(app, ui, common, *page, *r);
            }
        });
        // Where they are seen, while they are on their way.
        let by = ui.shifted(page).0;
        on.iter_mut().for_each(|(_, r)| r.x += by);
        if tap.clicked {
            self.tap(app, ui, common, &on);
        }
        self.dragged(app, ui, common, &on, &placed, view);

        if !PAPER {
            common.status(app, ui, &self.status(app));
        }
        if common.chrome {
            stay &= self.bars(app, ui, common);
        }
        if self.selection.is_some() || self.region.is_some() {
            if common.sheet.is_none()
                && !ui.holds(body)
                && let Some(act) = common.selection_bar(ui, self.selection.is_some())
            {
                self.act_on_selection(app, ui, common, act);
            }
        } else if common.back_chip(ui) {
            self.return_back(ui, common);
        }
        let current = self.entry(common);
        let page = matches!(common.sheet, Some(Sheet::Page(_)));
        let Answers { go, text, note, .. } = common.sheets(app, ui, current);
        if let Some((page, ..)) = go {
            self.visit(ui, common, page);
        }
        match text {
            Some(text) if page => {
                if let Ok(page) = text.parse::<usize>() {
                    self.visit(ui, common, page.max(1) - 1);
                }
            }
            Some(text) => self.start_search(text),
            None => {}
        }
        if let Some(note) = note {
            self.mark_selection(app, common, &note);
        }
        if let Some(at) = common.save_at {
            if ui.now >= at {
                self.save(common);
            } else {
                ui.wake_at(at);
            }
        }
        stay
    }

    fn on_screen(&self, r: Rect, view: Rect) -> Rect {
        r.moved(view.x - self.at.0, view.y - self.at.1)
    }

    fn status(&self, app: &App) -> String {
        let group = self.group(app, self.page);
        let mut text = match self.sliding {
            Some(page) => format!("Page {}", page + 1),
            None if group.len() > 1 => format!("Page {}–{}", group.start + 1, group.end),
            None => format!("Page {}", self.page + 1),
        };
        text += &format!(" of {}", self.count);
        if self.zoom != 1.0 {
            text += &format!("  ·  {:.0}%", self.zoom * 100.0);
        }
        if !self.hits.is_empty() {
            text += &format!("  ·  Match {} of {}", self.hit + 1, self.hits.len());
        }
        text
    }

    fn draw_page(&mut self, app: &App, ui: &mut Ui, common: &Common, page: usize, r: Rect) {
        let r = ui.snap(r);
        if !ui.sees(r) {
            return;
        }
        if let Some(shown) = self.shown.get(&page) {
            ui.picture(r, 0.0, &shown.picture);
        } else {
            ui.fill(r, 0.0, blend(app.prefs.paper(), app.prefs.ink(), 0.08));
            let Some(error) = self.errors.get(&page) else {
                return ui.busy(r);
            };
            let place = r.center((r.w - 32.0).min(400.0), 90.0);
            ui.paragraph(place, error, Style::new(14.0), app.prefs.ink(), 3);
            let button = rect(
                place.x,
                place.y + 64.0,
                ui.button_width(None, "Retry"),
                40.0,
            );
            if ui.button(button, Kind_::Filled, None, "Retry") {
                self.errors.remove(&page);
                ui.again();
            }
            return;
        }
        let size = self.size_of(page);
        let (x, y) = (r.w / size[0], r.h / size[1]);
        let mut cover = |area: &Area, color: u32, alpha: f32| {
            let [left, top, right, bottom] = *area;
            let place = rect(
                left.min(right) * x,
                top.min(bottom) * y,
                (right - left).abs() * x,
                (bottom - top).abs() * y,
            );
            let color = color & 0xffffff | ((alpha * 255.0) as u32) << 24;
            ui.fill(place.moved(r.x, r.y), 0.0, color);
        };
        for mark in common
            .marks
            .iter()
            .filter(|m| !m.bookmark && number(&m.pos, "p") == page)
        {
            areas(mark)
                .iter()
                .for_each(|a| cover(a, color_of(mark), 0.4));
        }
        let from = self.hits.partition_point(|h| h.0 < page);
        for (i, (_, area)) in self
            .hits
            .iter()
            .enumerate()
            .skip(from)
            .take_while(|h| h.1.0 == page)
        {
            let color = if i == self.hit { URGENT } else { ACCENT };
            cover(area, color, 0.35);
        }
        if let Some(selection) = self.selection.filter(|s| s.0 == page) {
            self.covered(selection)
                .0
                .iter()
                .for_each(|a| cover(a, ACCENT, 0.45));
        }
        if let Some((_, _, area)) = self.region.filter(|a| a.0 == page) {
            cover(&area, ACCENT, 0.45);
        }
        if ui.listen {
            let text = self.text(page);
            let lines = text.map_or(&[][..], |t| &t.0);
            if lines.is_empty() && (text.is_some() || !matches!(self.source, Source::Pages(_))) {
                ui.say(r, &format!("Page {}", page + 1));
            }
            for line in lines {
                let [left, top, right, bottom] = line.rect;
                let place = rect(
                    r.x + left * x,
                    r.y + top * y,
                    (right - left) * x,
                    (bottom - top) * y,
                );
                ui.say(place, &line.text);
            }
        }
    }

    /// The page under a point, and the point in that page's units.
    fn under(&self, on: &[(usize, Rect)], at: Point) -> Option<(usize, Point)> {
        let (page, r) = on.iter().find(|p| p.1.has(at))?;
        let size = self.size_of(*page);
        let x = (at.0 - r.x) * size[0] / r.w;
        let y = (at.1 - r.y) * size[1] / r.h;
        Some((*page, (x, y)))
    }

    fn tap(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common, on: &[(usize, Rect)]) {
        ui.again();
        if self.selection.take().is_some() | self.region.take().is_some() {
            return;
        }
        let (at, clicks) = ui.clicks();
        let mut word = None;
        if let Some((page, (x, y))) = self.under(on, at) {
            if clicks == 2 && !ui.touch {
                let spot = self.spot(page, (x, y));
                let spots = spot.map(|s| self.word(page, s));
                word = spots.map(|(from, to)| (page, from, to));
            }
            let has = |a: &Area| x >= a[0] && x <= a[2] && y >= a[1] && y <= a[3];
            let marked =
                |m: &&Mark| !m.bookmark && number(&m.pos, "p") == page && areas(m).iter().any(has);
            if let Some(mark) = common.marks.iter().find(marked) {
                common.sheet = Some(Sheet::Mark(mark.id));
                return;
            }
            let link = self
                .text(page)
                .and_then(|t| t.1.iter().find(|l| has(&l.rect)));
            if let Some(link) = link {
                match link.page {
                    Some(page) => self.visit(ui, common, page),
                    None if link.url.starts_with("http") => ui.system.open(&link.url),
                    None => {}
                }
                return;
            }
        }
        let part = at.0 / ui.width;
        let forward = if self.right_to_left { -1 } else { 1 };
        if app.prefs.layout != 2 && part < 0.3 {
            self.turn(app, ui, common, -forward);
        } else if app.prefs.layout != 2 && part > 0.7 {
            self.turn(app, ui, common, forward);
        } else {
            common.chrome = !common.chrome;
            self.selection = word.filter(|w| w.1 < w.2);
        }
    }

    /// The wheel moves the page when it is larger than the view, and turns
    /// it otherwise; with Ctrl it zooms.
    fn wheeled(
        &mut self,
        app: &App,
        ui: &mut Ui,
        common: &mut Common,
        view: Rect,
        placed: &Placed,
    ) {
        let Some(by) = ui.wheel(ui.id("body")) else {
            return;
        };
        if ui.mods.ctrl {
            let around = ui.pointer.unwrap_or((view.w / 2.0, view.h / 2.0));
            self.zoom_by(app, view, 1.1f32.powf(by.1 / 53.0), around);
        } else if Paged::reach(placed, view) != (0.0, 0.0) {
            self.at = (self.at.0 - by.0, self.at.1 - by.1);
            (self.aim, self.speed) = (None, (0.0, 0.0));
        } else {
            self.wheel += by.1;
            if self.wheel.abs() >= 50.0 {
                let step = if self.wheel < 0.0 { 1 } else { -1 };
                self.wheel = 0.0;
                self.turn(app, ui, common, step);
            }
        }
    }

    /// A finger moves the page or, when all of it is on screen, turns it.
    /// The mouse selects text, as does a finger held still first.
    fn dragged(
        &mut self,
        app: &App,
        ui: &mut Ui,
        common: &mut Common,
        on: &[(usize, Rect)],
        placed: &Placed,
        view: Rect,
    ) {
        let body = ui.id("body");
        if !ui.holds(body) {
            self.anchor = None;
        }
        let Some(drag) = ui.drag(body) else {
            return;
        };
        ui.again();
        if drag.touch && !drag.held {
            if PAPER && !drag.done {
                // The page goes there at once, when the finger leaves.
                return;
            }
            let last = self.finger.unwrap_or(drag.start);
            self.finger = (!drag.done).then_some(drag.at);
            self.at.0 -= drag.at.0 - last.0;
            self.at.1 -= drag.at.1 - last.1;
            (self.aim, self.speed) = (None, (0.0, 0.0));
            if drag.done {
                let reach = Paged::reach(placed, view);
                let (x, y) = drag.speed;
                if reach.0 == 0.0 && app.prefs.layout != 2 && x.abs() > 200.0 && x.abs() > y.abs() {
                    let step = if (x < 0.0) != self.right_to_left {
                        1
                    } else {
                        -1
                    };
                    self.speed = (0.0, 0.0);
                    let group = self.group(app, self.page);
                    let next = if step > 0 {
                        group.end
                    } else {
                        group.start.wrapping_sub(1)
                    };
                    if next < self.count {
                        common.since += 1;
                        self.go(ui, common, next);
                    }
                } else if !PAPER {
                    self.speed = (-x, -y);
                }
            }
            return;
        }
        let Some((page, at)) = self.under(on, drag.at) else {
            return;
        };
        if self.anchor.is_none() && self.region.is_none_or(|r| r.0 != page) {
            let Some((page, start)) = self.under(on, drag.start) else {
                return;
            };
            self.selection = None;
            self.region = None;
            match self.spot(page, start) {
                Some(spot) => {
                    let word = if drag.held {
                        self.word(page, spot)
                    } else {
                        (spot, spot)
                    };
                    self.anchor = Some((page, word.0, word.1));
                }
                None => {
                    self.region = Some((page, start, [start.0, start.1, start.0, start.1]));
                }
            }
        }
        if let Some((_, start, area)) = self.region.as_mut().filter(|r| r.0 == page) {
            let (a, b) = (*start, at);
            *area = [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)];
        } else if let Some((p, from, to)) = self.anchor
            && p == page
            && let Some(spot) = self.spot(page, at)
        {
            let word = if drag.held {
                self.word(page, spot)
            } else {
                (spot, spot)
            };
            let range = (page, from.min(word.0), to.max(word.1));
            self.selection = (range.1 < range.2).then_some(range);
        }
    }

    /// False when the reader should close.
    fn bars(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) -> bool {
        let mut all = vec![];
        if PAPER {
            all.push((Do::Device, icons::LIGHT_MODE, "Light and Wi-Fi", false));
        }
        if matches!(self.source, Source::Pages(_)) {
            all.push((Do::Search, icons::SEARCH, "Search", false));
        }
        if !common.toc.is_empty() {
            all.push((Do::Contents, icons::TOC, "Contents", false));
        }
        let direction = icons::FORMAT_TEXTDIRECTION_R_TO_L;
        all.extend([
            (Do::Bookmark, icons::BOOKMARK_ADD, "Bookmark", false),
            (
                Do::Marks,
                icons::BOOKMARKS,
                "Highlights and bookmarks",
                false,
            ),
            (
                Do::RightToLeft,
                direction,
                "Right to left",
                self.right_to_left,
            ),
            (Do::Settings, icons::TUNE, "Page settings", false),
        ]);
        match common.top_bar(ui, &all) {
            Some(None) => return false,
            Some(Some(what)) => self.act(app, ui, common, what),
            None => {}
        }
        if self.count < 2 {
            return true;
        }
        let mut place = Common::bottom_bar(ui);
        let right = place.cut_right(170.0_f32.min(place.w * 0.45));
        let page = self.sliding.unwrap_or(self.page) + 1;
        let text = format!("Page {page} of {}", self.count);
        ui.label_at(right, &text, Style::new(12.0), DIM, Align::Center);
        let last = self.count - 1;
        // Right to left, the slider runs that way too.
        let turned = |page: usize| {
            if self.right_to_left {
                last - page
            } else {
                page
            }
        };
        let value = turned(self.sliding.unwrap_or(self.page)) as f32;
        let id = ui.id("slider");
        if let Some(page) = ui.slider(id, place, value, (0.0, last as f32), last) {
            self.sliding = Some(turned(page.round() as usize));
            ui.again();
        }
        if !ui.holds(id)
            && let Some(page) = self.sliding.take()
        {
            self.visit(ui, common, page);
        }
        true
    }
}

/// The parts of a page a highlight covers.
fn areas(mark: &Mark) -> Vec<Area> {
    serde_json::from_value(mark.pos["r"].clone()).unwrap_or_default()
}
