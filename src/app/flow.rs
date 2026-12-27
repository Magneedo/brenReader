//! Reads books and articles whose text flows: laid out here, as pages or as
//! one column per chapter.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Weak};

use serde_json::{Value, json};

use super::feeds::{ago, dialog_id, mark};
use super::prefs::{Prefs, What};
use super::reader::{
    Act, Answers, Common, Do, Match, Reader, Sheet, View, color_of, number, open_list,
};
use super::*;
use crate::book::{self, Book};
use crate::feeds::{self as core, Row};
use crate::image::{self, Fit};
use crate::library::{self, Mark};
use crate::markup::{self, Block, Chapter, Kind as BlockKind, Span};
use crate::sync;

/// A place in a chapter: block, and byte in its text.
type Loc = (usize, usize);

/// Where pictures and chapters come from.
enum Source {
    Book(Arc<Book>),
    Article(Arc<Chapter>),
    Nothing,
}

fn words<'a>(source: &'a Source, lens: &'a [usize]) -> sync::Text<'a> {
    match source {
        Source::Book(book) => book.text(),
        source => sync::Text {
            lens,
            firsts: &[],
            chapter: Box::new(move |_| match source {
                Source::Article(chapter) => Some(chapter.clone()),
                _ => None,
            }),
        },
    }
}

struct Article {
    rows: Vec<Row>,
    index: usize,
    url: String,
    full: bool,
    error: Option<String>,
}

/// Another chapter, still laid out.
struct Near {
    c: usize,
    chapter: Arc<Chapter>,
    /// The sizes of all its pictures are known.
    whole: bool,
    key: String,
    laid: Vec<Laid>,
    pages: Vec<Vec<Frag>>,
}

/// A laid-out block.
struct Laid {
    x: f32,
    /// Space above, unless it comes first.
    gap: f32,
    text: Option<Layout>,
    /// Size of what is not text.
    size: (f32, f32),
}

/// The part of a block shown at `y`, for text its lines from..to.
#[derive(Clone, Copy)]
struct Frag {
    b: usize,
    from: usize,
    to: usize,
    y: f32,
    h: f32,
}

pub struct Flow {
    /// Tells this reader from others when an answer arrives late.
    run: u32,
    source: Arc<Source>,
    article: Option<Article>,
    /// Bytes of text in each chapter, for progress.
    lens: Vec<usize>,
    c: usize,
    at: Loc,
    /// Opens this far into the chapter instead of at `at`.
    part: Option<f32>,
    chapter: Option<Arc<Chapter>>,

    /// What the layout was made for.
    key: String,
    laid: Vec<Laid>,
    pages: Vec<Vec<Frag>>,
    /// The chapter read before, or the one that comes next.
    near: Option<Near>,
    page: usize,
    /// Width of the text, height of a page and the space above it.
    width: f32,
    height: f32,
    top: f32,
    /// Sizes of the pictures seen so far; none for one that is broken.
    sizes: HashMap<String, Option<(f32, f32)>>,
    waiting: usize,
    restack: bool,

    /// Where the text begins on screen.
    origin: Point,
    /// Scrolling: move to `at` first, and how far it was when last looked at,
    /// and how far it can be.
    settle: bool,
    offset: f32,
    reach: f32,
    counted: f32,
    /// The opening position has been shown; before that it is not saved.
    placed: bool,

    selection: Option<(Loc, Loc)>,
    /// The word or letter a selection began at.
    anchor: Option<(Loc, Loc)>,
    /// A match just jumped to.
    flash: Option<(Loc, Loc)>,
    back: Option<(usize, Loc)>,
    wheel: f32,
    sliding: Option<f32>,
}

/// Bytes in `text` before a number of UTF-16 units, as places are saved.
fn bytes(text: &str, units: usize) -> usize {
    let mut left = units;
    for (at, c) in text.char_indices() {
        if left == 0 {
            return at;
        }
        left = left.saturating_sub(c.len_utf16());
    }
    text.len()
}

fn units(text: &str, at: usize) -> usize {
    text[..at.min(text.len())].encode_utf16().count()
}

/// Reading time at about 230 words a minute.
/// Where a screen back and one on lead in a column of `lines`, each with its
/// top and height, that has a margin above. The next screen begins with the
/// first line that was not all there; the one before ends with the last such
/// line above.
fn leads(lines: &[(f32, f32)], margin: f32, offset: f32, view: f32) -> (f32, f32) {
    let top = offset - margin;
    // What is higher than the window is seen in parts.
    let most = view * 0.9;
    let on = match lines.iter().find(|l| l.0 + l.1 > top + view + 0.5) {
        Some((y, _)) if *y > top + 1.0 => *y,
        Some(_) => top + most,
        None => f32::MAX,
    };
    let above = lines.iter().take_while(|l| l.0 < top - 0.5).last();
    let end = above.filter(|l| l.1 <= view).map_or(top, |l| l.0 + l.1);
    let back = match lines.iter().find(|l| l.0 >= end - view - 0.5) {
        _ if end + margin <= view + 0.5 => -margin,
        Some((y, _)) if *y < top - 1.0 => *y,
        _ => top - most,
    };
    ((back + margin).max(0.0), on + margin)
}

fn time(chars: f32) -> String {
    let minutes = (chars / 6.0 / 230.0).ceil() as usize;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// The text of a footnote starting at block `b`: up to the next element
/// another link can point at, if that is short.
fn note_at(chapter: &Chapter, b: usize) -> Option<String> {
    let mut parts: Vec<String> = vec![];
    let mut length = 0;
    for (i, block) in chapter.blocks.iter().enumerate().skip(b) {
        if parts.len() == 6 || i > b && chapter.anchors.values().any(|a| *a == i) {
            break;
        }
        if matches!(block.kind, BlockKind::Heading(_)) {
            return None;
        }
        let text = block.text();
        length += text.len();
        if length > 1500 {
            return None;
        }
        if !text.trim().is_empty() {
            parts.push(text.trim().into());
        }
    }
    Some(parts.join("\n\n")).filter(|t| t.chars().count() > 1)
}

fn picture(source: &Source, src: &str) -> anyhow::Result<Vec<u8>> {
    match source {
        Source::Book(book) => book.resource(src),
        _ => crate::library::image(src),
    }
}

impl Flow {
    fn new(source: Source, lens: Vec<usize>) -> Flow {
        static RUNS: AtomicU32 = AtomicU32::new(0);
        Flow {
            run: RUNS.fetch_add(1, Ordering::Relaxed),
            source: Arc::new(source),
            article: None,
            lens,
            c: 0,
            at: (0, 0),
            part: None,
            chapter: None,
            key: String::new(),
            laid: vec![],
            pages: vec![],
            near: None,
            page: 0,
            width: 0.0,
            height: 0.0,
            top: 0.0,
            sizes: HashMap::new(),
            waiting: 0,
            restack: false,
            origin: (0.0, 0.0),
            settle: false,
            offset: 0.0,
            reach: 0.0,
            counted: 0.0,
            placed: false,
            selection: None,
            anchor: None,
            flash: None,
            back: None,
            wheel: 0.0,
            sliding: None,
        }
    }

    pub fn book(book: Arc<Book>, place: &Value) -> Flow {
        let lens = book.outline.lens.clone();
        let c = number(place, "c").min(lens.len().max(1) - 1);
        let mut flow = Flow::new(Source::Book(book), lens);
        flow.open(c, (0, 0));
        flow.at = flow.loc(place, "b", "o");
        flow
    }

    pub fn article(app: &mut App, rows: Vec<Row>, index: usize) -> Option<Reader> {
        let row = rows.get(index)?;
        let common = Common::new(format!("a{}", row.id), row.title.clone(), vec![]);
        let mut flow = Flow::new(Source::Nothing, vec![]);
        flow.article = Some(Article {
            rows,
            index,
            url: String::new(),
            full: false,
            error: None,
        });
        flow.load(app, None);
        Some(Reader {
            common,
            view: View::Flow(Box::new(flow)),
        })
    }

    // --- Articles ---

    /// Reads the article, or its whole text from the site; None does what
    /// its feed is set to.
    fn load(&mut self, app: &mut App, full: Option<bool>) {
        let Some(article) = &mut self.article else {
            return;
        };
        let row = &article.rows[article.index];
        let (id, feed, asked) = (row.id, row.feed.clone(), full.is_some());
        app.runs += 1;
        self.run = app.runs | 1 << 31;
        // Pictures asked for until now answer to nobody.
        self.waiting = 0;
        let run = self.run;
        action(
            move || {
                let full = full.unwrap_or_else(|| core::is_full(&feed));
                core::article(id, full).map(|a| (a, full))
            },
            move |app, result| {
                let Some(mut reader) = app.reader.take() else {
                    return;
                };
                if let View::Flow(flow) = &mut reader.view
                    && flow.run == run
                {
                    match result {
                        Ok((article, full)) => {
                            flow.loaded(app, &mut reader.common, article, full, asked)
                        }
                        Err(e) => {
                            if let Some(article) = &mut flow.article {
                                article.error = Some(e.to_string());
                            }
                        }
                    }
                }
                app.reader = Some(reader);
            },
        );
    }

    fn loaded(
        &mut self,
        app: &mut App,
        common: &mut Common,
        new: core::Article,
        full: bool,
        asked: bool,
    ) {
        // Its other text is read on from where this one is left.
        let left = asked.then(|| self.save(app, common)).flatten();
        let place = left.unwrap_or(new.position);
        let Some(article) = &mut self.article else {
            return;
        };
        if let Some(e) = &new.error {
            app.say(format!("Full text: {e}"));
        }
        article.full = full && new.error.is_none();
        article.error = None;
        article.url = new.url;
        // The stored article is the truth; the row may be old.
        let unread = !new.row.read;
        article.rows[article.index] = new.row;
        let row = &mut article.rows[article.index];
        if unread && !asked {
            row.read = true;
            app.feeds.changed(row);
            mark(vec![row.id], Some(true), None);
        }
        // The heading and byline are part of the text, and scroll with it.
        let line = |kind, text: String, quote| Block {
            kind,
            quote,
            spans: vec![Span {
                text,
                ..Default::default()
            }],
            ..Default::default()
        };
        let by = [&row.feed_title, &row.author, &ago(row.published)];
        let by: Vec<&str> = by
            .iter()
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        let mut chapter = new.chapter;
        let head = [
            line(BlockKind::Heading(2), row.title.clone(), false),
            line(BlockKind::Text, by.join(" · "), true),
        ];
        chapter.blocks.splice(0..0, head);
        chapter.anchors.values_mut().for_each(|b| *b += 2);
        common.title = row.title.clone();
        self.lens = vec![chapter.text().len()];
        self.source = Arc::new(Source::Article(Arc::new(chapter)));
        self.sizes.clear();
        self.open(0, (0, 0));
        self.at = self.stopped(&place).unwrap_or_default();
        self.settle(&common.doc);
    }

    /// Where reading an article stopped, also when that was in another version
    /// of its text or on another device.
    fn stopped(&self, place: &Value) -> Option<Loc> {
        let far = match place.get("far") {
            Some(far) => far.clone(),
            None if place["q"].is_null() => return None,
            None => json!({"c": 0, "f": place["f"], "q": place["q"]}),
        };
        let here = self.loc(place, "b", "o");
        if place.get("far").is_none() && self.spot(here)["q"] == place["q"] {
            return Some(here);
        }
        let found = words(&self.source, &self.lens).find(&far, "")?;
        Some(self.loc(&found, "b", "o"))
    }

    fn step(&mut self, app: &mut App, common: &mut Common, by: isize) {
        self.save(app, common);
        let Some(article) = &mut self.article else {
            return;
        };
        let next = article.index.checked_add_signed(by);
        if next == Some(article.rows.len()) {
            article.rows.extend(app.feeds.after(&article.rows));
        }
        let Some(next) = next.filter(|n| *n < article.rows.len()) else {
            return app.say(match by > 0 {
                true => "No more articles in this list.",
                false => "This is the first article.",
            });
        };
        article.index = next;
        article.error = None;
        let row = &article.rows[next];
        let chrome = common.chrome;
        *common = Common::new(format!("a{}", row.id), row.title.clone(), vec![]);
        common.chrome = chrome;
        self.chapter = None;
        self.placed = false;
        self.back = None;
        self.load(app, None);
    }

    // --- Moving ---

    fn open(&mut self, c: usize, at: Loc) {
        if self.c != c || self.chapter.is_none() || self.article.is_some() {
            let last = self.chapter.take().map(|chapter| Near {
                c: self.c,
                chapter,
                whole: self.waiting == 0 && !self.restack,
                key: std::mem::take(&mut self.key),
                laid: std::mem::take(&mut self.laid),
                pages: std::mem::take(&mut self.pages),
            });
            let near = std::mem::replace(&mut self.near, last);
            let near = near.filter(|n| n.c == c && self.article.is_none());
            if let Some(near) = near {
                self.chapter = Some(near.chapter);
                (self.key, self.laid, self.pages) = (near.key, near.laid, near.pages);
                self.restack = !near.whole;
            } else {
                self.key.clear();
                self.chapter = match &*self.source {
                    Source::Book(book) => book.chapter(c),
                    Source::Article(chapter) => Some(chapter.clone()),
                    Source::Nothing => None,
                };
            }
        }
        (self.c, self.at, self.part) = (c, at, None);
        self.placed = false;
        self.settle = true;
        self.selection = None;
        self.flash = None;
    }

    fn go(&mut self, ui: &Ui, common: &mut Common, c: usize, at: Loc) {
        if c < self.lens.len() {
            self.open(c, at);
            common.moved(ui);
        }
    }

    /// Goes to a place, and offers the way back.
    fn jump(&mut self, ui: &Ui, common: &mut Common, c: usize, at: Loc) {
        if self.placed {
            self.back = Some((self.c, self.at));
            common.back = Some(match self.pages.len() {
                0 | 1 => "Back".into(),
                _ => format!("Back to page {}", self.page + 1),
            });
            common.since = 0;
            self.counted = self.offset;
        }
        self.go(ui, common, c, at);
    }

    fn return_back(&mut self, ui: &Ui, common: &mut Common) {
        common.back = None;
        if let Some((c, at)) = self.back.take() {
            self.go(ui, common, c, at);
        }
    }

    fn paged(&self, app: &App) -> bool {
        match self.article {
            Some(_) => app.prefs.article_pages,
            None => app.prefs.paged,
        }
    }

    /// Where a screen back and one on lead in the column.
    fn leads(&self, offset: f32, view: f32) -> (f32, f32) {
        let lines = self.frags().iter().flat_map(|f| {
            let text = self.laid[f.b].text.as_ref();
            let lines = text.map_or(&[][..], |t| &t.lines[f.from..f.to]);
            let start = lines.first().map_or(0.0, |l| l.top);
            let lines = lines.iter().map(move |l| (f.y + l.top - start, l.height));
            lines.chain(text.is_none().then_some((f.y, f.h)))
        });
        leads(&lines.collect::<Vec<_>>(), self.top, offset, view)
    }

    fn turn(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common, step: isize) {
        common.since += 1;
        self.part = None;
        let paged = self.paged(app);
        if paged {
            let next = self.page.checked_add_signed(step);
            if let Some(next) = next.filter(|n| *n < self.pages.len()) {
                self.page = next;
                self.at = self.start(next);
                self.selection = None;
                self.flash = None;
                common.moved(ui);
                let page = ui.id("page");
                ui.slide(page, step);
                return;
            }
        } else {
            let list = ui.id("flow");
            let (back, on) = self.leads(ui.goal(list), Common::body(ui).h);
            if ui.glide_to(list, if step < 0 { back } else { on }) {
                return;
            }
        }
        match self.c.checked_add_signed(step) {
            Some(c) if c < self.lens.len() => {
                self.go(ui, common, c, (0, 0));
                self.part = (step < 0).then_some(0.999999);
                if paged {
                    let page = ui.id("page");
                    ui.slide(page, step);
                }
            }
            _ if step > 0 && self.article.is_some() => self.step(app, common, 1),
            _ => {}
        }
    }

    // --- Layout ---

    /// Lays the chapter out again when anything about it has changed.
    fn lay(&mut self, app: &mut App, ui: &mut Ui) {
        let Some(chapter) = self.chapter.clone() else {
            return;
        };
        let prefs = &app.prefs;
        let body = Common::body(ui);
        let paged = self.paged(app);
        let family = prefs.family(ui);
        let key = format!(
            "{} {} {} {} {} {} {} {} {} {:x} {}",
            body.w,
            body.h,
            prefs.size,
            prefs.line_height,
            prefs.margin,
            prefs.justify,
            paged,
            ui.pixel(),
            family,
            prefs.ink(),
            ui.fonts.family,
        );
        if key != self.key {
            self.key = key;
            self.width = (body.w - 2.0 * prefs.margin).clamp(80.0, 760.0);
            self.top = prefs.margin.min(32.0) + 8.0;
            self.height = body.h - 2.0 * self.top;
            self.laid = chapter
                .blocks
                .iter()
                .map(|b| self.lay_block(prefs, family, ui, b))
                .collect();
            self.find_sizes(&chapter);
            self.stack(app, ui);
            self.settle = true;
        } else if self.restack {
            let before = self.y_of(self.at);
            self.stack(app, ui);
            if !self.settle && !paged {
                // What is read stays where it is.
                let list = ui.id("flow");
                ui.set_offset(list, ui.offset(list) + self.y_of(self.at) - before);
                self.offset = ui.offset(list);
            }
        } else if !(self.settle && paged) {
            return;
        }
        if paged {
            let count = self.pages.len();
            self.page = match self.part {
                Some(part) => (part * count as f32) as usize,
                None => self.page_of(self.at),
            };
            self.page = self.page.min(count.max(1) - 1);
            if self.part.is_some() {
                self.at = self.start(self.page);
            }
            if self.waiting == 0 {
                self.part = None;
            }
            (self.settle, self.placed) = (false, true);
        }
    }

    fn lay_block(&self, prefs: &Prefs, family: u8, ui: &mut Ui, block: &Block) -> Laid {
        let em = prefs.size;
        let x = (block.indent as f32 * em * 1.4).min(self.width / 3.0);
        let (mut size, mut gap, mut height) = (em, 0.7 * em, prefs.line_height);
        let mut align = Align::Left;
        let mut heading = false;
        match block.kind {
            BlockKind::Heading(level) => {
                size *= [1.6, 1.4, 1.2, 1.05, 1.0, 1.0][(level as usize).clamp(1, 6) - 1];
                (gap, height, heading) = (1.4 * em, 1.25, true);
            }
            BlockKind::Text if prefs.justify => align = Align::Justify,
            BlockKind::Text | BlockKind::Code => {}
            BlockKind::Image => {
                let size = self.sizes.get(&block.src).copied().flatten();
                return Laid {
                    x,
                    gap,
                    text: None,
                    size: self.fitted(size),
                };
            }
            BlockKind::Rule => {
                return Laid {
                    x,
                    gap,
                    text: None,
                    size: (self.width, em),
                };
            }
        }
        let mut text = String::new();
        let mut runs = vec![];
        for span in &block.spans {
            text.push_str(&span.text);
            let has = |bit: u8| span.style & bit != 0;
            let code = has(markup::CODE) || block.kind == BlockKind::Code;
            let small = has(markup::SUP) || has(markup::SUB);
            let style = Style {
                family: if code { MONO } else { family },
                bold: heading || has(markup::BOLD),
                italic: block.quote != has(markup::ITALIC),
                size: size * if code { 0.9 } else { 1.0 } * if small { 0.75 } else { 1.0 },
            };
            let color = if block.quote {
                prefs.dim()
            } else {
                prefs.ink()
            };
            let rise = match (has(markup::SUP), has(markup::SUB)) {
                (true, _) => size * 0.35,
                (_, true) => size * -0.15,
                _ => 0.0,
            };
            runs.push(Run {
                rise,
                underline: span.link.is_some() || has(markup::UNDERLINE),
                strike: has(markup::STRIKE),
                ..Run::new(text.len(), style, color)
            });
        }
        let shape = Shape {
            align,
            line_height: height,
            ..Shape::new(self.width - x)
        };
        Laid {
            x,
            gap,
            text: Some(ui.fonts.layout(&text, &runs, shape)),
            size: (0.0, 0.0),
        }
    }

    /// The size a picture is shown at.
    fn fitted(&self, size: Option<(f32, f32)>) -> (f32, f32) {
        let Some((w, h)) = size else {
            return (0.0, 0.0);
        };
        let scale = (self.width / w).min(self.height / h).min(1.0);
        (w * scale, h * scale)
    }

    /// Looks up how large the chapter's pictures are, in the background.
    fn find_sizes(&mut self, chapter: &Chapter) {
        let pictures = chapter.blocks.iter().filter(|b| b.kind == BlockKind::Image);
        let mut missing: Vec<String> = pictures
            .map(|b| b.src.clone())
            .filter(|src| !self.sizes.contains_key(src))
            .collect();
        missing.dedup();
        for src in &missing {
            self.sizes.insert(src.clone(), None);
        }
        self.waiting += missing.len();
        let run = self.run;
        // A few at a time: those of an article come from the web.
        for part in 0..missing.len().min(3) {
            let mine: Vec<String> = missing.iter().skip(part).step_by(3).cloned().collect();
            let source: Weak<Source> = Arc::downgrade(&self.source);
            jobs::run(Kind::Picture, move || {
                for src in mine {
                    let Some(source) = source.upgrade() else {
                        return;
                    };
                    let size = picture(&source, &src).and_then(|bytes| image::size(&bytes));
                    drop(source);
                    jobs::reply(move |app: &mut App| {
                        if let Some(View::Flow(flow)) = app.reader.as_mut().map(|r| &mut r.view)
                            && flow.run == run
                        {
                            let size = size.ok().map(|s| (s.0 as f32, s.1 as f32));
                            flow.waiting = flow.waiting.saturating_sub(1);
                            flow.restack |= size.is_some() || flow.waiting == 0;
                            flow.sizes.insert(src, size);
                        }
                    });
                }
            });
        }
    }

    /// Puts the blocks below each other, on pages or in one long column.
    fn stack(&mut self, app: &App, _ui: &Ui) {
        self.restack = false;
        let Some(chapter) = &self.chapter else { return };
        let room = if self.paged(app) {
            self.height
        } else {
            f32::INFINITY
        };
        let em = app.prefs.size;
        let mut pages = vec![];
        let mut page: Vec<Frag> = vec![];
        let mut y = 0.0;
        for (b, block) in chapter.blocks.iter().enumerate() {
            if block.kind == BlockKind::Image {
                self.laid[b].size = self.fitted(self.sizes.get(&block.src).copied().flatten());
            }
            let laid = &self.laid[b];
            if !page.is_empty() {
                y += laid.gap;
            }
            let Some(text) = &laid.text else {
                let h = laid.size.1;
                if !page.is_empty() && y + h > room {
                    pages.push(std::mem::take(&mut page));
                    y = 0.0;
                }
                page.push(Frag {
                    b,
                    from: 0,
                    to: 0,
                    y,
                    h,
                });
                y += h;
                continue;
            };
            // A heading keeps some of the text it is for below it.
            let first = text.lines.first().map_or(0.0, |l| l.height);
            let need = match block.kind {
                BlockKind::Heading(_) => text.height + em * (0.7 + 3.0 * app.prefs.line_height),
                _ => first,
            };
            if !page.is_empty() && y + need > room + 0.5 {
                pages.push(std::mem::take(&mut page));
                y = 0.0;
            }
            let mut from = 0;
            while from < text.lines.len() {
                let start = text.lines[from].top;
                let fits = |l: &text::Line| y + l.top + l.height - start <= room + 0.5;
                let to = from + text.lines[from..].iter().take_while(|l| fits(l)).count();
                // At least a line on every page, however low the window is.
                let to = to.max(from + page.is_empty() as usize);
                if to > from {
                    let last = &text.lines[to - 1];
                    let h = last.top + last.height - start;
                    page.push(Frag { b, from, to, y, h });
                    y += h;
                }
                from = to;
                if from < text.lines.len() {
                    pages.push(std::mem::take(&mut page));
                    y = 0.0;
                }
            }
        }
        if !page.is_empty() || pages.is_empty() {
            pages.push(page);
        }
        self.pages = pages;
        self.page = self.page.min(self.pages.len() - 1);
    }

    fn frags(&self) -> &[Frag] {
        self.pages.get(self.page).map_or(&[], |p| p)
    }

    fn start_of(&self, f: &Frag) -> Loc {
        let text = self.laid[f.b].text.as_ref();
        (f.b, text.map_or(0, |t| t.lines[f.from].from))
    }

    /// Where a page begins.
    fn start(&self, page: usize) -> Loc {
        let first = self.pages.get(page).and_then(|p| p.first());
        first.map_or((0, 0), |f| self.start_of(f))
    }

    fn page_of(&self, at: Loc) -> usize {
        let found = |p: &Vec<Frag>| p.first().is_none_or(|f| self.start_of(f) <= at);
        self.pages.partition_point(found).max(1) - 1
    }

    /// How far down the column a place is.
    fn y_of(&self, (b, o): Loc) -> f32 {
        let frags = self.frags();
        let i = frags.partition_point(|f| f.b < b);
        let Some(f) = frags.get(i).or(frags.last()) else {
            return 0.0;
        };
        let text = self.laid[f.b].text.as_ref().filter(|_| f.b == b);
        f.y + text.map_or(0.0, |t| t.cursor(o).1)
    }

    // --- Pointing at text ---

    fn text(&self, b: usize) -> String {
        let chapter = self.chapter.as_ref();
        chapter
            .and_then(|c| c.blocks.get(b))
            .map_or(String::new(), Block::text)
    }

    /// A saved place in this chapter.
    fn loc(&self, place: &Value, block: &str, offset: &str) -> Loc {
        let b = number(place, block);
        (b, bytes(&self.text(b), number(place, offset)))
    }

    /// The place nearest to a point.
    fn hit(&self, at: Point) -> Option<Loc> {
        let (x, y) = (at.0 - self.origin.0, at.1 - self.origin.1);
        let frags = self.frags();
        let i = frags.partition_point(|f| f.y <= y).max(1) - 1;
        let f = frags.get(i)?;
        let laid = &self.laid[f.b];
        let Some(text) = &laid.text else {
            return Some((f.b, 0));
        };
        let inside = (y - f.y).clamp(0.0, f.h - 0.5);
        Some((f.b, text.at(x - laid.x, inside + text.lines[f.from].top)))
    }

    /// The boxes on screen that cover a range.
    fn boxes(&self, (from, to): (Loc, Loc)) -> Vec<Rect> {
        let mut out = vec![];
        let frags = self.frags();
        let first = frags.partition_point(|f| f.b < from.0);
        for f in frags[first..].iter().take_while(|f| f.b <= to.0) {
            let laid = &self.laid[f.b];
            let Some(text) = &laid.text else { continue };
            let a = if f.b == from.0 { from.1 } else { 0 };
            let b = if f.b == to.0 { to.1 } else { usize::MAX };
            let start = text.lines[f.from].top;
            // Only what this page shows of the block.
            let a = a.max(text.lines[f.from].from);
            let b = b.min(text.lines[f.to - 1].to);
            if a < b {
                out.extend(text.boxes(a, b).iter().map(|r| {
                    let x = self.origin.0 + laid.x + r[0];
                    rect(x, self.origin.1 + f.y + r[1] - start, r[2], r[3])
                }));
            }
        }
        out
    }

    fn word(&self, (b, o): Loc) -> (Loc, Loc) {
        let text = self.text(b);
        let o = o.min(text.len());
        // Scripts without spaces: one letter is as good as a word.
        let part = |c: &char| c.is_alphanumeric() && (*c as u32) < 0x2e80 || "'’-".contains(*c);
        let before = text[..o].chars().rev().take_while(part);
        let after = text[o..].chars().take_while(part);
        let from = o - before.map(char::len_utf8).sum::<usize>();
        let mut to = o + after.map(char::len_utf8).sum::<usize>();
        if from == to {
            to += text[to..].chars().next().map_or(0, char::len_utf8);
        }
        ((b, from), (b, to))
    }

    fn range(&self, mark: &Mark) -> Option<(Loc, Loc)> {
        let here = !mark.bookmark && number(&mark.pos, "c") == self.c;
        here.then(|| {
            (
                self.loc(&mark.pos, "b", "o"),
                self.loc(&mark.pos, "eb", "eo"),
            )
        })
    }

    fn selected(&self) -> String {
        let Some((from, to)) = self.selection else {
            return String::new();
        };
        let parts = (from.0..=to.0).map(|b| {
            let text = self.text(b);
            let end = if b == to.0 {
                to.1.min(text.len())
            } else {
                text.len()
            };
            let start = if b == from.0 { from.1.min(end) } else { 0 };
            text[start..end].to_string()
        });
        let parts: Vec<String> = parts.filter(|t| !t.is_empty()).collect();
        parts.join("\n")
    }

    /// The link at a place, and its text.
    fn link(&self, (b, o): Loc) -> Option<(String, String)> {
        let block = self.chapter.as_ref()?.blocks.get(b)?;
        let mut end = 0;
        let span = block.spans.iter().find(|s| {
            end += s.text.len();
            o < end
        })?;
        Some((span.link.clone()?, span.text.clone()))
    }

    fn follow(&mut self, ui: &mut Ui, common: &mut Common, link: &str, label: &str) {
        if !link.starts_with('#') {
            return ui.system.open(link);
        }
        let target = match &*self.source {
            Source::Book(book) => book.target(link),
            Source::Article(chapter) => {
                let anchor = link.split_once(':').map_or("", |l| l.1);
                Some((0, chapter.anchors.get(anchor).copied().unwrap_or(0)))
            }
            Source::Nothing => None,
        };
        let Some((c, b)) = target else { return };
        // A link like "12" or "*" to a short passage is a footnote.
        if label.trim().chars().count() <= 6 {
            let chapter = match &*self.source {
                Source::Book(book) => book.chapter(c),
                Source::Article(chapter) => Some(chapter.clone()),
                Source::Nothing => None,
            };
            if let Some(note) = chapter.and_then(|c| note_at(&c, b)) {
                common.sheet = Some(Sheet::Footnote(note, (c, b)));
                return ui.again();
            }
        }
        self.jump(ui, common, c, (b, 0));
    }

    // --- What it says about the place ---

    fn total(&self) -> f32 {
        self.lens.iter().sum::<usize>().max(1) as f32
    }

    /// How far through the chapter.
    fn part_read(&self) -> f32 {
        if self.pages.len() > 1 {
            return self.page as f32 / self.pages.len() as f32;
        }
        match self.settle || self.reach <= 0.0 {
            true => 1.0,
            false => (self.offset / self.reach).clamp(0.0, 1.0),
        }
    }

    fn progress(&self, app: &App) -> f32 {
        let before: usize = self.lens.iter().take(self.c).sum();
        let shown = match self.paged(app) {
            true => (self.page + 1) as f32 / self.pages.len().max(1) as f32,
            false => self.part_read(),
        };
        let len = self.lens.get(self.c).copied().unwrap_or(0) as f32;
        ((before as f32 + shown * len) / self.total()).clamp(0.0, 1.0)
    }

    /// The entry of the contents being read.
    fn entry(&self, common: &Common) -> Option<usize> {
        let before = |t: &book::Toc| (t.chapter, t.block) <= (self.c, self.at.0);
        common.toc.iter().rposition(before)
    }

    fn title(&self, common: &Common) -> String {
        match self.entry(common) {
            Some(i) => common.toc[i].title.clone(),
            None if self.lens.len() > 1 => format!("Part {}", self.c + 1),
            None => common.title.clone(),
        }
    }

    fn status(&self, app: &App, common: &Common) -> String {
        let one = self.lens.len() < 2;
        let mut parts = vec![];
        if !one {
            parts.push(self.title(common));
        }
        let mut read = self.part_read();
        if self.paged(app) {
            read = self.page as f32 / self.pages.len().max(1) as f32;
            parts.push(format!("Page {} of {}", self.page + 1, self.pages.len()));
        }
        let len = self.lens.get(self.c).copied().unwrap_or(0) as f32;
        let left = ((1.0 - read) * len / 6.0 / 230.0).ceil();
        if left > 0.0 {
            let what = if one { "" } else { " in chapter" };
            parts.push(format!("{left} min left{what}"));
        }
        parts.push(format!("{:.0}%", self.progress(app) * 100.0));
        parts.join("  ·  ")
    }

    /// A place as it is kept, with what other programs find it by.
    fn spot(&self, (b, at): Loc) -> Value {
        let o = units(&self.text(b), at);
        let mut place = match &self.chapter {
            Some(chapter) => words(&self.source, &self.lens).spot(chapter, self.c, b, o),
            None => json!({}),
        };
        for (name, value) in [("c", self.c), ("b", b), ("o", o)] {
            place[name] = value.into();
        }
        place
    }

    /// Takes over marks that other devices made.
    pub fn settle(&self, doc: &str) {
        let (source, lens) = (self.source.clone(), self.lens.clone());
        let doc = doc.to_string();
        let article = doc.clone();
        action(
            move || {
                let _ = sync::settle(&doc, &words(&source, &lens));
                (library::marks(Some(&doc)).unwrap_or_default(), doc)
            },
            |app, (marks, doc)| {
                if let Some(r) = app.reader.as_mut().filter(|r| r.common.doc == doc) {
                    r.common.marks = marks;
                }
            },
        );
        // An article nobody read on in goes where it was left. Asked for after
        // the places that are still being kept.
        write(
            move || (crate::feeds::position(&article), article),
            |app, (place, doc)| {
                if let Some(r) = app.reader.as_mut().filter(|r| r.common.doc == doc)
                    && r.is_idle()
                    && let View::Flow(flow) = &mut r.view
                    && let Some(at) = flow.stopped(&place).filter(|at| *at != flow.at)
                {
                    (flow.at, flow.part, flow.settle) = (at, None, true);
                    flow.flash = None;
                }
            },
        );
    }

    pub fn selects(&self) -> bool {
        self.selection.is_some() || self.anchor.is_some()
    }

    pub fn save(&mut self, app: &App, common: &mut Common) -> Option<Value> {
        self.placed
            .then(|| common.save(self.spot(self.at), self.progress(app)))?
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
                common.sheet = Some(Sheet::Search(Field::default()));
                ui.focus_on(dialog_id("name"));
            }
            Do::Contents => {
                let at = self.entry(common).unwrap_or(0);
                open_list(ui, at as f32 * 48.0);
                common.sheet = Some(Sheet::Contents);
            }
            Do::Bookmark => self.bookmark(app, ui, common),
            Do::Marks => {
                open_list(ui, 0.0);
                common.sheet = Some(Sheet::Marks);
            }
            Do::Settings => {
                let feed = self.article.as_ref().map(|a| a.rows[a.index].feed.clone());
                app.reading_settings(match feed {
                    Some(feed) => {
                        let full = core::is_full(&feed);
                        What::Articles(Some((feed, full)))
                    }
                    None => What::Books,
                });
            }
            Do::Previous => self.step(app, common, -1),
            Do::Next => self.step(app, common, 1),
            Do::Star => {
                if let Some(article) = &mut self.article {
                    let row = &mut article.rows[article.index];
                    row.starred = !row.starred;
                    app.feeds.changed(row);
                    mark(vec![row.id], None, Some(row.starred));
                }
            }
            Do::Full => {
                let full = self.article.as_ref().is_some_and(|a| a.full);
                self.load(app, Some(!full));
            }
            Do::Browser => {
                let article = self.article.as_ref().filter(|a| !a.url.is_empty());
                if let Some(article) = article {
                    ui.system.open(&article.url);
                }
            }
            Do::CopyLink => {
                let article = self.article.as_ref().filter(|a| !a.url.is_empty());
                if let Some(article) = article {
                    ui.system.copy(&article.url);
                    app.say("Link copied");
                }
            }
            Do::RightToLeft | Do::Unread => {}
        }
    }

    fn keep_unread(&mut self, app: &mut App) {
        if let Some(article) = &mut self.article {
            let row = &mut article.rows[article.index];
            row.read = false;
            app.feeds.changed(row);
            mark(vec![row.id], Some(false), None);
        }
    }

    fn bookmark(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) {
        let here = |m: &&Mark| {
            m.bookmark && number(&m.pos, "c") == self.c && number(&m.pos, "b") == self.at.0
        };
        if let Some(id) = common.marks.iter().find(here).map(|m| m.id) {
            let count = common.marks.len();
            common.delete_mark(app, ui, id);
            if common.marks.len() < count {
                app.say("Bookmark removed");
            }
            return;
        }
        let text = self.text(self.at.0);
        let at = self.at.1.min(text.len());
        let label = format!(
            "{} · {:.0}%",
            self.title(common),
            self.progress(app) * 100.0
        );
        let mut place = self.spot((self.at.0, at));
        place["label"] = label.into();
        let text: String = text[at..].chars().take(120).collect();
        common.add_mark(app, true, place, &text, "");
        app.say("Bookmarked");
    }

    fn highlight(&mut self, app: &mut App, common: &mut Common, note: &str) {
        let Some((from, to)) = self.selection.take() else {
            return;
        };
        self.selection = Some((from, to));
        let text = self.selected();
        self.selection = None;
        let mut place = self.spot(from);
        place["eb"] = to.0.into();
        place["eo"] = units(&self.text(to.0), to.1).into();
        place["label"] = self.title(common).into();
        place["color"] = app.prefs.highlight.clone().into();
        common.add_mark(app, false, place, &text, note);
    }

    fn act_on_selection(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common, act: Act) {
        ui.again();
        match act {
            Act::Highlight => self.highlight(app, common, ""),
            Act::Note => {
                common.sheet = Some(Sheet::Note(None, Field::default()));
                return ui.focus_on(dialog_id("note"));
            }
            Act::Copy => {
                ui.system.copy(&self.selected());
                app.say("Copied");
            }
            Act::LookUp => common.look_up(&self.selected()),
            Act::Clear => {}
        }
        self.selection = None;
    }

    fn search(&mut self, ui: &mut Ui, common: &mut Common, q: String) {
        if q.is_empty() {
            return;
        }
        let (source, run) = (self.source.clone(), self.run);
        open_list(ui, 0.0);
        common.sheet = None;
        action(
            move || {
                let hits = match &*source {
                    Source::Book(book) => book.search(&q),
                    Source::Article(chapter) => {
                        let mut hits = vec![];
                        book::find(chapter, 0, &q.to_lowercase(), &mut hits);
                        hits
                    }
                    Source::Nothing => vec![],
                };
                let found = hits.into_iter().map(|h| Match {
                    place: (h.chapter, h.block, h.offset, h.len),
                    text: h.text,
                });
                (q, found.collect())
            },
            move |app, (q, found): (String, Vec<Match>)| {
                if let Some(reader) = &mut app.reader
                    && matches!(&reader.view, View::Flow(flow) if flow.run == run)
                {
                    reader.common.sheet = Some(Sheet::Matches(q, found));
                }
            },
        );
    }

    /// False when the reader should close.
    fn keys(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) -> bool {
        if self.article.is_some() {
            let own = [
                ('n', Do::Next),
                ('p', Do::Previous),
                ('f', Do::Full),
                ('o', Do::Browser),
                ('a', Do::Star),
                ('y', Do::CopyLink),
            ];
            for (key, what) in own {
                if ui.pressed(Key::Char(key)) {
                    self.act(app, ui, common, what);
                }
            }
            if ui.pressed(Key::Char('u')) {
                self.keep_unread(app);
                return false;
            }
        }
        if ui.pressed(Key::Char('q')) {
            return false;
        }
        if ui.pressed(Key::Escape) {
            ui.again();
            return self.selection.take().is_some();
        }
        if self.chapter.is_none() {
            return true;
        }
        let paged = self.paged(app);
        let shift = ui.mods.shift;
        let mut step = 0;
        if ui.pressed(Key::Char(' ')) {
            step = if shift { -1 } else { 1 };
        }
        for key in [Key::Right, Key::PageDown, Key::Char('j'), Key::Char('l')] {
            step += ui.pressed(key) as isize;
        }
        for key in [Key::Left, Key::PageUp, Key::Char('k')] {
            step -= ui.pressed(key) as isize;
        }
        let line = ui.pressed(Key::Down) as isize - ui.pressed(Key::Up) as isize;
        if line != 0 && !paged {
            let list = ui.id("flow");
            ui.glide_to(list, ui.offset(list) + 60.0 * line as f32);
        } else if line != 0 {
            step = line;
        }
        if step != 0 {
            self.turn(app, ui, common, step);
        }
        let chapter = ui.pressed(Key::Char(']')) as isize - ui.pressed(Key::Char('[')) as isize;
        if chapter != 0
            && let Some(c) = self.c.checked_add_signed(chapter)
        {
            self.go(ui, common, c, (0, 0));
        }
        if ui.pressed(Key::Home) {
            self.go(ui, common, self.c, (0, 0));
        }
        if ui.pressed(Key::End) {
            self.go(ui, common, self.c, (0, 0));
            self.part = Some(0.999999);
        }
        let keys = [
            ('/', Do::Search),
            ('b', Do::Bookmark),
            ('m', Do::Marks),
            ('s', Do::Settings),
        ];
        for (key, what) in keys {
            if ui.pressed(Key::Char(key)) {
                self.act(app, ui, common, what);
            }
        }
        if ui.pressed(Key::Char('t')) && !common.toc.is_empty() {
            self.act(app, ui, common, Do::Contents);
        }
        if common.back.is_some() && ui.pressed(Key::Backspace) {
            self.return_back(ui, common);
        }
        if self.selection.is_some() {
            for (key, act) in [('h', Act::Highlight), ('c', Act::Copy)] {
                if ui.pressed(Key::Char(key)) {
                    self.act_on_selection(app, ui, common, act);
                }
            }
        }
        let larger = ui.pressed(Key::Char('=')) || ui.pressed(Key::Char('+'));
        let by = larger as i32 - ui.pressed(Key::Char('-')) as i32;
        if by != 0 {
            app.prefs.size = (app.prefs.size + by as f32).clamp(12.0, 36.0);
            app.prefs.save();
        }
        if ui.pressed(Key::Char('v')) {
            let paged = match self.article {
                Some(_) => &mut app.prefs.article_pages,
                None => &mut app.prefs.paged,
            };
            *paged = !*paged;
            app.prefs.save();
        }
        if ui.pressed(Key::Tab) {
            common.chrome = !common.chrome;
        }
        if ui.pressed(Key::Char('?')) {
            app.keys = Some(self.help());
            ui.again();
        }
        true
    }

    fn help(&self) -> Keys {
        let mut keys = vec![
            ("Space  →  PgDn  j", "Next page"),
            ("Shift+Space  ←  PgUp  k", "Previous page"),
            ("[  ]", "Previous / next chapter"),
            ("Home  End", "Start / end of the chapter"),
            ("t", "Contents"),
            ("/", "Search"),
            ("b", "Bookmark this place"),
            ("m", "Bookmarks and highlights"),
            ("Backspace", "Back to where you were before a jump"),
            ("h  c", "Highlight / copy the selection"),
            ("+  -", "Text size"),
            ("s", "Reading settings"),
            ("v", "Pages or scrolling"),
            ("Tab", "Show or hide the bars"),
            ("Esc  q", "Close"),
        ];
        if self.article.is_some() {
            keys.retain(|k| !matches!(k.0, "[  ]" | "t"));
            let own = [
                ("n  p", "Next / previous article"),
                ("f", "Full text from the site"),
                ("o", "Open in the browser"),
                ("a", "Star"),
                ("u", "Keep unread and close"),
                ("y", "Copy the link"),
                ("Space at the end", "Next article"),
            ];
            keys.splice(0..0, own);
        }
        keys
    }

    // --- Drawing ---

    /// Shows the page that `app.peek` leads to, and stays where it is.
    #[cfg(feature = "kobo")]
    pub fn peek(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) -> Option<bool> {
        let still = self.selection.is_none() && self.flash.is_none() && self.part.is_none();
        if !self.paged(app) || self.chapter.is_none() || !self.placed || !still || !common.is_bare()
        {
            return None;
        }
        let next = self.page.checked_add_signed(app.peek);
        if self.article.is_some() && next.is_none_or(|n| n >= self.pages.len()) {
            // Another article is read once it is opened, not before.
            return None;
        }
        let here = (self.c, self.at, self.page);
        let kept = (common.touched, common.since, common.save_at.take());
        self.turn(app, ui, common, app.peek);
        let turned = (self.c, self.page) != (here.0, here.2);
        let found = turned.then(|| {
            self.pass(app, ui, common);
            self.waiting == 0 && !ui.coming
        });
        if self.c != here.0 {
            self.open(here.0, here.1);
            (self.settle, self.placed) = (false, true);
        }
        (_, self.at, self.page) = here;
        self.part = None;
        (common.touched, common.since, common.save_at) = kept;
        found
    }

    /// False when the reader should close.
    pub fn pass(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) -> bool {
        self.lay(app, ui);
        let mut stay = self.keys(app, ui, common);
        let window = ui.window();
        let area = Common::body(ui);
        if self.chapter.is_none() {
            // Full text from a slow site can take a while: keep a way back.
            stay &= common.top_bar(ui, &[]).is_none();
            let error = self.article.as_ref().map(|a| a.error.clone());
            match error {
                Some(None) => {
                    ui.busy(area);
                    ui.coming = true;
                }
                Some(Some(e)) => {
                    let place = area.center((area.w - 48.0).min(560.0), 40.0);
                    ui.paragraph(place, &e, Style::new(14.0), app.prefs.ink(), 9);
                }
                None => {
                    let text = "This chapter could not be read.";
                    ui.label_at(area, text, Style::new(14.0), app.prefs.ink(), Align::Center);
                }
            }
            return stay;
        }
        self.lay(app, ui);
        let (body, link) = (ui.id("body"), ui.id("link"));
        let list = ui.id("flow");
        let x = area.x + (area.w - self.width) / 2.0;
        if self.paged(app) {
            let tap = ui.sense(body, window, TAP | DRAG | WHEEL | PLAIN);
            self.origin = (x, area.y + self.top);
            let page = ui.id("page");
            ui.moving(page, area, |ui| self.draw(app, ui, common, link));
            self.origin.0 += ui.shifted(page).0;
            if tap.clicked {
                self.tap(app, ui, common);
            }
            if let Some(by) = ui.wheel(body) {
                self.wheel += by.1;
                if self.wheel.abs() >= 50.0 {
                    let step = if self.wheel < 0.0 { 1 } else { -1 };
                    self.wheel = 0.0;
                    self.turn(app, ui, common, step);
                    ui.again();
                }
            }
        } else {
            let column = self.frags().last().map_or(0.0, |f| f.y + f.h);
            let height = column + 2.0 * self.top;
            if self.settle {
                let reach = (height - area.h).max(0.0);
                let to = match self.part {
                    Some(part) => part * reach,
                    None => self.y_of(self.at),
                };
                ui.set_offset(list, to.min(reach));
            }
            let (back, on) = self.leads(ui.offset(list), area.h);
            ui.leads(list, back, on);
            let mut clicked = false;
            let area = rect(0.0, area.y, ui.width, area.h);
            ui.scroll(list, area, height, |ui, all| {
                clicked = ui.sense(body, area, TAP | DRAG | PLAIN).clicked;
                self.origin = (x, all.y + self.top);
                self.draw(app, ui, common, link);
            });
            if clicked {
                self.tap(app, ui, common);
            }
            self.scrolled(ui, common, area.h);
        }
        if ui.was_clicked(link) {
            self.tap(app, ui, common);
        }
        for id in [body, link] {
            self.dragged(app, ui, common, id);
        }
        if !ui.holds(body) && !ui.holds(link) {
            self.anchor = None;
        }

        common.status(app, ui, &self.status(app, common));
        if common.chrome {
            stay &= self.bars(app, ui, common);
        }
        if self.selection.is_some() && common.sheet.is_none() {
            if !ui.holds(body)
                && !ui.holds(link)
                && let Some(act) = common.selection_bar(ui, true)
            {
                self.act_on_selection(app, ui, common, act);
            }
        } else if common.back_chip(ui) {
            self.return_back(ui, common);
            ui.again();
        }
        let current = self.entry(common);
        let answers = common.sheets(app, ui, current);
        self.answered(app, ui, common, answers);
        if let Some(at) = common.save_at {
            if ui.now >= at {
                self.save(app, common);
            } else {
                ui.wake_at(at);
            }
        }
        stay
    }

    fn answered(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common, answers: Answers) {
        if let Some((c, b, o)) = answers.go {
            self.jump(ui, common, c, (b, 0));
            self.at.1 = bytes(&self.text(b), o);
            ui.again();
        }
        if let Some(Match {
            place: (c, b, o, len),
            ..
        }) = answers.found
        {
            self.jump(ui, common, c, (b, 0));
            let text = self.text(b);
            self.at.1 = bytes(&text, o);
            self.flash = Some((self.at, (b, bytes(&text, o + len))));
            ui.again();
        }
        if let Some(q) = answers.text {
            self.search(ui, common, q);
        }
        if let Some(note) = answers.note {
            self.highlight(app, common, &note);
        }
    }

    /// Takes over how far the column was scrolled.
    fn scrolled(&mut self, ui: &mut Ui, common: &mut Common, view: f32) {
        let list = ui.id("flow");
        let now = ui.offset(list);
        self.reach = ui.reach(list);
        if self.settle {
            self.settle = false;
            self.placed = true;
            self.offset = now;
            self.counted = now;
            if self.waiting == 0 {
                self.part = None;
            }
        } else if now != self.offset {
            self.offset = now;
            self.part = None;
            self.flash = None;
            let frags = self.frags();
            let i = frags.partition_point(|f| f.y <= now + 1.0).max(1) - 1;
            if let Some(f) = frags.get(i).copied() {
                let text = self.laid[f.b].text.as_ref();
                let line = text.map(|t| t.lines.partition_point(|l| l.top <= now - f.y + 1.0));
                let line = line.map_or(0, |l| l.max(1) - 1);
                self.at = (f.b, text.map_or(0, |t| t.lines[line].from));
            }
            if (now - self.counted).abs() > view {
                self.counted = now;
                common.since += 1;
            }
            common.moved(ui);
            ui.again();
        }
    }

    fn draw(&mut self, app: &mut App, ui: &mut Ui, common: &Common, link: Id) {
        let Some(chapter) = self.chapter.clone() else {
            return;
        };
        let clear = |color: u32, alpha: f32| color & 0xffffff | ((alpha * 255.0) as u32) << 24;
        let mut ranges = vec![];
        for mark in &common.marks {
            ranges.extend(self.range(mark).map(|r| (r, clear(color_of(mark), 0.55))));
        }
        let accent = if app.prefs.is_light() {
            clear(ACCENT, 0.4)
        } else {
            ACCENT
        };
        ranges.extend(self.selection.map(|r| (r, accent)));
        ranges.extend(self.flash.map(|r| (r, clear(URGENT, 0.5))));
        for (range, color) in ranges {
            for r in self.boxes(range) {
                if ui.sees(r) {
                    ui.fill(r, 0.0, color);
                }
            }
        }
        let (x0, y0) = self.origin;
        let (scale, line) = (1.0 / ui.pixel(), app.prefs.line());
        let frags = self.frags();
        let first = frags.partition_point(|f| y0 + f.y + f.h < ui.clip.y);
        for f in &frags[first..] {
            let y = y0 + f.y;
            if y > ui.clip.bottom() {
                break;
            }
            let (laid, block) = (&self.laid[f.b], &chapter.blocks[f.b]);
            let x = x0 + laid.x;
            if block.quote {
                ui.fill(rect(x - app.prefs.size * 0.7, y, 3.0, f.h), 0.0, line);
            }
            if let Some(text) = &laid.text {
                ui.draw_lines(text, f.from..f.to, x, y - text.lines[f.from].top);
                self.links(ui, f, block, link);
                if ui.listen {
                    ui.say(rect(x, y, self.width, f.h), &block.text());
                }
            } else if block.kind == BlockKind::Rule {
                let place = rect(x0 + self.width / 4.0, y + f.h / 2.0, self.width / 2.0, 1.0);
                ui.fill(place, 0.0, line);
            } else if f.h > 0.0 {
                let place = rect(x0 + (self.width - laid.size.0) / 2.0, y, laid.size.0, f.h);
                self.picture(app, ui, common, &block.src, place, scale);
            }
        }
        // The pictures of the pages next to this one.
        for page in [self.page + 1, self.page.wrapping_sub(1)] {
            for f in self.pages.get(page).into_iter().flatten() {
                let laid = &self.laid[f.b];
                if laid.text.is_none() && !chapter.blocks[f.b].src.is_empty() && f.h > 0.0 {
                    let place = rect(0.0, 0.0, laid.size.0, f.h);
                    let place = place.moved(ui.width, 0.0);
                    self.picture(app, ui, common, &chapter.blocks[f.b].src, place, scale);
                }
            }
        }
    }

    fn picture(&self, app: &mut App, ui: &mut Ui, common: &Common, src: &str, r: Rect, scale: f32) {
        let r = ui.snap(r);
        let exact = |v: f32| ((v * scale).round() as usize).max(1);
        let fit = Fit::Exact(exact(r.w), exact(r.h));
        let source = Arc::downgrade(&self.source);
        let name = src.to_string();
        let load = move || match source.upgrade() {
            Some(source) => picture(&source, &name),
            None => anyhow::bail!("the book was closed"),
        };
        let name = format!("{}\n{src}", common.doc);
        match app.pictures.get(&name, fit, load) {
            _ if !ui.sees(r) => {}
            Some(picture) => ui.picture(r, 0.0, &picture),
            None => ui.coming |= !app.pictures.failed(&name, fit),
        }
    }

    /// Makes the links in a piece of text answer to the pointer.
    fn links(&self, ui: &mut Ui, f: &Frag, block: &Block, id: Id) {
        let mut from = 0;
        for span in &block.spans {
            let to = from + span.text.len();
            if span.link.is_some() {
                for r in self.boxes(((f.b, from), (f.b, to))) {
                    if ui.sees(r) {
                        ui.sense(id, r, TAP | DRAG);
                    }
                }
            }
            from = to;
        }
    }

    fn tap(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) {
        ui.again();
        if self.selection.take().is_some() {
            return;
        }
        let (at, clicks) = ui.clicks();
        let on = |range: (Loc, Loc)| {
            let boxes = self.boxes(range);
            boxes.iter().any(|r| r.inset(-3.0, 0.0).has(at))
        };
        // Clicked twice selects the word, and what the first click did is undone.
        let twice = clicks == 2 && !ui.touch;
        let word = self.hit(at).filter(|_| twice).map(|l| self.word(l));
        let word = word.filter(|w| on(*w));
        if let Some(loc) = self.hit(at) {
            // The letter under the pointer, not the gap next to it.
            let next = self.text(loc.0)[loc.1..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
            let before = self.text(loc.0)[..loc.1].chars().next_back();
            let before = before.map_or(0, char::len_utf8);
            let places = [(loc.0, loc.1), (loc.0, loc.1 - before)];
            for place in places {
                let end = (place.0, place.1 + if place == loc { next } else { before });
                if !on((place, end)) {
                    continue;
                }
                if let Some((link, label)) = self.link(place) {
                    return self.follow(ui, common, &link, &label);
                }
                let inside = |m: &&Mark| self.range(m).is_some_and(|r| r.0 <= place && place < r.1);
                if let Some(id) = common.marks.iter().find(inside).map(|m| m.id) {
                    common.sheet = Some(Sheet::Mark(id));
                    return;
                }
            }
        }
        let part = at.0 / ui.width;
        if self.paged(app) && part < 0.3 {
            self.turn(app, ui, common, -1);
        } else if self.paged(app) && part > 0.7 {
            self.turn(app, ui, common, 1);
        } else {
            common.chrome = !common.chrome;
            self.selection = word;
        }
    }

    /// The mouse selects text, a finger turns pages; held still first, it
    /// selects words.
    fn dragged(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common, id: Id) {
        let Some(drag) = ui.drag(id) else { return };
        if drag.touch && !drag.held {
            if drag.done && self.paged(app) && drag.speed.0.abs() > 200.0 {
                self.turn(app, ui, common, if drag.speed.0 < 0.0 { 1 } else { -1 });
                ui.again();
            }
            return;
        }
        let spot = |at: Point| {
            let loc = self.hit(at)?;
            Some(match drag.held {
                true => self.word(loc),
                false => (loc, loc),
            })
        };
        let from = self.anchor.or_else(|| spot(drag.start));
        if let (Some(from), Some(to)) = (from, spot(drag.at)) {
            self.anchor = Some(from);
            let range = (from.0.min(to.0), from.1.max(to.1));
            self.selection = (range.0 < range.1).then_some(range);
            ui.again();
        }
    }

    /// False when the reader should close.
    fn bars(&mut self, app: &mut App, ui: &mut Ui, common: &mut Common) -> bool {
        let mut all = vec![];
        if let Some(article) = &self.article {
            let star = article.rows[article.index].starred;
            let star_icon = if star {
                icons::STAR
            } else {
                icons::STAR_BORDER
            };
            let full = if article.full {
                icons::ARTICLE
            } else {
                icons::ARTICLE_OUTLINED
            };
            all.extend([
                (
                    Do::Previous,
                    icons::KEYBOARD_ARROW_UP,
                    "Previous article",
                    false,
                ),
                (Do::Next, icons::KEYBOARD_ARROW_DOWN, "Next article", false),
                (Do::Star, star_icon, "Star", star),
                (Do::Full, full, "Full text from the site", article.full),
            ]);
            // A Kobo has no browser, and nowhere to paste.
            if !PAPER {
                all.extend([
                    (
                        Do::Browser,
                        icons::OPEN_IN_BROWSER,
                        "Open in the browser",
                        false,
                    ),
                    (Do::CopyLink, icons::LINK, "Copy the link", false),
                ]);
            }
            all.push((
                Do::Unread,
                icons::MARK_EMAIL_UNREAD,
                "Keep unread and close",
                false,
            ));
        }
        if PAPER {
            all.push((Do::Device, icons::LIGHT_MODE, "Light and Wi-Fi", false));
        }
        all.push((Do::Search, icons::SEARCH, "Search", false));
        if !common.toc.is_empty() {
            all.push((Do::Contents, icons::TOC, "Contents", false));
        }
        all.extend([
            (Do::Bookmark, icons::BOOKMARK_ADD, "Bookmark", false),
            (
                Do::Marks,
                icons::BOOKMARKS,
                "Highlights and bookmarks",
                false,
            ),
            (Do::Settings, icons::TEXT_FORMAT, "Reading settings", false),
        ]);
        match common.top_bar(ui, &all) {
            Some(None) => return false,
            Some(Some(Do::Unread)) => {
                self.keep_unread(app);
                return false;
            }
            Some(Some(what)) => self.act(app, ui, common, what),
            None => {}
        }
        if self.lens.len() < 2 {
            return true;
        }
        let mut place = Common::bottom_bar(ui);
        let shown = self.sliding.unwrap_or_else(|| self.progress(app));
        let text = match self.sliding {
            Some(part) => format!("{:.0}%", part * 100.0),
            None => format!("{} left in the book", time((1.0 - shown) * self.total())),
        };
        let right = place.cut_right(170.0_f32.min(place.w * 0.45));
        ui.label_at(right, &text, Style::new(12.0), DIM, Align::Center);
        let id = ui.id("slider");
        if let Some(part) = ui.slider(id, place, shown, (0.0, 1.0), 1000) {
            self.sliding = Some(part);
            ui.again();
        }
        if !ui.holds(id)
            && let Some(part) = self.sliding.take()
        {
            let (mut before, mut c) = (0.0, 0);
            let wanted = part * self.total();
            while c + 1 < self.lens.len() && before + (self.lens[c] as f32) < wanted {
                before += self.lens[c] as f32;
                c += 1;
            }
            self.jump(ui, common, c, (0, 0));
            let inside = (wanted - before) / self.lens[c].max(1) as f32;
            self.part = Some(inside.clamp(0.0, 0.999999));
            ui.again();
        }
        true
    }
}

impl App {
    /// Reads the open article with its whole text, or as its feed has it.
    pub(super) fn read_full(&mut self, full: bool) {
        if let Some(mut reader) = self.reader.take() {
            if let View::Flow(flow) = &mut reader.view {
                flow.load(self, Some(full));
            }
            self.reader = Some(reader);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_count_utf16_units() {
        let text = "a😀b é";
        assert_eq!(bytes(text, 3), 5);
        assert_eq!(units(text, 5), 3);
        assert_eq!(bytes(text, 99), text.len());
    }

    #[test]
    fn every_line_is_seen_on_the_way_there_and_back() {
        for seed in 1..200u32 {
            // Lines, spaces and pictures of many heights; some are too high.
            let (mut n, mut y) = (seed, 0.0);
            let mut some = |most: u32| {
                n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (n >> 16) % most
            };
            let mut lines = vec![];
            for _ in 0..60 {
                let h = match some(12) {
                    0 => 40.0 + some(700) as f32,
                    _ => 18.0 + some(9) as f32,
                };
                lines.push((y, h));
                y += h + if some(4) == 0 { 14.0 } else { 0.0 };
            }
            let (margin, view) = (some(80) as f32, 300.0 + some(400) as f32);
            let last = (y + 2.0 * margin - view).max(0.0);
            // Also from where a finger left it.
            for start in [0.0, some(3000) as f32, last] {
                for step in [1, -1] {
                    let mut offset = start.min(last);
                    // How much of each line one screen or a few showed.
                    let (first, mut seen) = (offset, vec![(offset, offset + view)]);
                    for _ in 0..200 {
                        let (back, on) = leads(&lines, margin, offset, view);
                        let next = if step > 0 { on } else { back }.clamp(0.0, last);
                        if (next - offset).abs() < 0.5 {
                            break;
                        }
                        assert_eq!(next > offset, step > 0);
                        offset = next;
                        seen.push((offset, offset + view));
                    }
                    assert_eq!(offset, if step > 0 { last } else { 0.0 }, "{seed}");
                    for (y, h) in &lines {
                        let (from, to) = (y + margin, y + margin + h);
                        let passed = match step {
                            1 => from >= first,
                            _ => to <= first + view,
                        };
                        let whole = seen.iter().any(|s| s.0 <= from + 1.0 && to <= s.1 + 1.0);
                        // Without a gap, for what never fits.
                        let mut at = from;
                        for _ in &seen {
                            let there = seen.iter().filter(|s| s.0 <= at + 1.0);
                            at = there.map(|s| s.1).fold(at, f32::max);
                        }
                        assert!(
                            !passed || whole || *h > view && at >= to - 1.0,
                            "{seed} {y} {h}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn footnotes_end_at_the_next_target() {
        let line = |text: &str| Block {
            spans: vec![Span {
                text: text.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let chapter = Chapter {
            blocks: vec![line("1 First note"), line("goes on"), line("2 Second")],
            anchors: HashMap::from([("a".into(), 0), ("b".into(), 2)]),
        };
        assert_eq!(note_at(&chapter, 0).unwrap(), "1 First note\n\ngoes on");
    }
}
