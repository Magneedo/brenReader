//! Search across everything kept here: articles, book details and the text
//! of books that have been opened.

use super::*;

#[derive(Default)]
pub struct Page {
    query: Field,
    /// Each match, with the text around it once it was on screen.
    found: Vec<(db::Hit, Option<String>)>,
    /// When to look, a moment after the last key.
    at: Option<f64>,
}

const ROW: f32 = 84.0;

impl App {
    pub(super) fn search_page(&mut self, ui: &mut Ui, mut r: Rect) {
        let page = &mut self.search;
        page_title(ui, r.cut_top(BAR).inset(16.0, 4.0), "Search", false);
        if page_search(ui, &mut r, &mut page.query, "Search articles and books") {
            page.at = Some(ui.now + 0.15);
        }
        page_line(ui, &mut r);
        if let Some(at) = page.at {
            if ui.now < at {
                ui.wake_at(at);
            } else {
                page.at = None;
                let found = db::search(&page.query.text).unwrap_or_default();
                page.found = found.into_iter().map(|hit| (hit, None)).collect();
                ui.set_offset(ui.id("found"), 0.0);
            }
        }
        if page.found.is_empty() {
            let text = match page.query.text.is_empty() {
                true => "Searches articles, book details and the text of books you have opened.",
                false => "No matches.",
            };
            return ui.empty(r, icons::SEARCH, text);
        }
        let mut open = None;
        let all = page.found.len() as f32 * ROW;
        ui.rows(ui.id("found"), ROW);
        ui.scroll(ui.id("found"), r, all, |ui, all| {
            let first = (((r.y - all.y) / ROW).floor() - 1.0).max(0.0) as usize;
            let last = ((r.bottom() - all.y) / ROW).ceil() as usize + 1;
            for i in first..last.min(page.found.len()) {
                let (hit, text) = &mut page.found[i];
                let place = rect(r.x, all.y + i as f32 * ROW, r.w, ROW);
                let tap = ui.row(ui.id(("hit", i)), place, false);
                if tap.clicked {
                    open = Some((hit.doc.clone(), hit.part.clone()));
                }
                if !ui.sees(place) {
                    continue;
                }
                let text = text.get_or_insert_with(|| {
                    let text = db::snippet(&page.query.text, hit.row).unwrap_or_default();
                    text.replace('\n', " ")
                });
                let mut inside = place.inset(16.0, 8.0);
                let book = hit.doc.starts_with('b');
                let icon = if book {
                    icons::MENU_BOOK
                } else {
                    icons::RSS_FEED
                };
                let left = inside.cut_left(40.0);
                ui.icon(rect(left.x, left.y, 24.0, 24.0), icon, 24.0, DIM);
                let title = match book && !hit.part.is_empty() {
                    true => format!("{} · part {}", hit.title, hit.part),
                    false => hit.title.clone(),
                };
                ui.label(inside.cut_top(24.0), &title, Style::new(16.0), TEXT);
                let more = if tap.focused { TEXT } else { DIM };
                ui.paragraph(inside, text, Style::new(14.0), more, 2);
            }
        });
        if let Some((doc, part)) = open {
            self.open_hit(&doc, &part);
            ui.again();
        }
        self.book_details(ui);
    }

    fn open_hit(&mut self, doc: &str, part: &str) {
        let Some(id) = doc.get(1..).and_then(|id| id.parse().ok()) else {
            return;
        };
        if doc.starts_with('a') {
            match crate::feeds::article(id, false) {
                Ok(article) => self.open_article(vec![article.row], 0),
                Err(e) => self.say(e),
            }
            return;
        }
        // A book that is not here has its details, to download it.
        match crate::library::book(id) {
            Ok(book) if book.format.is_empty() => return self.library.show_details(book),
            Ok(_) => {}
            Err(e) => return self.say(e),
        }
        // A match in a chapter opens the book there.
        let part: Option<usize> = part.parse().ok();
        let place = part.map(|p| serde_json::json!({"c": p.max(1) - 1, "b": 0, "o": 0}));
        self.open_book(id, place);
    }
}
