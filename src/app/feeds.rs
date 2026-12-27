//! The Feeds page.

use super::*;
use crate::feeds::{self as core, Feed, Feeds, Row, Scope, Show};

pub const KEYS: [(&str, &str); 9] = [
    ("j  k  ↓  ↑", "Next / previous article"),
    ("Enter  o", "Open"),
    ("m", "Read / unread"),
    ("s", "Star"),
    ("v", "Open in the browser"),
    ("r", "Sync"),
    ("Shift+A", "Mark all read"),
    ("u  a  f", "Show unread / all / starred"),
    ("e", "This feed: full text, rename, move, unsubscribe"),
];

const ROW: f32 = 92.0;
const PAGE: usize = 50;
/// Feeds are synced this often, in seconds.
const EVERY: f64 = 900.0;

/// The sign-in form of a feed server.
#[derive(Default)]
pub struct SignIn {
    url: Field,
    user: Field,
    password: Field,
    busy: bool,
    error: String,
}

enum Dialog {
    Add { url: Field, category: String },
    Feed { id: String, full: bool },
    Rename { id: String, name: Field },
    Move { id: String },
    Category { id: String, name: Field },
}

pub struct Page {
    pub signed_in: bool,
    pub sign_in: SignIn,
    list: Feeds,
    scope: Scope,
    show: Show,
    query: Field,
    rows: Vec<Row>,
    more: bool,
    selected: usize,
    syncing: bool,
    error: Option<String>,
    /// The list of feeds slides over a narrow window.
    drawer: bool,
    dialog: Option<Dialog>,
    /// When the next sync is due.
    due: f64,
    /// Scroll the selected row into view.
    follow: bool,
}

pub fn ago(time: i64) -> String {
    let minutes = (db::now() - time).max(0) / 60;
    match minutes {
        0..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        1440..43200 => format!("{}d", minutes / 1440),
        _ => day(time),
    }
}

/// Sends read and star changes; what fails waits for the next sync.
fn push(page: &mut Page) {
    page.count();
    // On their way, not waiting.
    page.list.pending = 0;
    jobs::run(Kind::Action, || {
        let _ = core::push();
        jobs::reply(|app: &mut App| app.feeds.count());
    });
}

pub fn mark(ids: Vec<i64>, read: Option<bool>, starred: Option<bool>) {
    write(
        move || core::mark(&ids, read, starred),
        |app, result| {
            if let Err(e) = result {
                app.say(e);
            }
            push(&mut app.feeds);
        },
    );
}

impl Page {
    pub fn new() -> Page {
        let mut page = Page {
            signed_in: false,
            sign_in: SignIn::default(),
            list: Feeds::default(),
            scope: Scope::All,
            show: Show::Unread,
            query: Field::default(),
            rows: vec![],
            more: false,
            selected: 0,
            syncing: false,
            error: None,
            drawer: false,
            dialog: None,
            due: 0.0,
            follow: false,
        };
        page.start();
        page
    }

    /// Called when the account changes, too.
    pub fn start(&mut self) {
        self.signed_in = db::setting("feeds_auth").is_some();
        self.due = 0.0;
        if self.signed_in {
            self.count();
        } else {
            self.list = Feeds::default();
        }
        self.load();
    }

    /// An article was read or starred elsewhere.
    pub fn changed(&mut self, row: &Row) {
        if let Some(i) = self.rows.iter().position(|r| r.id == row.id) {
            self.rows[i].read = row.read;
            self.rows[i].starred = row.starred;
            self.selected = i;
        }
    }

    pub fn count(&mut self) {
        if let Ok(list) = core::list() {
            self.list = list;
        }
    }

    fn load(&mut self) {
        self.selected = 0;
        self.rows.clear();
        self.more = true;
        self.load_more();
    }

    /// Asks for the same rows again, after a sync. The first row stays the
    /// selected one, whatever is new.
    pub(super) fn reload(&mut self) {
        let selected = self.rows.get(self.selected).map(|r| r.id);
        let selected = selected.filter(|_| self.selected > 0);
        let count = self.rows.len().max(PAGE);
        self.count();
        if let Ok(rows) = core::articles(&self.scope, self.show, &self.query.text, None, count) {
            self.more = rows.len() == count;
            self.rows = rows;
        }
        let at = self.rows.iter().position(|r| Some(r.id) == selected);
        self.selected = at.unwrap_or(self.selected.min(self.rows.len().max(1) - 1));
    }

    fn load_more(&mut self) {
        if !std::mem::take(&mut self.more) {
            return;
        }
        let last = self.rows.last().map(|r| (r.published, r.id));
        let q = &self.query.text;
        if let Ok(rows) = core::articles(&self.scope, self.show, q, last, PAGE) {
            self.more = rows.len() == PAGE;
            self.rows.extend(rows);
        }
    }

    /// The next articles of the list `rows` came from.
    pub fn after(&self, rows: &[Row]) -> Vec<Row> {
        let last = rows.last().filter(|_| rows.len() >= PAGE);
        let last = last.map(|r| (r.published, r.id));
        last.and_then(|last| {
            core::articles(&self.scope, self.show, &self.query.text, Some(last), PAGE).ok()
        })
        .unwrap_or_default()
    }

    fn feed(&self, id: &str) -> Option<&Feed> {
        self.list.feeds.iter().find(|f| f.id == id)
    }

    fn categories(&self) -> Vec<String> {
        let mut all: Vec<String> = vec![];
        for feed in &self.list.feeds {
            if !feed.category.is_empty() && !all.contains(&feed.category) {
                all.push(feed.category.clone());
            }
        }
        all
    }

    pub fn sync(&mut self) {
        if self.syncing || !self.signed_in {
            return;
        }
        self.syncing = true;
        action(core::sync, |app, result| {
            let page = &mut app.feeds;
            page.syncing = false;
            page.error = result.err().map(|e| e.to_string());
            page.reload();
        });
    }

    fn select(&mut self, by: isize) {
        let last = self.rows.len().max(1) - 1;
        self.selected = self.selected.saturating_add_signed(by).min(last);
        self.follow = true;
    }

    fn set_scope(&mut self, ui: &mut Ui, scope: Scope, show: Option<Show>) {
        self.scope = scope;
        self.show = show.unwrap_or(match self.show {
            Show::Starred => Show::Unread,
            other => other,
        });
        self.load();
        ui.set_offset(ui.id("articles"), 0.0);
    }
}

/// Fields and a button; true when signed in anew.
impl App {
    pub fn sign_in_form(&mut self, ui: &mut Ui, r: Rect) -> f32 {
        let mut c = Column::new(r);
        if self.page == 0 {
            c.y += ui.title(c.rest(), "Sign in to a feed server") + 4.0;
        }
        let text = "For servers with Google Reader's interface. Use the password your server has for apps.";
        c.y += ui.paragraph(c.rest(), text, Style::new(14.0), DIM, 9) + 12.0;
        if self.page == 0 {
            let label = "Use a brenReader Server instead";
            let mut place = c.take(40.0);
            place.w = ui.button_width(None, label);
            if ui.button(place, Kind_::Outlined, None, label) {
                self.go(3);
                ui.again();
                return c.height();
            }
        }
        c.y += 20.0;
        let form = &mut self.feeds.sign_in;
        let look = FieldLook::default();
        let address = FieldLook {
            label: "Server address",
            address: true,
            ..look
        };
        ui.field(ui.id("url"), c.take(52.0), &mut form.url, address);
        c.y += 14.0;
        let user = FieldLook {
            label: "User name",
            address: true,
            ..look
        };
        ui.field(ui.id("user"), c.take(52.0), &mut form.user, user);
        c.y += 14.0;
        let password = FieldLook {
            label: "API password",
            secret: true,
            ..look
        };
        let typed = ui.field(
            ui.id("password"),
            c.take(52.0),
            &mut form.password,
            password,
        );
        c.y += 12.0;
        if !form.error.is_empty() {
            c.y += ui.paragraph(c.rest(), &form.error, Style::new(14.0), URGENT, 9) + 12.0;
        }
        c.y += 4.0;
        let label = if form.busy {
            "Signing in…"
        } else {
            "Sign in"
        };
        let clicked = ui.button_if(c.take(44.0), Kind_::Filled, None, label, !form.busy);
        if (clicked || typed == Some(Typed::Submitted)) && !form.busy {
            form.busy = true;
            form.error.clear();
            let (url, user) = (form.url.text.clone(), form.user.text.trim().to_string());
            let password = form.password.text.clone();
            action(
                move || core::login(&url, &user, &password),
                |app, result| {
                    app.feeds.sign_in.busy = false;
                    match result {
                        Ok(()) => {
                            app.feeds.sign_in = SignIn::default();
                            app.feeds.start();
                            app.settings.load_account();
                        }
                        Err(e) => app.feeds.sign_in.error = e.to_string(),
                    }
                },
            );
        }
        c.height()
    }

    pub(super) fn feeds_page(&mut self, ui: &mut Ui, mut r: Rect) {
        if !self.feeds.signed_in {
            return ui.scroll_free(ui.id("sign in"), r, |ui, r| {
                self.sign_in_form(ui, middle(r, 468.0).inset(24.0, 24.0)) + 48.0
            });
        }
        if ui.now >= self.feeds.due {
            self.feeds.due = ui.now + EVERY;
            self.feeds.sync();
        }
        ui.wake_at(self.feeds.due);
        let wide = r.w >= 760.0;
        if wide {
            let side = r.cut_left(270.0);
            self.sidebar(ui, side);
            ui.fill(r.cut_left(BORDER), 0.0, LINE);
        }
        self.feeds_bar(ui, r.cut_top(BAR), wide);
        if page_search(ui, &mut r, &mut self.feeds.query, "Search articles") {
            self.feeds.load();
            ui.set_offset(ui.id("articles"), 0.0);
        }
        let page = &self.feeds;
        let mut state = vec![];
        if let Some(e) = &page.error {
            state.push(format!("Not synced: {e}."));
        }
        if page.list.pending > 0 {
            let changes = if page.list.pending == 1 {
                "change"
            } else {
                "changes"
            };
            state.push(format!("{} {changes} waiting to sync.", page.list.pending));
        }
        if !state.is_empty() {
            let place = rect(r.x + 14.0, r.y, r.w - 28.0, 0.0);
            let h = ui.paragraph(place, &state.join(" "), Style::new(12.0), DIM, 3);
            r.cut_top(h + 6.0);
        }
        page_line(ui, &mut r);
        let page = &self.feeds;
        if page.rows.is_empty() {
            let text = match page.show {
                _ if !page.query.text.is_empty() => "No matches.",
                _ if page.list.feeds.is_empty() => "No feeds yet.",
                Show::Unread => "Nothing unread.",
                _ => "No articles.",
            };
            ui.empty(r, icons::INBOX, text);
        }
        self.article_list(ui, r);
        if self.feeds.drawer && !wide {
            self.drawer(ui);
        }
        self.feed_dialogs(ui);
    }

    fn feeds_bar(&mut self, ui: &mut Ui, r: Rect, wide: bool) {
        let mut r = r.inset(8.0, 4.0);
        if !wide && ui.icon_button(r.cut_left(44.0), icons::MENU, "Feeds") {
            self.feeds.drawer = true;
            ui.again();
        }
        r.cut_left(8.0);
        let place = r.cut_right(44.0);
        if self.feeds.syncing {
            ui.busy(place);
        } else if ui.icon_button(place, icons::SYNC, "Sync (r)") {
            self.feeds.sync();
            ui.again();
        }
        if ui.icon_button(
            r.cut_right(44.0),
            icons::DONE_ALL,
            "Mark all read (Shift+A)",
        ) {
            self.ask_read_all(ui);
        }
        if self.feeds.show != Show::Starred {
            let place = r.cut_right(150.0).inset(4.0, 6.0);
            let on = (self.feeds.show == Show::All) as usize;
            let options = [('\0', "Unread"), ('\0', "All")];
            if let Some(i) = ui.segments(place, &options, on) {
                let scope = self.feeds.scope.clone();
                self.feeds
                    .set_scope(ui, scope, Some([Show::Unread, Show::All][i]));
            }
        }
        let feed = match &self.feeds.scope {
            Scope::Feed(id) if self.feeds.show != Show::Starred => self.feeds.feed(id),
            _ => None,
        };
        let title = match (&self.feeds.scope, self.feeds.show) {
            (_, Show::Starred) => "Starred".to_string(),
            (Scope::All, _) => "All articles".to_string(),
            (Scope::Category(name), _) => name.clone(),
            (Scope::Feed(_), _) => feed.map_or("Feed".into(), |f| f.title.clone()),
        };
        // A feed's title opens what can be done with it.
        let id = feed.map(|f| f.id.clone());
        let tapped = page_title(ui, r, &title, id.is_some());
        if let Some(id) = id.filter(|_| tapped.is_some()) {
            self.feed_menu(ui, id);
        }
    }

    fn feed_icon(&mut self, ui: &mut Ui, r: Rect, id: &str) {
        let url = self
            .feeds
            .feed(id)
            .map_or(String::new(), |f| f.icon.clone());
        if url.is_empty() {
            ui.icon(r, icons::RSS_FEED, r.w, DIM);
        } else {
            self.web_picture(ui, r, &url, 3.0);
        }
    }

    fn sidebar(&mut self, ui: &mut Ui, r: Rect) {
        // What each row is: an icon or a feed's id, title, count, indent.
        struct Entry {
            icon: Result<char, String>,
            title: String,
            count: usize,
            go: Option<(Scope, Option<Show>)>,
        }
        let list = &self.feeds.list;
        let entry = |icon, title: &str, count, go| Entry {
            icon,
            title: title.to_string(),
            count,
            go,
        };
        let mut all = vec![
            entry(
                Ok(icons::INBOX),
                "All articles",
                list.unread,
                Some((Scope::All, None)),
            ),
            entry(
                Ok(icons::STAR_BORDER),
                "Starred",
                list.starred,
                Some((Scope::All, Some(Show::Starred))),
            ),
        ];
        let mut seen: Vec<&str> = vec![];
        for feed in &list.feeds {
            if seen.contains(&feed.category.as_str()) {
                continue;
            }
            seen.push(&feed.category);
            let inside = || list.feeds.iter().filter(|f| f.category == feed.category);
            if !feed.category.is_empty() {
                let go = Some((Scope::Category(feed.category.clone()), None));
                let count = inside().map(|f| f.unread).sum();
                all.push(entry(Ok(icons::FOLDER), &feed.category, count, go));
            }
            for f in inside() {
                let go = Some((Scope::Feed(f.id.clone()), None));
                all.push(entry(Err(f.id.clone()), &f.title, f.unread, go));
            }
        }
        all.push(entry(Ok(icons::ADD), "Add a feed", 0, None));
        const H: f32 = 42.0;
        let starred = self.feeds.show == Show::Starred;
        let height = all.len() as f32 * H + 8.0;
        ui.rows(ui.id("sidebar"), H);
        ui.scroll(ui.id("sidebar"), r, height, |ui, r| {
            for (i, entry) in all.into_iter().enumerate() {
                let place = rect(r.x, r.y + 4.0 + i as f32 * H, r.w, H);
                let selected = match &entry.go {
                    Some((_, Some(Show::Starred))) => starred,
                    Some((scope, _)) => !starred && *scope == self.feeds.scope,
                    None => false,
                };
                let tap = ui.row(ui.id(("entry", i)), place, selected);
                if !ui.sees(place) {
                    continue;
                }
                let mut inside = place.inset(14.0, 0.0);
                if entry.icon.is_err() && seen_category(&self.feeds, &entry.icon) {
                    inside.cut_left(16.0);
                }
                let icon = inside.cut_left(28.0);
                let icon = rect(icon.x, icon.y + 12.0, 18.0, 18.0);
                match &entry.icon {
                    Ok(c) => ui.icon(icon, *c, 18.0, if selected { TEXT } else { DIM }),
                    Err(id) => self.feed_icon(ui, icon, id),
                }
                if entry.count > 0 {
                    let count = entry.count.to_string();
                    let width = ui.fonts.width(Style::new(12.0), &count) + 1.0;
                    ui.label(inside.cut_right(width), &count, Style::new(12.0), TEXT);
                    inside.cut_right(8.0);
                }
                ui.label(inside, &entry.title, Style::new(14.0), TEXT);
                if tap.secondary
                    && let Err(id) = entry.icon
                {
                    self.feeds.drawer = false;
                    self.feed_menu(ui, id);
                } else if tap.clicked {
                    self.feeds.drawer = false;
                    match entry.go {
                        Some((scope, show)) => self.feeds.set_scope(ui, scope, show),
                        None => {
                            let category = self.feeds.categories().first().cloned();
                            self.feeds.dialog = Some(Dialog::Add {
                                url: Field::default(),
                                category: category.unwrap_or_default(),
                            });
                            ui.focus_on(dialog_id("address"));
                        }
                    }
                    ui.again();
                }
            }
        });
    }

    fn drawer(&mut self, ui: &mut Ui) {
        let mut closed = false;
        ui.above(|ui| {
            let window = ui.window();
            if !PAPER {
                ui.fill(window, 0.0, 0x8a000000);
            }
            closed = ui.sense(ui.id("beside"), window, TAP).clicked;
            let mut r = window;
            r = r.cut_left(304.0f32.min(window.w - 56.0) + ui.insets[3]);
            ui.sense(ui.id("drawer"), r, DRAG);
            ui.fill(r, 0.0, BACK);
            ui.fill(rect(r.right(), r.y, BORDER, r.h), 0.0, LINE);
            r.cut_left(ui.insets[3]);
            r.cut_top(ui.insets[0]);
            r.cut_bottom(ui.insets[2]);
            self.sidebar(ui, r);
            closed |= ui.pressed(Key::Escape);
        });
        if closed {
            self.feeds.drawer = false;
            ui.again();
        }
    }

    fn article_list(&mut self, ui: &mut Ui, r: Rect) {
        let list = ui.id("articles");
        let count = self.feeds.rows.len();
        if std::mem::take(&mut self.feeds.follow) {
            let (top, at) = (self.feeds.selected as f32 * ROW, ui.offset(list));
            if top < at {
                ui.set_offset(list, top);
            } else if top + ROW > at + r.h {
                ui.set_offset(list, top + ROW - r.h);
            }
        }
        if ui.pulled(list) {
            self.feeds.sync();
        }
        let mut open = None;
        ui.rows(list, ROW);
        ui.scroll(list, r, count as f32 * ROW, |ui, all| {
            let first = ((r.y - all.y) / ROW) as usize;
            let last = ((r.bottom() - all.y) / ROW).ceil() as usize;
            for i in first..last.min(count) {
                let place = rect(r.x, all.y + i as f32 * ROW, r.w, ROW);
                if self.article_row(ui, place, i) {
                    open = Some(i);
                }
            }
            if last + 8 > count && self.feeds.more {
                self.feeds.load_more();
                ui.again();
            }
        });
        if let Some(i) = open {
            self.open_selected(i);
            ui.again();
        }
    }

    fn open_selected(&mut self, i: usize) {
        if i < self.feeds.rows.len() {
            self.feeds.selected = i;
            self.open_article(self.feeds.rows.clone(), i);
        }
    }

    fn article_row(&mut self, ui: &mut Ui, r: Rect, i: usize) -> bool {
        let row = self.feeds.rows[i].clone();
        let id = ui.id(("article", row.id));
        let selected = i == self.feeds.selected && !ui.phone && !PAPER;
        let tap = ui.sense(id, r, TAP | DRAG | if selected { HERE } else { 0 });
        let mut place = r;
        if let Some(drag) = ui.drag(id) {
            // Swiped right for read, left for a star.
            let by = drag.at.0 - drag.start.0;
            if drag.done && by.abs() > r.w * 0.3 {
                self.flip(ui, i, by > 0.0);
            } else if !drag.done && !PAPER {
                ui.swipe = Some((id, by));
            }
            ui.again();
        }
        if let Some((_, by)) = ui.swipe.filter(|s| s.0 == id) {
            ui.fill(r, 0.0, ACCENT);
            let icon = match (by > 0.0, row.read, row.starred) {
                (true, true, _) => icons::MARK_EMAIL_UNREAD,
                (true, false, _) => icons::DONE,
                (_, _, true) => icons::STAR_BORDER,
                _ => icons::STAR,
            };
            let x = if by > 0.0 {
                r.x + 16.0
            } else {
                r.right() - 40.0
            };
            ui.icon(rect(x, r.y, 24.0, r.h), icon, 24.0, TEXT);
            place = r.moved(by, 0.0);
            ui.fill(place, 0.0, BACK);
        }
        if selected {
            ui.fill(place, 0.0, ACCENT);
        } else if tap.over || tap.down {
            ui.fill(place, 0.0, HOVER);
        }
        ui.fill(rect(place.x, place.bottom() - 1.0, place.w, 1.0), 0.0, LINE);
        let mut inside = place.inset(14.0, 8.0);
        if !row.thumb.is_empty() {
            let thumb = inside.cut_right(68.0);
            self.web_picture(
                ui,
                rect(thumb.x, thumb.y + 4.0, 68.0, 68.0),
                &row.thumb,
                8.0,
            );
            inside.cut_right(12.0);
        }
        let color = if row.read { DIM } else { TEXT };
        let more = if selected { TEXT } else { DIM };
        let style = Style {
            bold: !row.read,
            ..Style::new(15.0)
        };
        let shape = Shape {
            lines: 2,
            line_height: 1.2,
            ..Shape::new(inside.w)
        };
        let run = Run::new(row.title.len(), style, color);
        let title = ui.fonts.layout(&row.title, &[run], shape);
        ui.draw(&title, inside.x, inside.y);
        if !row.read {
            ui.say(place, "Unread");
        }
        ui.say(place, &row.title);
        inside.cut_top(title.height + 1.0);
        let mut line = inside.cut_top(17.0);
        let icon = line.cut_left(20.0);
        self.feed_icon(ui, rect(icon.x, icon.y + 1.5, 14.0, 14.0), &row.feed);
        let by = format!("{} · {}", row.feed_title, ago(row.published));
        let star = if row.starred { 20.0 } else { 0.0 };
        let mut text = line;
        text.w -= star;
        let width = ui.label(text, &by, Style::new(12.0), more);
        if row.starred {
            let place = rect(text.x + width + 6.0, line.y + 1.5, 14.0, 14.0);
            ui.icon(place, icons::STAR, 14.0, TEXT);
            ui.say(place, "Starred");
        }
        inside.cut_top(2.0);
        let shape = Shape {
            lines: if title.lines.len() > 1 { 1 } else { 2 },
            line_height: 1.25,
            ..Shape::new(inside.w)
        };
        let run = Run::new(row.excerpt.len(), Style::new(13.0), more);
        let excerpt = ui.fonts.layout(&row.excerpt, &[run], shape);
        ui.draw(&excerpt, inside.x, inside.y);
        ui.say(place, &row.excerpt);
        tap.clicked
    }

    /// Turns read or starred around for a row.
    fn flip(&mut self, ui: &mut Ui, i: usize, read: bool) {
        let Some(row) = self.feeds.rows.get_mut(i) else {
            return;
        };
        if read {
            row.read = !row.read;
            mark(vec![row.id], Some(row.read), None);
        } else {
            row.starred = !row.starred;
            mark(vec![row.id], None, Some(row.starred));
        }
        ui.again();
    }

    fn ask_read_all(&mut self, ui: &mut Ui) {
        let what = match &self.feeds.scope {
            _ if !self.feeds.query.text.is_empty() => "that match".to_string(),
            _ if self.feeds.show == Show::Starred => "in “Starred”".to_string(),
            Scope::Feed(_) => "in this feed".to_string(),
            Scope::Category(name) => format!("in “{name}”"),
            Scope::All => "in every feed".to_string(),
        };
        let text = format!("Mark all articles {what} as read?");
        ui.ask(dialog_id("read all"), &text, "Mark read");
    }

    fn feed_menu(&mut self, ui: &mut Ui, id: String) {
        let full = core::is_full(&id);
        self.feeds.dialog = Some(Dialog::Feed { id, full });
        ui.again();
    }

    fn feed_dialogs(&mut self, ui: &mut Ui) {
        if ui.chosen(dialog_id("read all")).is_some() {
            let (scope, show) = (self.feeds.scope.clone(), self.feeds.show);
            let q = self.feeds.query.text.clone();
            action(
                move || core::read_all(&scope, show, &q),
                |app, result| {
                    if let Err(e) = result {
                        app.say(e);
                    }
                    app.feeds.reload();
                    push(&mut app.feeds);
                },
            );
        }
        let Some(mut dialog) = self.feeds.dialog.take() else {
            return;
        };
        let mut next = None;
        let mut close = false;
        match &mut dialog {
            Dialog::Add { url, category } => {
                let categories = self.feeds.categories();
                let mut add = false;
                close = ui.modal(dialog_id("add"), 468.0, |ui, r| {
                    let mut c = Column::new(r);
                    c.y += ui.title(c.rest(), "Add a feed") + 20.0;
                    let look = FieldLook {
                        label: "Feed or website address",
                        address: true,
                        ..Default::default()
                    };
                    let typed = ui.field(dialog_id("address"), c.take(52.0), url, look);
                    add = typed == Some(Typed::Submitted);
                    if !categories.is_empty() {
                        c.y += 16.0;
                        let place = c.take(52.0);
                        if let Some(id) = ui.choice(place, "Category", category) {
                            let items = categories.iter().enumerate().map(|(value, c)| MenuItem {
                                icon: '\0',
                                label: c.clone(),
                                value,
                            });
                            let on = categories.iter().position(|c| c == category);
                            ui.menu(id, place, items.collect(), on.or(Some(0)));
                        }
                        let id = ui.id(("choice", "Category"));
                        if let Some(i) = ui.chosen(id) {
                            *category = categories[i].clone();
                            ui.again();
                        }
                    }
                    c.y += 20.0;
                    match ui.actions(c.take(40.0), &["Cancel", "Add"]) {
                        Some(0) => next = Some(None),
                        Some(_) => add = true,
                        None => {}
                    }
                    c.height()
                });
                if add && !url.text.trim().is_empty() {
                    close = true;
                    let (url, category) = (url.text.clone(), category.clone());
                    self.say("Adding…");
                    action(
                        move || core::subscribe(&url, &category),
                        |app, result| match result {
                            Ok(id) => {
                                app.feeds.count();
                                let title = app.feeds.feed(&id).map(|f| f.title.clone());
                                app.say(format!(
                                    "Added {}",
                                    title.as_deref().unwrap_or("the feed")
                                ));
                                app.feeds.scope = Scope::Feed(id);
                                app.feeds.load();
                                app.feeds.sync();
                            }
                            Err(e) => app.say(format!("Could not add the feed: {e}")),
                        },
                    );
                }
            }
            Dialog::Feed { id, full } => {
                let Some(feed) = self.feeds.feed(id).cloned() else {
                    return;
                };
                close = ui.sheet(dialog_id("feed"), 560.0, |ui, r| {
                    let mut c = Column::new(r);
                    let mut head = c.rest();
                    head.h = 28.0;
                    let icon = head.cut_left(36.0);
                    self.feed_icon(ui, rect(icon.x, icon.y + 2.0, 24.0, 24.0), id);
                    c.y += ui.title(head, &feed.title).max(28.0);
                    if !feed.site.is_empty() {
                        let host = host(&feed.site);
                        c.y += ui.paragraph(c.rest(), &host, Style::new(14.0), DIM, 1);
                    }
                    c.y += 8.0;
                    let place = c.take(64.0).inset(-13.0, 0.0);
                    if full_switch(ui, place, *full) {
                        *full = !*full;
                        save(&format!("fulltext:{id}"), if *full { "1" } else { "0" });
                        ui.again();
                    }
                    c.y += 8.0;
                    let mut wrap = Wrap::new(c.rest(), 40.0);
                    let labels = ["Rename", "Move to category", "Mark all read", "Unsubscribe"];
                    match wrap.buttons(ui, &labels, Kind_::Outlined) {
                        Some(0) => {
                            let mut name = Field::new(&*feed.title);
                            name.select_all();
                            next = Some(Some(Dialog::Rename { id: id.clone(), name }));
                            ui.focus_on(dialog_id("name"));
                        }
                        Some(1) => next = Some(Some(Dialog::Move { id: id.clone() })),
                        Some(2) => {
                            next = Some(None);
                            self.feeds.scope = Scope::Feed(id.clone());
                            self.feeds.load();
                            self.ask_read_all(ui);
                        }
                        Some(_) => {
                            let text = format!(
                                "Unsubscribe from “{}”? The server deletes its articles. Highlights and notes are kept.",
                                feed.title
                            );
                            ui.ask(dialog_id("unsubscribe"), &text, "Unsubscribe");
                        }
                        None => {}
                    }
                    wrap.bottom() - r.y
                });
                if ui.chosen(dialog_id("unsubscribe")).is_some() {
                    close = true;
                    let id = id.clone();
                    action(
                        move || (core::unsubscribe(&id), id),
                        |app, (result, id)| {
                            match result {
                                Err(e) => app.say(format!("Not unsubscribed: {e}")),
                                Ok(()) if app.feeds.scope == Scope::Feed(id) => {
                                    app.feeds.scope = Scope::All;
                                }
                                Ok(()) => {}
                            }
                            app.feeds.reload();
                        },
                    );
                }
            }
            Dialog::Rename { id, name } => match ask_text(ui, "Rename", "Save", name) {
                Some(true) => {
                    close = true;
                    let title = name.text.trim().to_string();
                    if !title.is_empty() {
                        self.edit_feed(id.clone(), title, String::new(), "Renamed".into());
                    }
                }
                Some(false) => close = true,
                None => {}
            },
            Dialog::Category { id, name } => match ask_text(ui, "New category", "Move", name) {
                Some(true) => {
                    close = true;
                    let category = name.text.trim().to_string();
                    if !category.is_empty() {
                        let done = format!("Moved to {category}");
                        self.edit_feed(id.clone(), String::new(), category, done);
                    }
                }
                Some(false) => close = true,
                None => {}
            },
            Dialog::Move { id } => {
                let current = self.feeds.feed(id).map(|f| f.category.clone());
                let mut all = self.feeds.categories();
                all.push("New category…".into());
                close = ui.modal(dialog_id("move"), 360.0, |ui, r| {
                    let mut c = Column::new(r);
                    c.y += ui.title(c.rest(), "Move to category") + 12.0;
                    for (i, name) in all.iter().enumerate() {
                        let place = c.take(44.0).inset(-21.0, 0.0);
                        let tap = ui.row(ui.id(("category", i)), place, false);
                        let mut inside = place.inset(21.0, 0.0);
                        if Some(name) == current.as_ref() {
                            ui.icon(inside.cut_right(24.0), icons::CHECK, 20.0, TEXT);
                        }
                        ui.label(inside, name, Style::new(15.0), TEXT);
                        if !tap.clicked {
                            continue;
                        }
                        next = Some(None);
                        if i + 1 == all.len() {
                            next = Some(Some(Dialog::Category {
                                id: id.clone(),
                                name: Field::default(),
                            }));
                            ui.focus_on(dialog_id("name"));
                        } else if Some(name) != current.as_ref() {
                            let done = format!("Moved to {name}");
                            self.edit_feed(id.clone(), String::new(), name.clone(), done);
                        }
                    }
                    c.height()
                });
            }
        }
        match next {
            Some(next) => {
                self.feeds.dialog = next;
                ui.again();
            }
            None if close => ui.again(),
            None => self.feeds.dialog = Some(dialog),
        }
    }

    fn edit_feed(&mut self, id: String, title: String, category: String, done: String) {
        action(
            move || core::edit(&id, &title, &category),
            |app, result| {
                match result {
                    Ok(()) => app.say(done),
                    Err(e) => app.say(format!("Not changed: {e}")),
                }
                app.feeds.reload();
            },
        );
    }

    pub(super) fn feeds_keys(&mut self, ui: &mut Ui) {
        if !self.feeds.signed_in {
            return;
        }
        let at = self.feeds.selected;
        let mut pressed = |keys: &[Key]| keys.iter().any(|k| ui.pressed(*k));
        if pressed(&[Key::Char('j'), Key::Down]) {
            self.feeds.select(1);
        } else if pressed(&[Key::Char('k'), Key::Up]) {
            self.feeds.select(-1);
        } else if pressed(&[Key::Char('o'), Key::Enter]) {
            self.open_selected(at);
        } else if pressed(&[Key::Char('m')]) {
            self.flip(ui, at, true);
        } else if pressed(&[Key::Char('s')]) {
            self.flip(ui, at, false);
        } else if pressed(&[Key::Char('v')]) {
            let id = self.feeds.rows.get(at).map(|r| r.id);
            if let Some(url) = id
                .and_then(|id| core::article(id, false).ok())
                .map(|a| a.url)
            {
                ui.system.open(&url);
            }
        } else if pressed(&[Key::Char('r')]) {
            self.feeds.sync();
        } else if pressed(&[Key::Char('A')]) {
            self.ask_read_all(ui);
        } else if pressed(&[Key::Char('u')]) {
            let scope = self.feeds.scope.clone();
            self.feeds.set_scope(ui, scope, Some(Show::Unread));
        } else if pressed(&[Key::Char('a')]) {
            let scope = self.feeds.scope.clone();
            self.feeds.set_scope(ui, scope, Some(Show::All));
        } else if pressed(&[Key::Char('f')]) {
            self.feeds.set_scope(ui, Scope::All, Some(Show::Starred));
        } else if pressed(&[Key::Char('e')]) {
            let id = match &self.feeds.scope {
                Scope::Feed(id) => Some(id.clone()),
                _ => self.feeds.rows.get(at).map(|r| r.feed.clone()),
            };
            if let Some(id) = id {
                self.feed_menu(ui, id);
            }
        } else {
            return;
        }
        ui.again();
    }
}

/// Whether a feed always loads the full text; true when that is to change.
pub fn full_switch(ui: &mut Ui, r: Rect, on: bool) -> bool {
    let label = "Always load the full text";
    let more = "For feeds that only send a summary; also kept for reading offline.";
    ui.switch(ui.id("full"), r, on, label, more)
}

fn seen_category(page: &Page, icon: &Result<char, String>) -> bool {
    let feed = icon.as_ref().err().and_then(|id| page.feed(id));
    feed.is_some_and(|f| !f.category.is_empty())
}

pub fn host(url: &str) -> String {
    crate::address::host(url).unwrap_or_else(|| url.to_string())
}

/// Ids of dialogs, the same wherever they are opened from.
pub fn dialog_id(name: &str) -> Id {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    ("dialog", name).hash(&mut hasher);
    hasher.finish() | 1
}

/// Asks for one line: true to go on with it, false to leave.
pub fn ask_text(ui: &mut Ui, title: &str, action: &str, field: &mut Field) -> Option<bool> {
    let mut answer = None;
    let closed = ui.modal(dialog_id("text"), 420.0, |ui, r| {
        let mut c = Column::new(r);
        c.y += ui.title(c.rest(), title) + 16.0;
        let look = FieldLook::default();
        if ui.field(dialog_id("name"), c.take(52.0), field, look) == Some(Typed::Submitted) {
            answer = Some(true);
        }
        c.y += 20.0;
        if let Some(i) = ui.actions(c.take(40.0), &["Cancel", action]) {
            answer = Some(i == 1);
        }
        c.height()
    });
    if closed { Some(false) } else { answer }
}
