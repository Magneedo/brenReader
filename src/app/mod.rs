//! The app itself: four pages, the readers, and what they share.

mod browse;
#[cfg(feature = "kobo")]
pub mod device;
mod feeds;
mod flow;
mod library;
mod menu;
mod paged;
mod pictures;
mod prefs;
mod reader;
mod search;
mod settings;

use std::path::PathBuf;

use anyhow::Result;

use crate::jobs::{self, Kind};
use crate::net::Refused;
use crate::ui::*;
use crate::{db, sync};
pub use pictures::Pictures;

pub const NAME: &str = "brenReader";
pub const ZOOMS: [i32; 8] = [75, 90, 100, 110, 125, 150, 175, 200];

const PAGES: [(char, &str); 4] = [
    (icons::RSS_FEED, "Feeds"),
    (icons::MENU_BOOK, "Library"),
    (icons::SEARCH, "Search"),
    (icons::SETTINGS, "Settings"),
];

type Keys = Vec<(&'static str, &'static str)>;

/// Where a page puts one thing below the other.
pub struct Column {
    pub r: Rect,
    pub y: f32,
}

impl Column {
    pub fn new(r: Rect) -> Column {
        Column { r, y: r.y }
    }
    pub fn take(&mut self, h: f32) -> Rect {
        self.y += h;
        rect(self.r.x, self.y - h, self.r.w, h)
    }
    /// The rest of the page, for text that says how tall it got.
    pub fn rest(&self) -> Rect {
        rect(self.r.x, self.y, self.r.w, 0.0)
    }
    pub fn height(&self) -> f32 {
        self.y - self.r.y
    }
}

/// The middle of `r`, up to `width` wide.
fn middle(r: Rect, width: f32) -> Rect {
    let width = r.w.min(width);
    rect(r.x + (r.w - width) / 2.0, r.y, width, r.h)
}

/// How high the bar at the top of a page is, and the one with its search.
const BAR: f32 = 56.0;

/// The title in that bar. With `more` it opens something: its place, once it
/// was pressed.
fn page_title(ui: &mut Ui, mut r: Rect, title: &str, more: bool) -> Option<Rect> {
    let style = Style::new(16.0).bold();
    if !more {
        ui.label(r, title, style, TEXT);
        return None;
    }
    let width = (ui.fonts.width(style, title) + 36.0).min(r.w);
    let mut place = r.cut_left(width);
    let whole = place;
    let tap = ui.tap(ui.id("title"), place);
    if tap.over || tap.focused {
        let color = if tap.focused { ACCENT } else { PRESSED };
        ui.fill(place.inset(-6.0, 4.0), 12.0, color);
    }
    ui.icon(place.cut_right(28.0), icons::EXPAND_MORE, 20.0, TEXT);
    ui.label(place, title, style, TEXT);
    tap.clicked.then_some(whole)
}

/// The search field below the bar, as wide as the page; true once something
/// else is in it.
fn page_search(ui: &mut Ui, r: &mut Rect, query: &mut Field, hint: &str) -> bool {
    let place = r.cut_top(BAR).inset(12.0, 4.0);
    let look = FieldLook {
        hint,
        icon: Some(icons::SEARCH),
        ..Default::default()
    };
    ui.field(ui.id("query"), place, query, look) == Some(Typed::Changed)
}

/// The line between those bars and the page.
fn page_line(ui: &mut Ui, r: &mut Rect) {
    r.cut_top(4.0);
    ui.line(r.cut_top(1.0));
}

/// Puts things side by side, and on the next line when there is no room.
pub struct Wrap {
    r: Rect,
    x: f32,
    pub y: f32,
    height: f32,
    gap: f32,
}

impl Wrap {
    pub fn new(r: Rect, height: f32) -> Wrap {
        Wrap {
            r,
            x: r.x,
            y: r.y,
            height,
            gap: 8.0,
        }
    }
    pub fn place(&mut self, w: f32) -> Rect {
        if self.x > self.r.x && self.x + w > self.r.right() {
            self.x = self.r.x;
            self.y += self.height + self.gap;
        }
        let place = rect(self.x, self.y, w.min(self.r.w), self.height);
        self.x += w + self.gap;
        place
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }
    pub fn buttons(&mut self, ui: &mut Ui, labels: &[&str], kind: Kind_) -> Option<usize> {
        let mut clicked = None;
        for (i, label) in labels.iter().enumerate() {
            let width = ui.button_width(None, label);
            if ui.button(self.place(width), kind, None, label) {
                clicked = Some(i);
            }
        }
        clicked
    }
}

pub use crate::ui::Kind as Kind_;

pub struct App {
    page: usize,
    menu: menu::Menu,
    feeds: feeds::Page,
    library: library::Page,
    search: search::Page,
    settings: settings::Page,
    browse: Option<browse::Browse>,
    pub reader: Option<reader::Reader>,
    /// How reading looks, and the sheet to change it when it is open.
    prefs: prefs::Prefs,
    reading: Option<prefs::Sheet>,
    /// Counts articles opened, to tell a late answer from the one awaited.
    runs: u32,
    /// The reader was on screen in the last pass.
    in_reader: bool,
    pub pictures: Pictures,
    zoom: i32,
    keys: Option<Keys>,
    toast: Option<String>,
    /// A book is on its way to the screen.
    opening: bool,
    sync: Syncing,
    /// This pass is only to see the page that many further on, and whether
    /// all of it was there; None when there is no such page.
    #[cfg(feature = "kobo")]
    peek: isize,
    #[cfg(feature = "kobo")]
    found: Option<bool>,
    #[cfg(feature = "kobo")]
    pub device: device::Device,
}

/// When to talk to the brenReader Server next, while somebody is signed in.
#[derive(Default)]
struct Syncing {
    account: Option<(String, String)>,
    due: f64,
    /// Seconds from now, asked for since the last pass.
    wanted: Option<f64>,
    /// Somebody came back to the window, maybe from another device.
    back: bool,
    busy: bool,
    /// Books that were sent here are being loaded.
    loading: bool,
    error: Option<String>,
    /// The server does not know this device any more.
    refused: bool,
}

/// Seconds between syncs when nothing happens here. On paper the network is
/// off by then.
const EVERY: f64 = if PAPER { 6.0 * 3600.0 } else { 300.0 };
/// What was synced less than this long ago is not asked for because somebody
/// comes back to the window.
const SETTLED: f64 = 15.0;

impl App {
    fn new() -> App {
        let zoom = db::setting("ui_scale").and_then(|s| s.parse().ok());
        let menu = menu::Menu::load();
        let mut app = App {
            page: 0,
            menu,
            feeds: feeds::Page::new(),
            library: library::Page::new(),
            search: search::Page::default(),
            settings: settings::Page::default(),
            browse: None,
            reader: None,
            prefs: prefs::Prefs::load(),
            reading: None,
            runs: 0,
            in_reader: false,
            pictures: Pictures::default(),
            zoom: zoom.filter(|z| ZOOMS.contains(z)).unwrap_or(100),
            keys: None,
            toast: None,
            opening: false,
            sync: Syncing {
                account: sync::account(),
                ..Default::default()
            },
            #[cfg(feature = "kobo")]
            peek: 0,
            #[cfg(feature = "kobo")]
            found: None,
            #[cfg(feature = "kobo")]
            device: device::Device::load(),
        };
        app.go(app.menu.shown()[0]);
        app
    }

    /// The book that is open, or the one that was read last.
    #[cfg(feature = "kobo")]
    pub fn reading(&self) -> Option<i64> {
        let doc = self.reader.as_ref().map(|r| &r.common.doc);
        let open = doc.and_then(|doc| doc.strip_prefix('b')?.parse().ok());
        open.or_else(crate::library::last)
    }

    /// Opens the book that was open last time.
    #[cfg(feature = "kobo")]
    pub fn resume(&mut self) {
        if let Some(id) = db::setting("open").and_then(|id| id.parse().ok()) {
            self.go(1);
            self.open_book(id, None);
        }
    }

    /// Says something at the bottom of the window.
    pub fn say(&mut self, text: impl ToString) {
        self.toast = Some(text.to_string());
    }

    /// Has places, marks and the like sent and asked for in `seconds`.
    pub fn sync_in(&mut self, seconds: f64) {
        if PAPER && seconds > 0.0 {
            // Goes out when the book is closed or the reader sleeps.
            return;
        }
        let wanted = self.sync.wanted.map_or(seconds, |w| w.min(seconds));
        self.sync.wanted = Some(wanted);
    }

    fn keep_synced(&mut self, ui: &mut Ui) {
        let state = &mut self.sync;
        if state.account.is_none() {
            return;
        }
        if let Some(seconds) = state.wanted.take() {
            state.due = state.due.min(ui.now + seconds);
        }
        if std::mem::take(&mut state.back) && ui.now > state.due - EVERY + SETTLED {
            state.due = ui.now;
        }
        if state.busy {
            return;
        }
        if ui.now >= state.due {
            state.busy = true;
            state.due = ui.now + EVERY;
            action(sync::run, |app, result| {
                app.sync.busy = false;
                match result {
                    Ok(changed) => {
                        (app.sync.error, app.sync.refused) = (None, false);
                        if changed.iter().any(|doc| doc == sync::APP) {
                            app.menu = menu::Menu::load();
                            app.library.restore();
                        }
                        if !changed.is_empty() {
                            app.refresh_reader(&changed);
                            app.library.load();
                        }
                        app.load_sent();
                    }
                    Err(e) => {
                        let refused = matches!(e.downcast_ref(), Some(Refused(401 | 403)));
                        if refused && !app.sync.refused {
                            app.settings.sign_in_again();
                        }
                        (app.sync.error, app.sync.refused) = (Some(e.to_string()), refused);
                    }
                }
            });
        }
        ui.wake_at(state.due);
    }

    /// Fetches everything there is, while nobody uses the device.
    #[cfg(feature = "kobo")]
    pub fn fetch(&mut self) {
        self.sync_in(0.0);
        action(crate::opds::sync, |app, _| app.library.load());
        action(crate::feeds::sync, |app, _| app.feeds.reload());
    }

    /// Loads the books that were sent to this device on the server.
    fn load_sent(&mut self) {
        if self.sync.loading || !sync::expects() {
            return;
        }
        self.sync.loading = true;
        action(sync::load_sent, |app, result| {
            app.sync.loading = false;
            app.library.load();
            match result.unwrap_or_default().as_slice() {
                [] => {}
                [title] => app.say(format!("“{title}” is here")),
                all => app.say(format!("{} books are here", all.len())),
            }
        });
    }

    fn go(&mut self, page: usize) {
        let before = std::mem::replace(&mut self.page, page);
        match page {
            1 => {
                if before == 1 {
                    self.library.leave_series();
                }
                self.library.load();
            }
            3 => self.settings.load_account(),
            _ => {}
        }
    }

    /// Adds files to the library, and opens one that came alone.
    pub fn add_files(&mut self, files: Vec<PathBuf>) {
        self.go(1);
        let alone = files.len() == 1;
        for path in files {
            action(
                move || crate::library::import(&path).map_err(|e| (path, e)),
                move |app, result| match result {
                    Ok(id) => {
                        app.library.load();
                        if alone {
                            app.open_book(id, None);
                        }
                    }
                    Err((path, e)) => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        app.say(format!("{name}: {e}"));
                    }
                },
            );
        }
    }

    /// Adds what a computer put on the Kobo's drive.
    #[cfg(feature = "kobo")]
    pub fn find_files(&mut self, drive: PathBuf) {
        action(
            move || crate::library::import_all(&drive),
            |app, result| {
                let (added, wrong) = match result {
                    Ok(all) => all,
                    Err(e) => return app.say(e),
                };
                match (added, wrong.as_slice()) {
                    (0, []) => return,
                    (_, [one]) => app.say(one),
                    (1, []) => app.say("One book was added."),
                    (n, []) => app.say(format!("{n} books were added.")),
                    (_, all) => app.say(format!("{} files could not be read.", all.len())),
                }
                app.library.load();
            },
        );
    }

    fn set_zoom(&mut self, ui: &mut Ui, percent: i32) {
        self.zoom = percent;
        ui.set_zoom(percent as f32 / 100.0);
        save("ui_scale", percent.to_string());
    }

    fn zoom_keys(&mut self, ui: &mut Ui) {
        let at = ZOOMS.iter().position(|z| *z == self.zoom).unwrap_or(2);
        let next = if ui.ctrl(Key::Char('=')) || ui.ctrl(Key::Char('+')) {
            (at + 1).min(ZOOMS.len() - 1)
        } else if ui.ctrl(Key::Char('-')) {
            at.saturating_sub(1)
        } else if ui.ctrl(Key::Char('0')) {
            2
        } else {
            return;
        };
        if next != at {
            self.set_zoom(ui, ZOOMS[next]);
        }
    }

    fn pass(&mut self, ui: &mut Ui) {
        self.zoom_keys(ui);
        self.keep_synced(ui);
        let (screen, reading) = (ui.id("screen"), self.reader.is_some());
        if reading != std::mem::replace(&mut self.in_reader, reading) {
            ui.slide(screen, if reading { 1 } else { -1 });
        }
        ui.moving(screen, ui.window(), |ui| match reading {
            true => self.reader_pass(ui),
            #[cfg(feature = "kobo")]
            false if self.device.setup.is_some() => self.setup_page(ui),
            false => self.pages(ui),
        });
        self.browse_dialog(ui);
        self.reading_sheet(ui);
        #[cfg(feature = "kobo")]
        self.device_sheets(ui);
        if let Some(keys) = &self.keys
            && shortcuts(ui, keys)
        {
            self.keys = None;
        }
        if let Some(text) = self.toast.take() {
            ui.toast(text);
        }
        if PAPER && self.opening {
            ui.coming = true;
            ui.notice("Opening…");
        }
    }

    fn pages(&mut self, ui: &mut Ui) {
        ui.fill(ui.window(), 0.0, BACK);
        let mut r = ui.window();
        r.cut_top(ui.insets[0]);
        r.cut_right(ui.insets[1]);
        r.cut_left(ui.insets[3]);
        #[cfg(feature = "kobo")]
        self.device_strip(ui, r.cut_top(device::STRIP));
        if ui.width >= 720.0 {
            let mut rail = r.cut_left(80.0);
            ui.line(r.cut_left(EDGE));
            r.cut_bottom(if PAPER { ui.keyboard } else { ui.insets[2] });
            rail.cut_top(8.0);
            for page in self.menu.shown() {
                self.destination(ui, page, rail.cut_top(68.0));
            }
        } else {
            r.cut_bottom(if PAPER { ui.keyboard } else { ui.insets[2] });
            let mut bar = r.cut_bottom(if ui.keyboard > 0.0 { 0.0 } else { 72.0 });
            if !PAPER {
                ui.line(rect(bar.x, bar.y, bar.w, EDGE));
            }
            let shown = self.menu.shown();
            let width = bar.w / shown.len() as f32;
            for page in shown {
                self.destination(ui, page, bar.cut_left(width));
            }
        }
        ui.clipped(r, |ui| match self.page {
            0 => ui.scoped("feeds", |ui| self.feeds_page(ui, r)),
            1 => ui.scoped("library", |ui| self.library_page(ui, r)),
            2 => ui.scoped("search", |ui| self.search_page(ui, r)),
            _ => ui.scoped("settings", |ui| self.settings_page(ui, r)),
        });
        self.page_keys(ui);
    }

    fn destination(&mut self, ui: &mut Ui, page: usize, r: Rect) {
        let (icon, label) = PAGES[page];
        let tap = ui.tap(ui.id(("page", page)), r);
        let on = page == self.page;
        let pill = rect(r.x + (r.w - 56.0) / 2.0, r.y + 6.0, 56.0, 32.0);
        if on {
            ui.say(r, "Selected");
            ui.fill(pill, 16.0, ACCENT);
        } else if tap.over || tap.down {
            ui.fill(pill, 16.0, PRESSED);
        }
        if tap.focused {
            ui.border(pill, 16.0, if on { TEXT } else { MARK }, BORDER);
        }
        let color = if on { TEXT } else { DIM };
        ui.icon(pill, icon, 24.0, color);
        let below = rect(r.x, pill.bottom() + 4.0, r.w, 16.0);
        ui.label_at(below, label, Style::new(12.0), color, Align::Center);
        if tap.clicked {
            self.go(page);
            ui.again();
        }
    }

    fn page_keys(&mut self, ui: &mut Ui) {
        if ui.typing() {
            // Escape leaves a search field, back to the page's shortcuts.
            if ui.pressed(Key::Escape) {
                ui.unfocus();
            }
            return;
        }
        for (i, page) in self.menu.shown().into_iter().enumerate() {
            if ui.pressed(Key::Char((b'1' + i as u8) as char)) {
                self.go(page);
                ui.again();
            }
        }
        if ui.pressed(Key::Char('/')) {
            if self.page == 3 {
                self.go(2);
            }
            let page = ["feeds", "library", "search"][self.page];
            ui.scoped(page, |ui| ui.focus_on(ui.id("query")));
        }
        if ui.pressed(Key::Char('?')) {
            let mut keys = vec![
                ("1  2  3  4", "The pages, in the order of the menu"),
                ("/", "Search this page"),
                ("Esc", "Leave the search field"),
                ("Ctrl+=  Ctrl+-  Ctrl+0", "UI scale: larger, smaller, 100%"),
            ];
            match self.page {
                0 => keys.extend(feeds::KEYS),
                1 => keys.extend(library::KEYS),
                _ => {}
            }
            self.keys = Some(keys);
            ui.again();
        }
        match self.page {
            0 => self.feeds_keys(ui),
            1 => self.library_keys(ui),
            _ => {}
        }
    }
}

/// The list of keys; true when it should close.
fn shortcuts(ui: &mut Ui, keys: &Keys) -> bool {
    let mut close = false;
    let id = ui.id("shortcuts");
    close |= ui.modal(id, 520.0, |ui, r| {
        let mut c = Column::new(r);
        c.y += ui.title(c.rest(), "Keyboard shortcuts") + 12.0;
        for (key, what) in keys {
            let mut row = c.rest();
            let left = row.cut_left_of(170.0);
            let a = ui.paragraph(left, key, Style::new(14.0).bold(), TEXT, 9);
            let b = ui.paragraph(row, what, Style::new(14.0), DIM, 9);
            c.y += a.max(b) + 8.0;
        }
        c.y += 8.0;
        close |= ui.actions(c.take(40.0), &["Close"]).is_some();
        c.height()
    });
    close
}

impl Rect {
    /// Splits a strip of width `w` and some space off the left, whatever the
    /// height is.
    fn cut_left_of(&mut self, w: f32) -> Rect {
        let w = w.min(self.w * 0.45);
        let left = rect(self.x, self.y, w - 12.0, self.h);
        self.x += w;
        self.w -= w;
        left
    }
}

/// Runs `work` in the background, then `done` on the app.
pub fn action<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut App, T) + Send + 'static,
) {
    jobs::run(Kind::Action, move || {
        let result = work();
        jobs::reply(move |app: &mut App| done(app, result));
    });
}

/// The same for short writes to the database, which stay in order.
pub fn write<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&mut App, T) + Send + 'static,
) {
    jobs::run(Kind::Write, move || {
        let result = work();
        jobs::reply(move |app: &mut App| done(app, result));
    });
}

/// Stores a setting without waiting for whoever writes to the database.
pub fn save(key: &str, value: impl Into<String>) {
    let (key, value) = (key.to_string(), value.into());
    let shared = db::is_ours(&key);
    write(
        move || db::set_setting(&key, &value),
        move |app, result| match result {
            Ok(()) if shared => app.sync_in(3.0),
            Ok(()) => {}
            Err(e) => app.say(format!("Not saved: {e}")),
        },
    );
}

/// A time where the person is: seconds, minutes, hours, day, months since
/// January, years since 1900.
fn local(time: i64) -> [i32; 9] {
    #[repr(C)]
    #[derive(Default)]
    struct Time {
        fields: [i32; 9],
        rest: [usize; 4],
    }
    unsafe extern "C" {
        fn localtime_r(time: *const i64, result: *mut Time) -> *mut Time;
    }
    let mut t = Time::default();
    unsafe { localtime_r(&time, &mut t) };
    t.fields
}

fn day(time: i64) -> String {
    let [_, _, _, d, m, y, ..] = local(time);
    format!("{}-{:02}-{d:02}", y + 1900, m + 1)
}

/// The interface and the app, for the platform's shell to drive.
pub struct Shell {
    pub ui: Ui,
    pub app: App,
    start: std::time::Instant,
    /// The list of shapes and regions is older than what they show.
    stale: bool,
}

impl Shell {
    pub fn new(system: Box<dyn System>, data: &str, cache: &str) -> Result<Shell> {
        db::init(data, cache)?;
        let app = App::new();
        let mut ui = Ui::new(system);
        ui.square = db::setting("square").as_deref() == Some("1");
        ui.set_zoom(app.zoom as f32 / 100.0);
        let fonts = db::setting("fonts").unwrap_or_default();
        ui.fonts.known = serde_json::from_str(&fonts).unwrap_or_default();
        Ok(Shell {
            ui,
            app,
            start: std::time::Instant::now(),
            stale: true,
        })
    }

    fn pass(&mut self) -> bool {
        self.ui.begin();
        self.app.pass(&mut self.ui);
        self.ui.end()
    }

    /// Lists what the page `step` further on would show in `canvas`; false
    /// when some of that is still to come, None without such a page.
    #[cfg(feature = "kobo")]
    pub fn peek(&mut self, step: isize, canvas: &mut draw::Canvas) -> Option<bool> {
        let app = &self.app;
        let busy = app.keys.is_some() || app.reading.is_some() || app.device.is_open();
        if app.reader.is_none() || busy || self.ui.typing() || !self.ui.is_idle() {
            return None;
        }
        std::mem::swap(&mut self.ui.canvas, canvas);
        self.app.peek = step;
        self.pass();
        self.app.peek = 0;
        std::mem::swap(&mut self.ui.canvas, canvas);
        self.stale = true;
        self.app.found.take()
    }

    /// Hands an event to the interface; true when it has to be painted again.
    pub fn event(&mut self, event: Event) -> bool {
        self.ui.now = self.start.elapsed().as_secs_f64();
        if self.stale && !matches!(event, Event::Move(..) | Event::Wheel(..)) {
            self.settle();
        }
        if self.ui.event(event) {
            self.pass();
            self.stale = true;
        }
        self.stale |= self.ui.is_stale();
        self.stale
    }

    /// Does what a tap on a region does, for a screen reader.
    pub fn activate(&mut self, id: Id) {
        self.settle();
        self.ui.activate(id);
        self.pass();
        self.stale = true;
    }

    /// Keeps what would be lost when the app ends or is put aside.
    pub fn close(&mut self) {
        if let Some(mut reader) = self.app.reader.take() {
            reader.close(&self.app);
            self.app.reader = Some(reader);
        }
        if !PAPER {
            // Back from being put aside: another device may have been used.
            self.app.sync.due = 0.0;
        }
    }

    /// The window is looked at again.
    pub fn back(&mut self) {
        self.app.sync.back = true;
        self.stale = true;
    }

    /// Whether what is at the top of the window is light (iOS draws there).
    pub fn is_light(&self) -> bool {
        let reader = self.app.reader.as_ref();
        self.app.prefs.is_light() && reader.is_some_and(|r| !r.common.chrome)
    }

    /// Background work has news.
    pub fn news(&mut self) {
        for reply in jobs::replies() {
            reply(&mut self.app);
        }
        self.stale = true;
    }

    /// The time asked for through [`Shell::next`] has come.
    pub fn tick(&mut self) {
        self.ui.now = self.start.elapsed().as_secs_f64();
        if self.ui.tick() {
            self.pass();
        }
        self.stale = true;
    }

    /// When to call [`Shell::tick`].
    pub fn next(&self) -> Option<std::time::Instant> {
        let at = self.ui.next()?.max(0.0);
        Some(self.start + std::time::Duration::from_secs_f64(at))
    }

    /// Brings the list of shapes up to date.
    pub fn settle(&mut self) {
        self.ui.now = self.start.elapsed().as_secs_f64();
        for _ in 0..5 {
            if !self.pass() {
                break;
            }
        }
        self.stale = false;
        self.app.pictures.trim();
        if std::mem::take(&mut self.ui.fonts.learned) {
            save("fonts", self.ui.fonts.remembered());
        }
    }
}
