//! What the readers share: the bars, marks, sheets and going back.

use serde_json::{Value, json};

use super::feeds::{ask_text, dialog_id};
use super::prefs::HIGHLIGHTS;
use super::*;
use crate::book::Toc;
use crate::library::{self as core, Mark};
use crate::lookup::Found;

pub enum View {
    Flow(Box<super::flow::Flow>),
    Pages(Box<super::paged::Paged>),
}

pub struct Reader {
    pub common: Common,
    pub view: View,
}

/// Text found in a book: where it is, and the words around it.
pub struct Match {
    pub place: (usize, usize, usize, usize),
    pub text: String,
}

pub enum Sheet {
    Contents,
    Marks,
    /// A note for a mark, or for a selection that becomes one.
    Note(Option<i64>, Field),
    Search(Field),
    Matches(String, Vec<Match>),
    Lookup(String, Option<Result<Found, String>>),
    /// A footnote, and where the whole of it is.
    Footnote(String, (usize, usize)),
    Page(Field),
    Mark(i64),
}

/// What the person wants the reader to do; the view decides how.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Do {
    Search,
    Contents,
    Bookmark,
    Marks,
    Settings,
    RightToLeft,
    Previous,
    Next,
    Star,
    Full,
    Browser,
    CopyLink,
    Unread,
    /// Light, Wi-Fi and the like.
    Device,
}

pub struct Common {
    /// Key for marks: `b` or `a`, then the book's or article's id.
    pub doc: String,
    pub title: String,
    pub toc: Vec<Toc>,
    pub marks: Vec<Mark>,
    pub chrome: bool,
    pub sheet: Option<Sheet>,
    /// What to call the place before the last jump, and how far the reader
    /// has moved since: the button goes once a few pages are read.
    pub back: Option<String>,
    pub since: u32,
    /// The place is this reader's own: a book that was only opened and closed
    /// keeps the one it had, which another device may have moved on.
    pub touched: bool,
    /// When to keep the place.
    pub save_at: Option<f64>,
    actions: Vec<Do>,
}

/// What a selection is to become.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Act {
    Highlight,
    Note,
    Copy,
    LookUp,
    Clear,
}

/// What came of the sheets in this pass.
#[derive(Default)]
pub struct Answers {
    pub act: Option<Do>,
    pub go: Option<(usize, usize, usize)>,
    pub found: Option<Match>,
    /// Search for this, or go to this page.
    pub text: Option<String>,
    /// The note for the selection.
    pub note: Option<String>,
}

pub fn color_of(mark: &Mark) -> u32 {
    let name = mark.pos["color"].as_str().unwrap_or("blue");
    HIGHLIGHTS
        .iter()
        .find(|h| h.0 == name)
        .map_or(ACCENT, |h| h.1)
}

/// Whole numbers in a saved place.
pub fn number(place: &Value, key: &str) -> usize {
    place[key].as_f64().unwrap_or(0.0).max(0.0) as usize
}

/// Rewrites the Markdown notes when an export folder is set.
fn export() {
    jobs::run(Kind::Action, || {
        let dir = db::setting("export_dir").unwrap_or_default();
        if !dir.is_empty()
            && let Err(e) = core::export(std::path::Path::new(&dir))
        {
            jobs::reply(move |app: &mut App| app.say(format!("Export failed: {e}")));
        }
    });
}

impl Common {
    pub fn new(doc: String, title: String, toc: Vec<Toc>) -> Common {
        Common {
            marks: core::marks(Some(&doc)).unwrap_or_default(),
            doc,
            title,
            toc,
            chrome: false,
            sheet: None,
            back: None,
            since: 0,
            touched: false,
            save_at: None,
            actions: vec![],
        }
    }

    /// Nothing is open over the page.
    #[cfg(feature = "kobo")]
    pub fn is_bare(&self) -> bool {
        self.sheet.is_none() && !self.chrome
    }

    pub fn moved(&mut self, ui: &Ui) {
        self.touched = true;
        self.save_at = Some(ui.now + 0.6);
    }

    /// Keeps a place in a book or article, and tells what is kept if it was
    /// this reader's own: nothing of an article that was read to its end, it
    /// begins at the start again.
    pub fn save(&mut self, mut place: Value, progress: f32) -> Option<Value> {
        self.save_at = None;
        // From here on another device may have the last word.
        if !std::mem::take(&mut self.touched) {
            return None;
        }
        let (book, id) = self.doc.split_at_checked(1)?;
        let (book, id) = (book == "b", id.parse().ok()?);
        let start = number(&place, "b") + number(&place, "o") == 0;
        if !book && (start || progress >= 0.99) {
            place = Value::Null;
        }
        let kept = place.clone();
        write(
            move || match book {
                true => core::set_position(id, &place, progress as f64),
                false => crate::feeds::set_position(id, &place),
            },
            |app, result| match result {
                Ok(()) => app.sync_in(60.0),
                Err(e) => app.say(format!("Place not saved: {e}")),
            },
        );
        Some(kept)
    }

    pub fn add_mark(&mut self, app: &mut App, bookmark: bool, pos: Value, text: &str, note: &str) {
        match core::mark_add(&self.doc, bookmark, &pos, text, note) {
            Ok(id) => self.marks.push(Mark {
                id,
                doc: self.doc.clone(),
                bookmark,
                pos,
                text: text.into(),
                note: note.into(),
                created: db::now(),
            }),
            Err(e) => return app.say(format!("Not kept: {e}")),
        }
        export();
        app.sync_in(3.0);
    }

    fn change_mark(&mut self, app: &mut App, id: i64, change: impl FnOnce(&mut Mark)) {
        if let Some(mark) = self.marks.iter_mut().find(|m| m.id == id) {
            change(mark);
            if let Err(e) = core::mark_update(mark) {
                app.say(format!("Not kept: {e}"));
            }
            export();
            app.sync_in(3.0);
        }
    }

    fn drop_mark(&mut self, app: &mut App, id: i64) {
        if let Err(e) = core::mark_delete(id) {
            return app.say(format!("Not deleted: {e}"));
        }
        self.marks.retain(|m| m.id != id);
        export();
        app.sync_in(3.0);
    }

    /// A mark with a note is asked about first: the note goes with it.
    pub fn delete_mark(&mut self, app: &mut App, ui: &mut Ui, id: i64) {
        let Some(mark) = self.marks.iter().find(|m| m.id == id) else {
            return;
        };
        if mark.note.trim().is_empty() {
            self.drop_mark(app, id);
            ui.again();
            return;
        }
        let what = if mark.bookmark {
            "bookmark"
        } else {
            "highlight"
        };
        let text = format!("Delete this {what} and its note?");
        ui.ask(dialog_id("delete mark") ^ (id as u64) << 1, &text, "Delete");
    }

    pub fn look_up(&mut self, text: &str) {
        let q = text.trim().to_string();
        self.sheet = Some(Sheet::Lookup(q.clone(), None));
        action(
            move || crate::lookup::lookup(&q).map_err(|e| e.to_string()),
            |app, result| {
                let reader = app.reader.as_mut();
                if let Some(Sheet::Lookup(_, found)) = reader.and_then(|r| r.common.sheet.as_mut())
                {
                    *found = Some(result);
                }
            },
        );
    }

    /// The window without its edges, and above the status line.
    pub fn body(ui: &Ui) -> Rect {
        let mut r = ui.window();
        r.cut_top(ui.insets[0]);
        r.cut_right(ui.insets[1]);
        r.cut_bottom(ui.insets[2] + 22.0);
        r.cut_left(ui.insets[3]);
        r
    }

    pub fn status(&self, app: &App, ui: &mut Ui, text: &str) {
        let body = Common::body(ui);
        let line = rect(body.x + 8.0, body.bottom(), body.w - 16.0, 22.0);
        ui.apart = true;
        ui.label_at(line, text, Style::new(12.0), app.prefs.dim(), Align::Center);
        ui.apart = false;
    }

    /// The bar at the top: back, title, and as many buttons as fit; the rest
    /// go in a menu. None leaves the reader.
    pub fn top_bar(
        &mut self,
        ui: &mut Ui,
        actions: &[(Do, char, &str, bool)],
    ) -> Option<Option<Do>> {
        const B: f32 = 48.0;
        let body = Common::body(ui);
        let mut r = rect(body.x, body.y, body.w, 56.0);
        let full = rect(0.0, 0.0, ui.width, r.bottom());
        ui.sense(ui.id("top bar"), full, DRAG);
        ui.fill(full, 0.0, BACK);
        ui.line(rect(0.0, r.bottom(), ui.width, EDGE));
        r = r.inset(4.0, 0.0);
        if ui.icon_button(r.cut_left(B), icons::ARROW_BACK, "Back") {
            return Some(None);
        }
        let room = ((r.w - 96.0) / B).max(0.0) as usize;
        let fit = if room < actions.len() {
            room.max(1) - 1
        } else {
            actions.len()
        };
        let mut buttons = r.cut_right((fit + (fit < actions.len()) as usize) as f32 * B);
        let mut chosen = None;
        for (act, icon, label, on) in &actions[..fit] {
            let place = buttons.cut_left(B);
            let round = place.center(40.0, 40.0);
            if *on {
                ui.fill(round, 20.0, ACCENT);
            }
            let tap = ui.icon_tap(place, *icon, label, TEXT);
            if *on && tap.focused {
                ui.border(round, 20.0, TEXT, BORDER);
            }
            if tap.clicked {
                chosen = Some(Some(*act));
            }
        }
        let more = ui.id("more");
        if fit < actions.len() {
            let place = buttons.cut_left(B);
            if ui.icon_button(place, icons::MORE_VERT, "More") {
                let rest = actions[fit..].iter().enumerate();
                let items = rest.map(|(value, a)| MenuItem {
                    icon: a.1,
                    label: a.2.into(),
                    value,
                });
                self.actions = actions[fit..].iter().map(|a| a.0).collect();
                ui.menu(more, place, items.collect(), None);
            }
        }
        if let Some(i) = ui.chosen(more) {
            chosen = self.actions.get(i).map(|a| Some(*a));
        }
        r.cut_left(8.0);
        ui.label(r, &self.title.clone(), Style::new(16.0).bold(), TEXT);
        chosen
    }

    /// Where the bar at the bottom puts its slider.
    pub fn bottom_bar(ui: &mut Ui) -> Rect {
        let body = Common::body(ui);
        let y = body.bottom() + 22.0 - 48.0;
        let full = rect(0.0, y, ui.width, ui.height - y);
        ui.sense(ui.id("bottom bar"), full, DRAG);
        ui.fill(full, 0.0, BACK);
        ui.line(rect(0.0, y - EDGE, ui.width, EDGE));
        rect(body.x, y, body.w, 48.0).inset(8.0, 0.0)
    }

    /// What can be done with a selection. An area of a picture has no text
    /// to copy or look up.
    pub fn selection_bar(&self, ui: &mut Ui, text: bool) -> Option<Act> {
        let all = [
            (Act::Highlight, icons::BORDER_COLOR, "Highlight"),
            (Act::Note, icons::EDIT_NOTE, "Note"),
            (Act::Copy, icons::COPY, "Copy"),
            (Act::LookUp, icons::TRAVEL_EXPLORE, "Look up"),
            (Act::Clear, icons::CLOSE, "Cancel"),
        ];
        let shown = all
            .iter()
            .filter(|a| text || !matches!(a.0, Act::Copy | Act::LookUp));
        let shown: Vec<_> = shown.collect();
        let body = Common::body(ui);
        let each = ((body.w - 24.0) / shown.len() as f32).min(118.0);
        let labels = each >= 108.0;
        let each = if labels { each } else { each.min(56.0) };
        let width = each * shown.len() as f32 + 8.0;
        let bar = rect(
            body.x + (body.w - width) / 2.0,
            body.bottom() + 22.0 - 64.0 - 52.0,
            width,
            52.0,
        );
        ui.sense(ui.id("selection"), bar, DRAG);
        ui.fill(bar, 26.0, CARD);
        ui.edge(bar, 26.0, false);
        let mut r = bar.inset(4.0, 6.0);
        let mut chosen = None;
        for (act, icon, label) in shown {
            let place = r.cut_left(each);
            let clicked = match labels {
                true => ui.button(place, Kind_::Plain, Some(*icon), label),
                false => ui.icon_button(place, *icon, label),
            };
            if clicked {
                chosen = Some(*act);
            }
        }
        chosen
    }

    /// Leads back to where reading was before a jump.
    pub fn back_chip(&self, ui: &mut Ui) -> bool {
        let Some(label) = self.back.as_ref().filter(|_| self.since < 6) else {
            return false;
        };
        let body = Common::body(ui);
        let width = ui.button_width(Some(icons::UNDO), label);
        let y = body.bottom() + 22.0 - 64.0 - 40.0;
        let place = rect(body.x + (body.w - width) / 2.0, y, width, 40.0);
        ui.button(place, Kind_::Filled, Some(icons::UNDO), label)
    }

    /// Puts the open sheet on top, and tells what was chosen there.
    /// `current` is the entry of the contents being read.
    pub fn sheets(&mut self, app: &mut App, ui: &mut Ui, current: Option<usize>) -> Answers {
        let mut answers = Answers::default();
        for i in 0..self.marks.len() {
            let id = self.marks[i].id;
            if ui
                .chosen(dialog_id("delete mark") ^ (id as u64) << 1)
                .is_some()
            {
                self.drop_mark(app, id);
                if matches!(self.sheet, Some(Sheet::Mark(_))) {
                    self.sheet = None;
                }
                ui.again();
                break;
            }
        }
        let Some(mut sheet) = self.sheet.take() else {
            return answers;
        };
        let mut next = None;
        let close = match &mut sheet {
            Sheet::Contents => self.contents(ui, current, &mut answers),
            Sheet::Marks => self.mark_list(app, ui, &mut answers, &mut next),
            Sheet::Mark(id) => self.mark_menu(app, ui, *id, &mut next),
            Sheet::Matches(q, found) => matches(ui, q, found, self.toc.is_empty(), &mut answers),
            Sheet::Lookup(q, found) => lookup(ui, q, found),
            Sheet::Footnote(text, to) => footnote(ui, text, *to, &mut answers),
            Sheet::Note(id, field) => match ask_note(ui, field) {
                Some(true) => {
                    let note = field.text.trim().to_string();
                    match *id {
                        Some(id) => self.change_mark(app, id, |m| m.note = note),
                        None => answers.note = Some(note),
                    }
                    true
                }
                answer => answer.is_some(),
            },
            Sheet::Search(field) => {
                let answer = ask_text(ui, "Search", "Search", field);
                if answer == Some(true) {
                    answers.text = Some(field.text.trim().to_string());
                }
                answer.is_some()
            }
            Sheet::Page(field) => {
                let answer = ask_text(ui, "Go to page", "Go", field);
                if answer == Some(true) {
                    answers.text = Some(field.text.trim().to_string());
                }
                answer.is_some()
            }
        };
        if next.is_some() || close {
            self.sheet = next;
            ui.again();
        } else if self.sheet.is_none() {
            self.sheet = Some(sheet);
        }
        answers
    }

    fn contents(&self, ui: &mut Ui, current: Option<usize>, answers: &mut Answers) -> bool {
        let count = self.toc.len();
        let empty = "This book has no table of contents.";
        listed(ui, "Contents", count, 48.0, empty, |ui, i, r| {
            let entry = &self.toc[i];
            let tap = ui.row(ui.id(i), r, Some(i) == current);
            let mut inside = r.inset(16.0, 0.0);
            inside.cut_left(entry.depth.min(8) as f32 * 16.0);
            ui.label(inside, &entry.title, Style::new(15.0), TEXT);
            if tap.clicked {
                answers.go = Some((entry.chapter, entry.block, 0));
            }
            tap.clicked
        })
    }

    fn mark_list(
        &mut self,
        app: &mut App,
        ui: &mut Ui,
        answers: &mut Answers,
        next: &mut Option<Sheet>,
    ) -> bool {
        let empty = "No bookmarks or highlights yet.";
        let marks = self.marks.clone();
        let mut delete = None;
        let close = listed(
            ui,
            "Highlights and bookmarks",
            marks.len(),
            76.0,
            empty,
            |ui, i, r| {
                let mark = &marks[i];
                let tap = ui.row(ui.id(mark.id), r, false);
                let mut inside = r.inset(16.0, 8.0);
                let icon = if mark.bookmark {
                    icons::BOOKMARK
                } else {
                    icons::CIRCLE
                };
                let color = match color_of(mark) {
                    _ if mark.bookmark => DIM,
                    ACCENT => 0xff1a73e8,
                    other => other,
                };
                let left = inside.cut_left(36.0);
                let trash = inside.cut_right(40.0);
                if ui.scoped(i, |ui| ui.icon_button(trash, icons::DELETE, "Delete")) {
                    delete = Some(mark.id);
                }
                let pen = inside.cut_right(40.0);
                if ui.scoped(i, |ui| ui.icon_button(pen, icons::EDIT_NOTE, "Note")) {
                    *next = Some(Sheet::Note(Some(mark.id), Field::new(&*mark.note)));
                    ui.focus_on(dialog_id("note"));
                }
                let label = mark.pos["label"].as_str().unwrap_or_default();
                let text = if mark.bookmark { label } else { &mark.text };
                let mut more = vec![];
                if !mark.bookmark && !label.is_empty() {
                    more.push(label);
                }
                if !mark.note.is_empty() {
                    more.push(&mark.note);
                }
                let lines = if more.is_empty() { 3 } else { 2 };
                let more = more.join(" · ");
                let look = Style::new(14.0);
                let first = ui.wrap(text, look, TEXT, inside.w, lines).height + 2.0;
                let second = if more.is_empty() { 0.0 } else { 16.0 };
                inside.cut_top((inside.h - first - second) / 2.0);
                ui.icon(rect(left.x, inside.y - 2.0, 22.0, 22.0), icon, 22.0, color);
                ui.paragraph(inside, text, look, TEXT, lines);
                inside.cut_top(first);
                ui.paragraph(inside, &more, Style::new(12.0), DIM, 1);
                if tap.clicked {
                    let place = &mark.pos;
                    let page = if place["p"].is_null() { "c" } else { "p" };
                    answers.go =
                        Some((number(place, page), number(place, "b"), number(place, "o")));
                }
                tap.clicked
            },
        );
        if let Some(id) = delete {
            self.delete_mark(app, ui, id);
        }
        close
    }

    fn mark_menu(&mut self, app: &mut App, ui: &mut Ui, id: i64, next: &mut Option<Sheet>) -> bool {
        let Some(mark) = self.marks.iter().find(|m| m.id == id).cloned() else {
            return true;
        };
        let mut close = false;
        let mut color = None;
        let mut delete = false;
        close |= ui.modal(dialog_id("mark"), 340.0, |ui, r| {
            let mut c = Column::new(r);
            let title = if mark.note.is_empty() {
                "Highlight"
            } else {
                &mark.note
            };
            let look = if mark.note.is_empty() { 22.0 } else { 16.0 };
            c.y += ui.paragraph(c.rest(), title, Style::new(look), TEXT, 12) + 10.0;
            let mut colors = c.take(48.0);
            for (name, value) in HIGHLIGHTS {
                let on = color_of(&mark) == value;
                let icon = if on {
                    icons::CIRCLE
                } else {
                    icons::CIRCLE_OUTLINED
                };
                let shown = if value == ACCENT { 0xff1a73e8 } else { value };
                let tip = format!("{}{}", name[..1].to_uppercase(), &name[1..]);
                if ui
                    .icon_tap(colors.cut_left(48.0), icon, &tip, shown)
                    .clicked
                {
                    color = Some(name);
                    close = true;
                }
            }
            let note = if mark.note.is_empty() {
                "Add a note"
            } else {
                "Edit the note"
            };
            for (i, label) in [note, "Copy", "Remove highlight"].iter().enumerate() {
                let place = c.take(46.0).inset(-21.0, 0.0);
                let tap = ui.row(ui.id(("option", i)), place, false);
                ui.label(place.inset(21.0, 0.0), label, Style::new(15.0), TEXT);
                if !tap.clicked {
                    continue;
                }
                match i {
                    0 => {
                        *next = Some(Sheet::Note(Some(id), Field::new(&*mark.note)));
                        ui.focus_on(dialog_id("note"));
                    }
                    1 => {
                        ui.system.copy(&mark.text);
                        app.say("Copied");
                        close = true;
                    }
                    _ => delete = true,
                }
            }
            c.height()
        });
        if let Some(name) = color {
            // New highlights take the color chosen last.
            app.prefs.highlight = name.into();
            app.prefs.save();
            self.change_mark(app, id, |m| m.pos["color"] = json!(name));
        }
        if delete {
            self.delete_mark(app, ui, id);
            close = mark.note.trim().is_empty();
        }
        close
    }
}

/// A titled list; `row` draws one entry and tells whether it was chosen.
fn listed(
    ui: &mut Ui,
    title: &str,
    count: usize,
    height: f32,
    empty: &str,
    mut row: impl FnMut(&mut Ui, usize, Rect) -> bool,
) -> bool {
    let list = dialog_id("list");
    let mut close = false;
    let all = count as f32 * height;
    let tall = (all + 90.0).clamp(220.0, 900.0);
    close |= ui.tall_sheet(dialog_id("listed"), 640.0, tall, |ui, r| {
        let mut r = r.inset(5.0, 12.0);
        ui.label(
            r.cut_top(48.0).inset(16.0, 0.0),
            title,
            Style::new(20.0),
            TEXT,
        );
        if count == 0 {
            return ui.empty(r, icons::TOC, empty);
        }
        ui.rows(list, height);
        ui.scroll(list, r, all, |ui, all| {
            let from = (((r.y - all.y) / height).floor() - 1.0).max(0.0) as usize;
            let to = ((r.bottom() - all.y) / height).ceil() as usize + 1;
            for i in from..to.min(count) {
                close |= row(ui, i, rect(all.x, all.y + i as f32 * height, all.w, height));
            }
        });
    });
    close
}

fn matches(ui: &mut Ui, q: &str, found: &mut Vec<Match>, one: bool, answers: &mut Answers) -> bool {
    let more = if found.len() >= 300 { "+" } else { "" };
    let title = format!("{}{more} matches for “{q}”", found.len());
    let mut chosen = None;
    let close = listed(ui, &title, found.len(), 64.0, "No matches.", |ui, i, r| {
        let tap = ui.row(ui.id(i), r, false);
        let mut inside = r.inset(16.0, 6.0);
        let text = found[i].text.replace('\n', " ");
        let lines = if one { 2 } else { 1 };
        let h = ui.paragraph(inside, &text, Style::new(14.0), TEXT, lines);
        inside.cut_top(h + 2.0);
        if !one {
            let part = format!("Part {}", found[i].place.0 + 1);
            ui.paragraph(inside, &part, Style::new(12.0), DIM, 1);
        }
        if tap.clicked {
            chosen = Some(i);
        }
        tap.clicked
    });
    answers.found = chosen.map(|i| found.swap_remove(i));
    close
}

fn lookup(ui: &mut Ui, q: &str, found: &Option<Result<Found, String>>) -> bool {
    let mut close = false;
    close |= ui.sheet(dialog_id("lookup"), 560.0, |ui, r| {
        let mut c = Column::new(r);
        let body = Style::new(14.0);
        match found {
            None => {
                c.y += ui.paragraph(c.rest(), q, Style::new(22.0), TEXT, 2);
                ui.busy(c.take(80.0));
                ui.coming = true;
            }
            Some(Err(e)) => {
                c.y += ui.paragraph(c.rest(), q, Style::new(22.0), TEXT, 2) + 8.0;
                c.y += ui.paragraph(c.rest(), e, body, DIM, 9);
            }
            Some(Ok(found)) => {
                c.y += ui.paragraph(c.rest(), &found.word, Style::new(22.0), TEXT, 2);
                for (part, senses) in &found.senses {
                    c.y += 10.0;
                    c.y += ui.paragraph(c.rest(), part, Style::new(13.0).bold(), DIM, 1);
                    for (i, sense) in senses.iter().enumerate() {
                        let mut row = c.rest();
                        ui.paragraph(row, &format!("{}.", i + 1), body, DIM, 1);
                        row.cut_left(24.0);
                        c.y += ui.paragraph(row, sense, body, TEXT, 99) + 4.0;
                    }
                }
                if let Some((title, text, url)) = &found.wiki {
                    c.y += 14.0;
                    c.y += ui.paragraph(c.rest(), title, Style::new(16.0).bold(), TEXT, 2) + 4.0;
                    c.y += ui.paragraph(c.rest(), text, body, TEXT, 99) + 10.0;
                    if PAPER {
                        // There is no browser.
                        return c.height();
                    }
                    let label = "Read on Wikipedia";
                    let mut place = c.take(40.0);
                    place.w = ui.button_width(Some(icons::OPEN_IN_BROWSER), label);
                    if ui.button(place, Kind_::Outlined, Some(icons::OPEN_IN_BROWSER), label) {
                        ui.system.open(url);
                        close = true;
                    }
                }
                if found.senses.is_empty() && found.wiki.is_none() {
                    c.y += 8.0;
                    c.y += ui.paragraph(c.rest(), "Nothing found.", body, DIM, 1);
                }
            }
        }
        c.height()
    });
    close
}

fn footnote(ui: &mut Ui, text: &str, to: (usize, usize), answers: &mut Answers) -> bool {
    let mut close = false;
    close |= ui.sheet(dialog_id("footnote"), 640.0, |ui, r| {
        let mut c = Column::new(r);
        let look = Style {
            family: SERIF,
            ..Style::new(16.0)
        };
        c.y += ui.paragraph(c.rest(), text, look, TEXT, usize::MAX) + 16.0;
        if let Some(i) = ui.actions(c.take(40.0), &["Close", "Go to the note"]) {
            close = true;
            if i == 1 {
                answers.go = Some((to.0, to.1, 0));
            }
        }
        c.height()
    });
    close
}

/// Asks for a note: true to keep it, false to leave.
fn ask_note(ui: &mut Ui, field: &mut Field) -> Option<bool> {
    let mut answer = None;
    let closed = ui.modal(dialog_id("note dialog"), 468.0, |ui, r| {
        let mut c = Column::new(r);
        c.y += ui.title(c.rest(), "Note") + 16.0;
        let look = FieldLook {
            lines: true,
            ..Default::default()
        };
        if ui.field(dialog_id("note"), c.take(130.0), field, look) == Some(Typed::Submitted) {
            answer = Some(true);
        }
        c.y += 20.0;
        if let Some(i) = ui.actions(c.take(40.0), &["Cancel", "Save"]) {
            answer = Some(i == 1);
        }
        c.height()
    });
    if closed { Some(false) } else { answer }
}

impl App {
    /// Draws the open reader; leaves it when it is done.
    pub(super) fn reader_pass(&mut self, ui: &mut Ui) {
        let Some(mut reader) = self.reader.take() else {
            return;
        };
        ui.fill(ui.window(), 0.0, self.prefs.paper());
        let Reader { common, view } = &mut reader;
        #[cfg(feature = "kobo")]
        if self.peek != 0 {
            let found = ui.scoped("reader", |ui| match view {
                View::Flow(flow) => flow.peek(self, ui, common),
                View::Pages(pages) => pages.peek(self, ui, common),
            });
            self.found = found;
            self.reader = Some(reader);
            return;
        }
        let stay = ui.scoped("reader", |ui| match view {
            View::Flow(flow) => flow.pass(self, ui, common),
            View::Pages(pages) => pages.pass(self, ui, common),
        });
        if stay {
            self.reader = Some(reader);
        } else {
            reader.close(self);
            ui.unfocus();
            if PAPER {
                save("open", "");
            }
            match self.page {
                0 => {
                    self.feeds.count();
                    self.sync_in(10.0);
                }
                _ => self.library_later(),
            }
        }
    }

    /// Loads the library again once the place just left was written.
    fn library_later(&mut self) {
        write(
            || (),
            |app, ()| {
                app.library.load();
                app.sync_in(0.0);
            },
        );
    }

    pub fn open_book(&mut self, id: i64, place: Option<Value>) {
        self.open_as(id, place, false);
    }

    /// `again`: only if it is still open, and nobody read on.
    fn open_as(&mut self, id: i64, place: Option<Value>, again: bool) {
        self.opening |= !again;
        action(
            move || {
                let opened = core::open(id);
                if opened.is_ok() && !again {
                    core::opened(id);
                }
                opened
            },
            move |app, result| {
                app.opening &= again;
                let opened = match result {
                    Ok(opened) => opened,
                    Err(e) => {
                        if PAPER {
                            // Its file may be another book now.
                            app.library.load();
                        }
                        return app.say(e);
                    }
                };
                let touched = place.is_some() || opened.position.is_null();
                let place = place.unwrap_or(opened.position);
                let doc = format!("b{}", opened.id);
                let same = |r: &Reader| r.common.doc == doc && r.is_idle();
                if again && !app.reader.as_ref().is_some_and(same) {
                    return;
                }
                app.reader = Some(match opened.engine {
                    core::Engine::Flow(book) => {
                        let common = Common::new(doc, opened.title, book.outline.toc.clone());
                        Reader {
                            common,
                            view: View::Flow(Box::new(super::flow::Flow::book(book, &place))),
                        }
                    }
                    core::Engine::Comic(comic) => Reader {
                        common: Common::new(doc, opened.title, vec![]),
                        view: View::Pages(Box::new(super::paged::Paged::comic(comic, &place))),
                    },
                    core::Engine::Pages(pages, Some(book)) => Reader {
                        common: Common::new(doc, opened.title, book.outline.toc.clone()),
                        view: View::Pages(Box::new(super::paged::Paged::book(
                            pages, &place, &book,
                        ))),
                    },
                    core::Engine::Pages(pages, None) => Reader {
                        common: Common::new(doc, opened.title, vec![]),
                        view: View::Pages(Box::new(super::paged::Paged::pages(
                            pages,
                            &place,
                            opened.path,
                        ))),
                    },
                });
                if let Some(reader) = &mut app.reader {
                    reader.common.touched = touched;
                }
                if PAPER {
                    save("open", opened.id.to_string());
                }
                if !again {
                    app.sync_in(0.0);
                }
            },
        );
    }

    /// Shows what other devices did to the open book or article.
    pub(super) fn refresh_reader(&mut self, changed: &[String]) {
        let Some(mut reader) = self.reader.take() else {
            return;
        };
        let idle = reader.is_idle();
        let Reader { common, view } = &mut reader;
        if changed.contains(&common.doc) {
            match view {
                View::Flow(flow) => flow.settle(&common.doc),
                View::Pages(_) => common.marks = core::marks(Some(&common.doc)).unwrap_or_default(),
            }
            let id = common.doc.strip_prefix('b').and_then(|id| id.parse().ok());
            if let Some(id) = id.filter(|_| idle) {
                self.open_as(id, None, true);
            }
        }
        self.reader = Some(reader);
    }

    pub fn open_article(&mut self, rows: Vec<crate::feeds::Row>, index: usize) {
        self.reader = super::flow::Flow::article(self, rows, index);
    }
}

impl Reader {
    /// Nobody read on, selects text or looks for a place, so it may go to
    /// where another device is.
    pub fn is_idle(&self) -> bool {
        let selects = match &self.view {
            View::Flow(flow) => flow.selects(),
            View::Pages(pages) => pages.selects(),
        };
        !selects && !self.common.touched && self.common.sheet.is_none()
    }

    /// Keeps the place before the reader goes away.
    pub fn close(&mut self, app: &App) {
        let Reader { common, view } = self;
        match view {
            View::Flow(flow) => drop(flow.save(app, common)),
            View::Pages(pages) => pages.save(common),
        }
    }
}

/// Where the open sheet's list is scrolled to.
pub fn open_list(ui: &mut Ui, offset: f32) {
    ui.set_offset(dialog_id("list"), offset - 200.0);
}
