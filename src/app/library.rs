//! The Library page.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::feeds::dialog_id;
use super::*;
use crate::image::Fit;
use crate::library::{self as core, Row, Show, Sort};
use crate::opds;

pub const KEYS: [(&str, &str); 4] = [
    ("Arrows, Enter", "Choose and open a book"),
    ("x", "Book details and actions"),
    ("s", "Books or series"),
    ("r", "Sync with the book server"),
];

const SHOWS: [(Show, &str); 6] = [
    (Show::All, "All books"),
    (Show::Reading, "Reading"),
    (Show::Finished, "Finished"),
    (Show::Favorites, "Favorites"),
    (Show::Unread, "Not started"),
    (Show::Offline, "Offline"),
];
/// How each is kept, and what it is called. The last one is not for series.
const SORTS: [(Sort, &str, &str); 5] = [
    (Sort::Recent, "recent", "Recently read"),
    (Sort::Added, "added", "Recently added"),
    (Sort::Title, "title", "Title"),
    (Sort::Author, "author", "Author"),
    (Sort::Series, "series", "Series"),
];

const GAP: f32 = 12.0;

/// How the person wants to see the library, on every device.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Kept {
    sort: String,
    /// Series instead of books.
    series: bool,
}

/// The books of a series, as one.
struct Stack {
    name: String,
    /// The one to read next, or the first.
    front: Row,
    count: usize,
    finished: usize,
}

#[derive(Default)]
pub struct Page {
    books: Vec<Row>,
    stacks: Vec<Stack>,
    show: usize,
    kept: Kept,
    /// The series whose books are shown.
    series: Option<String>,
    query: Field,
    syncing: bool,
    started: bool,
    /// Books being downloaded.
    downloads: HashSet<i64>,
    details: Option<Row>,
    /// Where that book can be sent.
    devices: Vec<sync::Device>,
}

/// Puts books that come in the order of their series together.
fn stacks(books: &[Row]) -> Vec<Stack> {
    let mut all: Vec<Stack> = vec![];
    for book in books {
        let (name, _) = core::series(&book.series);
        let known = all.last_mut().filter(|s| same(&s.name, name));
        if let Some(stack) = known {
            stack.count += 1;
            if stack.front.finished && !book.finished {
                stack.front = book.clone();
            }
            stack.finished += book.finished as usize;
        } else if !name.is_empty() {
            all.push(Stack {
                name: name.into(),
                front: book.clone(),
                count: 1,
                finished: book.finished as usize,
            });
        }
    }
    all
}

/// Puts them in the order of `books`: each is where its first book is.
fn arrange(stacks: &mut [Stack], books: &[Row]) {
    stacks.sort_by_cached_key(|stack| {
        let first = |b: &Row| same(core::series(&b.series).0, &stack.name);
        books.iter().position(first)
    });
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

impl Page {
    pub fn new() -> Page {
        let mut page = Page::default();
        page.restore();
        page
    }

    /// Takes over what was set here or on another device.
    pub fn restore(&mut self) {
        let kept = db::setting("library").unwrap_or_default();
        self.kept = serde_json::from_str(&kept).unwrap_or_default();
        if !self.kept.series {
            self.series = None;
        }
    }

    fn keep(&self) {
        let kept = serde_json::to_string(&self.kept);
        save("library", kept.unwrap_or_default());
    }

    fn sort(&self) -> usize {
        let kept = SORTS.iter().position(|s| s.1 == self.kept.sort);
        kept.unwrap_or(0)
    }

    pub fn load(&mut self) {
        let show = SHOWS[self.show].0;
        let sort = match self.kept.series {
            true => Sort::Series,
            false => SORTS[self.sort()].0,
        };
        let Ok(mut books) = core::books(show, sort, &self.query.text) else {
            return;
        };
        self.stacks.clear();
        if self.kept.series {
            match &self.series {
                Some(name) => books.retain(|b| same(core::series(&b.series).0, name)),
                None => {
                    self.stacks = stacks(&books);
                    match SORTS[self.sort()].0 {
                        Sort::Title | Sort::Series => {
                            self.stacks.sort_by_cached_key(|s| core::filed(&s.name))
                        }
                        sort => {
                            let books = core::books(show, sort, &self.query.text);
                            arrange(&mut self.stacks, &books.unwrap_or_default());
                        }
                    }
                }
            }
        }
        self.books = books;
        if let Some(book) = &mut self.details
            && let Ok(new) = core::book(book.id)
        {
            *book = new;
            // A menu that is open keeps the ones that are on it.
            if self.devices.is_empty() {
                self.devices = sync::devices(book.id).unwrap_or_default();
            }
        }
    }

    pub(super) fn show_details(&mut self, book: Row) {
        self.devices = sync::devices(book.id).unwrap_or_default();
        self.details = Some(book);
    }

    pub fn leave_series(&mut self) {
        self.series = None;
    }

    fn show_series(&mut self, series: bool) {
        self.kept.series = series;
        self.series = None;
        self.keep();
        self.load();
    }

    /// What scrolls: a series has a place of its own in it.
    fn grid(&self, ui: &Ui) -> Id {
        ui.id(("grid", self.series.is_some()))
    }

    /// The books or series on the page.
    fn count(&self) -> usize {
        match self.kept.series && self.series.is_none() {
            true => self.stacks.len(),
            false => self.books.len(),
        }
    }
}

fn when(time: i64) -> String {
    match (db::now() - time) / 86_400 {
        i64::MIN..=0 => "today".into(),
        1 => "yesterday".into(),
        days @ 2..30 => format!("{days} days ago"),
        _ => day(time),
    }
}

const NONE: &str = if PAPER {
    "No books yet. Sign in to your server in Settings."
} else {
    "No books yet. Set your book server in Settings, or add a file."
};

/// "all 12 books", or that some could not be read.
pub fn synced(result: Result<usize>) -> String {
    match result {
        Ok(count) => format!("{count} books on the server"),
        Err(e) => format!("Library sync failed: {e}"),
    }
}

impl App {
    /// Copies the server's catalog. Quiet: at launch, when none may be set.
    pub(super) fn sync_library(&mut self, quiet: bool) {
        self.sync_in(0.0);
        if self.library.syncing {
            return;
        }
        if db::setting("opds_url").unwrap_or_default().is_empty() {
            if !quiet {
                self.say("Set the book server in Settings first.");
            }
            return;
        }
        self.library.syncing = true;
        action(opds::sync, move |app, result| {
            app.library.syncing = false;
            if !quiet {
                app.say(synced(result));
            }
            app.library.load();
        });
    }

    fn download(&mut self, id: i64) {
        if !self.library.downloads.insert(id) {
            return;
        }
        action(
            move || opds::download(id),
            move |app, result| {
                app.library.downloads.remove(&id);
                app.library.load();
                if let Err(e) = result {
                    app.say(format!("Download failed: {e}"));
                }
            },
        );
    }

    /// Opens a book that is here; loads one that is not.
    fn read(&mut self, book: &Row) {
        match book.format.is_empty() {
            true => self.download(book.id),
            false => self.open_book(book.id, None),
        }
    }

    pub(super) fn library_page(&mut self, ui: &mut Ui, mut r: Rect) {
        if !std::mem::replace(&mut self.library.started, true) {
            self.sync_library(true);
        }
        self.library_bar(ui, r.cut_top(BAR));
        let grid = self.library.grid(ui);
        if page_search(ui, &mut r, &mut self.library.query, "Search books") {
            self.library.load();
            ui.set_offset(grid, 0.0);
        }
        page_line(ui, &mut r);
        let page = &self.library;
        if page.count() == 0 {
            let text = if !page.query.text.is_empty() || page.show != 0 {
                "No books match."
            } else if page.kept.series && !page.books.is_empty() {
                "None of these books is part of a series."
            } else {
                NONE
            };
            ui.empty(r, icons::MENU_BOOK, text);
        }
        self.grid(ui, r, grid);
        self.book_details(ui);
    }

    fn library_bar(&mut self, ui: &mut Ui, r: Rect) {
        let mut r = r.inset(8.0, 4.0);
        let inside = self.library.series.clone();
        if inside.is_some() && ui.icon_button(r.cut_left(44.0), icons::ARROW_BACK, "All series") {
            self.library.leave_series();
            self.library.load();
            return ui.again();
        }
        r.cut_left(8.0);
        // Room for the title on a phone.
        let (button, ways) = match r.w < 420.0 {
            true => (40.0, 120.0),
            false => (44.0, 140.0),
        };
        let place = r.cut_right(button);
        if self.library.syncing {
            ui.busy(place);
        } else if ui.icon_button(place, icons::SYNC, "Sync with the book server (r)") {
            self.sync_library(false);
            ui.again();
        }
        if let Some(name) = inside {
            page_title(ui, r, &name, false);
            return;
        }
        if !ui.phone && !PAPER {
            let tip = "Add a folder of pictures as a comic";
            if ui.icon_button(r.cut_right(button), icons::CREATE_NEW_FOLDER, tip) {
                self.pick_files(ui, true);
            }
        }
        if !PAPER && ui.icon_button(r.cut_right(button), icons::NOTE_ADD, "Add files") {
            self.pick_files(ui, false);
        }
        let page = &mut self.library;
        let item = |(value, label): (usize, &str)| MenuItem {
            icon: '\0',
            label: label.into(),
            value,
        };
        let place = r.cut_right(button);
        let id = ui.id("sort");
        if ui.icon_button(place, icons::SORT, "Sort") {
            let (count, on) = match page.kept.series {
                true if SORTS[page.sort()].0 == Sort::Series => (4, 2),
                true => (4, page.sort()),
                false => (5, page.sort()),
            };
            let items = SORTS[..count].iter().map(|s| s.2).enumerate().map(item);
            ui.menu(id, place, items.collect(), Some(on));
        }
        if let Some(i) = ui.chosen(id) {
            page.kept.sort = SORTS[i].1.into();
            page.keep();
            page.load();
            ui.set_offset(page.grid(ui), 0.0);
        }
        let place = r.cut_right(ways).inset(4.0, 6.0);
        let ways = [('\0', "Books"), ('\0', "Series")];
        if let Some(i) = ui.segments(place, &ways, page.kept.series as usize) {
            page.show_series(i == 1);
            ui.again();
        }
        let id = ui.id("show");
        if let Some(place) = page_title(ui, r, SHOWS[page.show].1, true) {
            let items = SHOWS.iter().map(|s| s.1).enumerate().map(item);
            ui.menu(id, place, items.collect(), Some(page.show));
        }
        if let Some(i) = ui.chosen(id) {
            page.show = i;
            page.load();
            ui.set_offset(page.grid(ui), 0.0);
        }
    }

    fn grid(&mut self, ui: &mut Ui, r: Rect, id: Id) {
        let inner = r.w - 2.0 * GAP;
        let across = ((inner + GAP) / (170.0 + GAP)).ceil().max(1.0);
        let width = (inner - (across - 1.0) * GAP) / across;
        let cover = (width - 12.0) * 1.5;
        let height = cover + 68.0;
        let count = self.library.count();
        let rows = count.div_ceil(across as usize);
        let all = rows as f32 * (height + GAP) + 16.0;
        if !self.library.downloads.is_empty() {
            ui.wake_at(ui.now + 0.25);
        }
        if ui.pulled(id) {
            self.sync_library(false);
        }
        let stacked = !self.library.stacks.is_empty();
        let mut open = None;
        ui.rows(id, height + GAP);
        ui.scroll(id, r, all, |ui, place| {
            // One row more on both sides, for the arrow keys to go to.
            let from = ((r.y - place.y) / (height + GAP)).floor() - 1.0;
            let to = ((r.bottom() - place.y) / (height + GAP)).ceil() + 1.0;
            let from = from.max(0.0) as usize * across as usize;
            for i in from..(to as usize * across as usize).min(count) {
                let (x, y) = (i % across as usize, i / across as usize);
                let tile = rect(
                    place.x + GAP + x as f32 * (width + GAP),
                    place.y + 4.0 + y as f32 * (height + GAP),
                    width,
                    height,
                );
                let tapped = match stacked {
                    true => self.stack_tile(ui, tile, i, cover),
                    false => self.book_tile(ui, tile, i, cover),
                };
                if tapped {
                    open = Some(i);
                }
            }
        });
        let Some(i) = open else { return };
        ui.again();
        if stacked {
            self.library.series = Some(self.library.stacks[i].name.clone());
            self.library.load();
            ui.set_offset(self.library.grid(ui), 0.0);
        } else {
            let book = self.library.books[i].clone();
            self.read(&book);
        }
    }

    /// A tile's background, where its picture goes and where its words do.
    fn tile(ui: &mut Ui, tap: &Tap, r: Rect, cover: f32) -> (Rect, Rect) {
        if tap.focused {
            ui.fill(r, 12.0, ACCENT);
        } else if tap.over || tap.down {
            ui.fill(r, 12.0, HOVER);
        }
        let mut inside = r.inset(6.0, 6.0);
        let place = ui.snap(inside.cut_top(cover));
        inside.cut_top(6.0);
        (place, inside)
    }

    /// Two lines for the title, one for what else there is to say, which leaves
    /// `room` at its end. Gives where that is.
    fn tile_words(ui: &mut Ui, tap: &Tap, mut r: Rect, title: &str, more: &str, room: f32) -> Rect {
        let shape = Shape {
            lines: 2,
            line_height: 1.2,
            ..Shape::new(r.w)
        };
        let run = Run::new(title.len(), Style::new(14.0).bold(), TEXT);
        let title = ui.fonts.layout(title, &[run], shape);
        ui.draw(&title, r.x, r.y);
        r.cut_top(title.height + 1.0);
        let color = if tap.focused { TEXT } else { DIM };
        let mut line = r.cut_top(17.0);
        let end = line.cut_right(room);
        ui.label(line, more, Style::new(12.0), color);
        end
    }

    /// A series: the covers of others show behind the one in front.
    fn stack_tile(&mut self, ui: &mut Ui, r: Rect, i: usize, cover: f32) -> bool {
        let stack = &self.library.stacks[i];
        let (name, front) = (stack.name.clone(), stack.front.clone());
        let (count, finished) = (stack.count, stack.finished);
        let tap = ui.tap(ui.id(("series", &name)), r);
        if !ui.sees(r) {
            return tap.clicked;
        }
        let (place, words) = App::tile(ui, &tap, r, cover);
        ui.say(r, &name);
        for behind in (1..count.min(3)).rev() {
            let by = behind as f32 * 6.0;
            let edge = rect(place.x + by, place.y + 12.0 - by, place.w - 2.0 * by, 40.0);
            ui.fill(edge, 12.0, BACK);
            ui.border(edge, 12.0, LINE, BORDER);
        }
        let mut top = place;
        top.cut_top(12.0);
        let top = ui.snap(top);
        self.cover(ui, top, &front);
        ui.border(top, 12.0, LINE, BORDER);
        let books = if count == 1 { "book" } else { "books" };
        let more = match finished {
            0 => format!("{count} {books}"),
            _ if finished == count => format!("{count} {books}, all read"),
            _ => format!("{count} {books}, {finished} read"),
        };
        App::tile_words(ui, &tap, words, &name, &more, 0.0);
        tap.clicked
    }

    fn book_tile(&mut self, ui: &mut Ui, r: Rect, i: usize, cover: f32) -> bool {
        let book = self.library.books[i].clone();
        let id = ui.id(("book", book.id));
        let tap = ui.tap(id, r);
        if tap.secondary || ui.focused() == Some(id) && ui.pressed(Key::Char('x')) {
            self.library.show_details(book.clone());
            ui.again();
        }
        if !ui.sees(r) {
            return tap.clicked;
        }
        let (place, words) = App::tile(ui, &tap, r, cover);
        self.cover(ui, place, &book);
        ui.say(r, &book.title);
        if self.library.downloads.contains(&book.id) {
            ui.fill(place, 12.0, BACK & 0xffffff | 0xb3000000);
            match opds::progress(book.id) {
                Some((got, total)) if total > 0 => {
                    let bar = place.center(place.w - 32.0, 6.0);
                    ui.progress(bar, got as f32 / total as f32);
                }
                _ => ui.busy(place),
            }
        } else if book.format.is_empty() {
            let badge = rect(place.right() - 36.0, place.y + 8.0, 28.0, 28.0);
            ui.fill(badge, 14.0, BACK);
            ui.icon(badge, icons::CLOUD_DOWNLOAD, 16.0, TEXT);
            ui.say(badge, "Not downloaded");
        }
        if book.finished {
            let badge = rect(place.x + 8.0, place.y + 8.0, 28.0, 28.0);
            ui.fill(badge, 14.0, ACCENT);
            ui.icon(badge, icons::DONE, 16.0, TEXT);
            ui.say(badge, "Finished");
        } else if book.progress > 0.0 {
            let bar = rect(place.x + 10.0, place.bottom() - 11.0, place.w - 20.0, 4.0);
            ui.fill(bar, 2.0, LINE);
            let read = rect(bar.x, bar.y, bar.w * book.progress as f32, 4.0);
            ui.fill(read, 2.0, STRONG);
        }
        ui.border(place, 12.0, LINE, BORDER);
        let number = core::series(&book.series).1;
        let more = match self.library.series {
            Some(_) if !number.is_empty() => format!("Book {number}"),
            _ => book.author.clone(),
        };
        let end = App::tile_words(ui, &tap, words, &book.title, &more, 26.0);
        // Larger than it looks, for fingers. The keyboard has `x`.
        let more_at = end.inset(-6.0, -11.0);
        let button = ui.sense(ui.id(("details", book.id)), more_at, TAP);
        if button.over || button.down {
            ui.fill(more_at.center(36.0, 36.0), 18.0, PRESSED);
        }
        ui.icon(more_at, icons::MORE_VERT, 20.0, DIM);
        ui.tip(&button, more_at, &format!("Details of {}", book.title));
        if button.clicked || button.secondary {
            self.library.show_details(book);
            ui.again();
        }
        tap.clicked
    }

    fn cover(&mut self, ui: &mut Ui, r: Rect, book: &Row) {
        let (w, h) = ui.pixels(r);
        let id = book.id;
        let name = format!("cover {id}");
        let load = move || core::cover(id);
        match self.pictures.get(&name, Fit::Cover(w, h), load) {
            Some(picture) => ui.picture(r, 12.0, &picture),
            None => {
                ui.coming |= !self.pictures.failed(&name, Fit::Cover(w, h));
                let inside = r.inset(10.0, 10.0);
                let shape = Shape {
                    lines: 5,
                    align: Align::Center,
                    ..Shape::new(inside.w)
                };
                let run = Run::new(book.title.len(), Style::new(14.0), DIM);
                let title = ui.fonts.layout(&book.title, &[run], shape);
                ui.draw(&title, inside.x, r.y + (r.h - title.height) / 2.0);
            }
        }
    }

    pub(super) fn book_details(&mut self, ui: &mut Ui) {
        let Some(book) = self.library.details.take() else {
            return;
        };
        let here = !book.format.is_empty();
        let mut close = false;
        close |= ui.sheet(dialog_id("book"), 560.0, |ui, r| {
            let mut c = Column::new(r);
            c.y += ui.title(c.rest(), &book.title) + 2.0;
            let style = Style::new(14.0);
            let about = [&book.author, &book.series, &book.format.to_uppercase()];
            let about: Vec<&str> = about.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
            c.y += ui.paragraph(c.rest(), &about.join(" · "), style, DIM, 3);
            if book.finished || book.opened > 0 {
                let mut state = match book.finished {
                    true => "Finished".to_string(),
                    false => format!("{}% read", (book.progress * 100.0).floor()),
                };
                if book.opened > 0 {
                    state += &format!(" · last opened {}", when(book.opened));
                }
                c.y += ui.paragraph(c.rest(), &state, style, DIM, 1);
            }
            if !book.description.is_empty() {
                c.y += 12.0;
                c.y += ui.paragraph(c.rest(), &book.description, style, TEXT, usize::MAX);
            }
            c.y += 14.0;
            let mut wrap = Wrap::new(c.rest(), 40.0);
            if self.library.downloads.contains(&book.id) {
                let label = match opds::progress(book.id) {
                    Some((got, total)) if total > 0 => format!("Downloading… {}%", got * 100 / total),
                    _ => "Downloading…".into(),
                };
                let place = wrap.place(ui.button_width(None, "Downloading… 100%"));
                ui.button_if(place, Kind_::Filled, None, &label, false);
            } else if wrap
                .buttons(ui, &[if here { "Read" } else { "Download" }], Kind_::Filled)
                .is_some()
            {
                // The sheet stays until the book is here to be read.
                close = here;
                self.read(&book);
                ui.again();
            }
            let label = match book.finished {
                true => "Mark as not finished",
                false => "Mark as finished",
            };
            if wrap.buttons(ui, &[label], Kind_::Outlined).is_some() {
                close = true;
                let (id, finished) = (book.id, !book.finished);
                self.change_book(move || core::set_finished(id, finished));
            }
            let label = match book.favorite {
                true => "Remove from favorites",
                false => "Add to favorites",
            };
            if wrap.buttons(ui, &[label], Kind_::Outlined).is_some() {
                close = true;
                let (id, favorite) = (book.id, !book.favorite);
                self.change_book(move || core::set_favorite(id, favorite));
            }
            if !self.library.devices.is_empty() {
                let label = "Send to a device";
                let place = wrap.place(ui.button_width(None, label));
                if ui.button(place, Kind_::Outlined, None, label) {
                    self.library.devices = sync::devices(book.id).unwrap_or_default();
                    let item = |(value, device): (usize, &sync::Device)| match device.waits {
                        true => MenuItem {
                            icon: icons::CHECK,
                            label: format!("{} · waiting", device.name),
                            value,
                        },
                        false => MenuItem {
                            icon: icons::ADD,
                            label: device.name.clone(),
                            value,
                        },
                    };
                    let items = self.library.devices.iter().enumerate().map(item);
                    ui.menu(dialog_id("send"), place, items.collect(), None);
                }
            }
            if here {
                let label = match book.remote {
                    true => "Remove download",
                    false => "Remove from library",
                };
                if wrap.buttons(ui, &[label], Kind_::Outlined).is_some() {
                    if book.remote {
                        close = true;
                        self.remove(&book);
                    } else {
                        // On iOS the file is brenReader's own copy and goes too.
                        let what = match ui.phone {
                            _ if PAPER => "Its file is deleted from the Kobo.",
                            true => "brenReader deletes its copy of the file.",
                            false => "The file itself is not deleted; its highlights and notes are kept for export.",
                        };
                        let text = format!("Remove “{}” from the library? {what}", book.title);
                        ui.ask(dialog_id("remove"), &text, "Remove");
                    }
                }
            }
            wrap.bottom() - r.y
        });
        if let Some(i) = ui.chosen(dialog_id("send"))
            && let Some(device) = self.library.devices.get(i)
        {
            let on = !device.waits;
            match sync::send(book.id, &device.id, on) {
                Ok(()) if on => self.say(format!(
                    "{} loads it the next time it is online.",
                    device.name
                )),
                Ok(()) => self.say(format!("{} does not load it.", device.name)),
                Err(e) => self.say(e),
            }
            self.library.devices = sync::devices(book.id).unwrap_or_default();
            self.sync_in(0.0);
        }
        if ui.chosen(dialog_id("remove")).is_some() {
            close = true;
            self.remove(&book);
        }
        if close {
            ui.again();
        } else {
            self.library.details = Some(book);
        }
    }

    fn remove(&mut self, book: &Row) {
        let id = book.id;
        self.pictures.forget(&format!("cover {id}"));
        self.change_book(move || core::remove(id));
    }

    fn change_book(&mut self, work: impl FnOnce() -> Result<()> + Send + 'static) {
        action(work, |app, result| {
            if let Err(e) = result {
                app.say(e);
            }
            app.library.load();
            app.sync_in(3.0);
        });
    }

    pub(super) fn library_keys(&mut self, ui: &mut Ui) {
        if ui.pressed(Key::Char('r')) {
            self.sync_library(false);
        } else if ui.pressed(Key::Char('s')) {
            self.library.show_series(!self.library.kept.series);
        } else if self.library.series.is_some() && ui.pressed(Key::Escape) {
            self.library.leave_series();
            self.library.load();
        } else {
            return;
        }
        ui.again();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_are_stacked() {
        let book = |title: &str, series: &str, finished| Row {
            id: 0,
            title: title.into(),
            author: String::new(),
            series: series.into(),
            description: String::new(),
            format: String::new(),
            remote: true,
            progress: 0.0,
            opened: 0,
            finished,
            favorite: false,
        };
        let books = [
            book("Dune", "Dune [1]", true),
            book("Dune Messiah", "dune [2]", false),
            book("Emma", "Novels", true),
            book("Alone", "", false),
        ];
        let all = stacks(&books);
        let told: Vec<_> = all
            .iter()
            .map(|s| (&*s.name, s.count, s.finished))
            .collect();
        assert_eq!(told, [("Dune", 2, 1), ("Novels", 1, 1)]);
        assert_eq!(all[0].front.title, "Dune Messiah");
        assert_eq!(all[1].front.title, "Emma");
        let mut all = all;
        arrange(
            &mut all,
            &[books[3].clone(), books[2].clone(), books[1].clone()],
        );
        assert_eq!(all[0].name, "Novels");
    }
}
