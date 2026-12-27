//! The library: covers with a search, filters and orders, names to filter by,
//! and one book.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::ToSql;
use serde_json::{Value, json};

use super::library::{self, Book, GROUPS, Group, What};
use super::people::{DOWNLOAD, EDIT, UPLOAD, VIEW};
use super::reader::readable;
use super::search::Asked;
use super::shelves::{self, Shelf};
use super::{Books, Db, Me, languages};
use crate::html::esc;
use crate::http::{Req, Res, Status};
use crate::web::{self, At, act, icon, icon_link, menu, segments, title_menu};
use crate::{add, clean, time, util};

pub const FILES: [(&str, &str, &[u8]); 2] = [
    ("/books.css", "text/css; charset=utf-8", crate::packed!("books.css")),
    ("/books.js", "text/javascript; charset=utf-8", crate::packed!("books.js")),
];

pub const KEYS: [(&str, &str); 3] = [
    ("Arrows, Enter", "Choose and open a book"),
    ("x", "Book details and actions"),
    ("s", "Books or series"),
];

/// By title as in the apps: "Road, The" is just "Road".
macro_rules! by_title {
    () => {
        "CASE WHEN b.sort LIKE '%, the' THEN substr(b.sort, 1, length(b.sort) - 5)
              WHEN b.sort LIKE '%, an' THEN substr(b.sort, 1, length(b.sort) - 4)
              WHEN b.sort LIKE '%, a' THEN substr(b.sort, 1, length(b.sort) - 3) ELSE b.sort END COLLATE NOCASE"
    };
}

/// Name in addresses, words, SQL. Books that came in the same second lie in the
/// order of their titles, as in the apps.
const SORTS: [(&str, &str, &str); 11] = [
    (
        "recent",
        "Recently read",
        concat!("r.at DESC NULLS LAST, substr(b.timestamp, 1, 19) DESC, ", by_title!()),
    ),
    ("new", "Recently added", concat!("substr(b.timestamp, 1, 19) DESC, ", by_title!())),
    ("title", "Title", by_title!()),
    ("author", "Author", "b.author_sort, s.name, b.series_index"),
    ("series", "Series", "s.name IS NULL, s.sort, b.series_index"),
    ("shelf", "Order on the shelf", "h.\"order\""),
    (
        "rating",
        "Best rated",
        "(SELECT r.rating FROM books_ratings_link l JOIN ratings r ON r.id = l.rating WHERE l.book = b.id) DESC NULLS LAST, b.sort",
    ),
    ("popular", "Most downloaded", "d.n DESC NULLS LAST, b.sort"),
    ("published", "Published last", "b.pubdate DESC"),
    ("old", "Oldest first", "b.timestamp"),
    ("random", "By chance", "random()"),
];

/// Which books: name in addresses, words, whether it needs an account.
const SHOWS: [(&str, &str, bool); 7] = [
    ("", "All books", false),
    ("reading", "Reading", true),
    ("finished", "Finished", true),
    ("favorites", "Favorites", true),
    ("unread", "Not started", true),
    ("downloaded", "Downloaded by me", true),
    ("archived", "Archived", true),
];

/// How somebody wants to see the library, on every device: the setting
/// "library", with the names the apps have for the orders.
#[derive(Default, PartialEq, Clone)]
struct Kept {
    sort: String,
    series: bool,
}

/// The orders that the apps have too: here, there.
const SHARED: [(&str, &str); 5] =
    [("recent", "recent"), ("new", "added"), ("title", "title"), ("author", "author"), ("series", "series")];

impl Kept {
    fn of(me: &Me) -> Result<Kept> {
        let Some(account) = &me.account else { return Ok(Kept::default()) };
        let kept = crate::server().sync.setting(account, "library")?;
        let kept: Value = kept.and_then(|k| serde_json::from_str(&k).ok()).unwrap_or_default();
        Ok(Kept {
            sort: kept["sort"].as_str().unwrap_or_default().into(),
            series: kept["series"].as_bool().unwrap_or(false),
        })
    }

    /// The order the web app shows by itself: one that only it has comes first.
    fn sort(&self, me: &Me) -> String {
        // "published:title" counts until the shared one is no longer "title".
        let own = me.account.as_ref().map(|a| a.look("sort")).unwrap_or_default();
        let (own, over) = own.as_str().map_or(("", "?"), |own| own.split_once(':').unwrap_or((own, "")));
        let shared = SHARED.iter().find(|s| s.1 == self.sort).map(|s| s.0);
        (over == self.sort).then_some(own).or(shared).unwrap_or("recent").into()
    }

    /// Takes over what was chosen, and tells the other devices.
    fn choose(&mut self, me: &Me, sort: Option<&str>, series: Option<bool>) -> Result<()> {
        let Some(account) = &me.account else { return Ok(()) };
        let old = self.clone();
        let shared = SHARED.iter().find(|s| Some(s.0) == sort);
        if let Some(shared) = shared {
            self.sort = shared.1.into();
        }
        self.series = series.unwrap_or(self.series);
        let own = match sort {
            Some(own @ ("published" | "old")) => Some(format!("{own}:{}", self.sort)),
            _ => shared.map(|s| s.0.to_string()),
        };
        if let Some(own) = own.filter(|own| account.look("sort") != own.as_str()) {
            crate::server().accounts.remember(account, "sort", own)?;
        }
        if *self != old {
            let value = json!({ "sort": self.sort, "series": self.series });
            crate::server().set(account, "library", &value.to_string())?;
        }
        Ok(())
    }
}

/// The books of a series, as one.
struct Stack {
    /// The one to read next, or the first.
    front: Book,
    books: usize,
    finished: usize,
}

/// Puts the books of each series together, where its first one is.
fn stacks(books: Vec<Book>) -> Vec<Stack> {
    let mut at: HashMap<i64, usize> = HashMap::new();
    let mut all: Vec<Stack> = vec![];
    for book in books {
        let Some(id) = book.series.as_ref().map(|s| s.id) else { continue };
        let done = (book.read == 1) as usize;
        let Some(stack) = at.get(&id).map(|i| &mut all[*i]) else {
            at.insert(id, all.len());
            all.push(Stack { front: book, books: 1, finished: done });
            continue;
        };
        stack.books += 1;
        stack.finished += done;
        let rank = |b: &Book| (b.read == 1, b.index);
        if rank(&book) < rank(&stack.front) {
            stack.front = book;
        }
    }
    all
}

/// Words for one name of a group, for lists of filters.
const ONE: [(&str, &str); 7] = [
    ("author", "Author"),
    ("series", "Series"),
    ("category", "Tag"),
    ("publisher", "Publisher"),
    ("language", "Language"),
    ("ratings", "Rating"),
    ("formats", "File type"),
];

fn one(key: &str) -> &'static str {
    ONE.iter().find(|o| o.0 == key).map_or("", |o| o.1)
}

/// What the address of the library says.
#[derive(Clone, Default)]
pub struct Look(pub Vec<(String, String)>);

impl Look {
    pub fn of(req: &Req) -> Look {
        Look(req.args().into_iter().filter(|a| !a.1.trim().is_empty()).collect())
    }

    pub fn get(&self, name: &str) -> &str {
        self.0.iter().find(|a| a.0 == name).map_or("", |a| a.1.trim())
    }

    /// The address with one thing changed; "" takes it out. Another choice
    /// starts on the first page.
    pub fn with(&self, name: &str, value: &str) -> String {
        let mut all: Vec<_> = self.0.iter().filter(|a| a.0 != name && a.0 != "page").collect();
        let new = (name.to_string(), value.to_string());
        if !value.is_empty() {
            all.push(&new);
        }
        let query = util::query(all.iter().map(|a| (a.0.as_str(), a.1.as_str())));
        if query.is_empty() { "/library".into() } else { format!("/library?{query}") }
    }

    /// As fields for a form, but for these.
    pub fn hidden(&self, but: &[&str]) -> String {
        let mut out = String::new();
        for (name, value) in self.0.iter().filter(|a| a.0 != "page" && !but.contains(&a.0.as_str())) {
            add!(out, "<input type=\"hidden\" name=\"{}\" value=\"{}\">", esc(name), esc(value));
        }
        out
    }
}

/// A page of the library in the frame.
pub fn page(me: &Me, title: &str, body: &str) -> Res {
    web::page_with(me.account.as_ref(), At::Library, title, body, "library", &FILES)
}

pub fn title(name: &str, more: &str) -> String {
    format!("<div class=\"title\"><h1>{}</h1>{more}</div>", esc(name))
}

/// One mebibyte is "1.0 MB".
pub fn size(bytes: i64) -> String {
    util::size(bytes.max(0) as u64)
}

pub fn count(n: i64) -> String {
    format!("{n} {}", if n == 1 { "book" } else { "books" })
}

pub fn cover(b: &Book, size: &str, more: &str) -> String {
    if !b.cover {
        return format!("<span class=\"blank\">{}</span>", esc(&b.title));
    }
    let v = b.changed / 1_000_000;
    format!("<img src=\"/cover/{}/{size}?v={v}\" alt=\"\"{more}>", b.id)
}

/// "★★★½" for 7 of 10.
pub fn stars(rating: i64) -> String {
    let n = rating.clamp(0, 10);
    let half = if n % 2 == 1 { "½" } else { "" };
    format!(
        "<span class=\"stars\" role=\"img\" aria-label=\"{} of 5 stars\">{}{half}<i>{}</i></span>",
        library::float(n as f64 / 2.0),
        "★".repeat(n as usize / 2),
        "★".repeat((10 - n) as usize / 2)
    )
}

/// The kind of file the browser would show: the best of those there are.
fn best(me: &Me, b: &Book) -> bool {
    me.user.may(VIEW) && b.formats.iter().any(|f| readable(&f.kind).is_some())
}

impl Books {
    /// The library with whatever its address asks for.
    pub fn list(&self, req: &Req, me: &Me) -> Result<Res> {
        let look = Look::of(req);
        let db = self.db()?;
        let shelf = match look.get("shelf") {
            "" => None,
            id => {
                let shelf = shelves::get(&db, super::number(id)?)?.filter(|s| s.visible(me));
                Some(shelf.ok_or(Status(404))?)
            }
        };
        let asked = Asked::read(&look)?;

        // What is asked for in the address, or as chosen the last time.
        let mut kept = Kept::of(me)?;
        let select = !look.get("select").is_empty();
        let mut narrow: Vec<String> = GROUPS.iter().map(|g| format!("by_{}", g.key)).collect();
        narrow.extend(super::search::words().into_iter().map(|w| w.0));
        narrow.retain(|name| !look.get(name).is_empty());
        let narrowed = shelf.is_some() || !narrow.is_empty();
        // A series that was opened has its name at the top.
        let id = look.get("by_series");
        let alone = shelf.is_none() && narrow == ["by_series"] && look.get("show").is_empty();
        let open = match alone && id != "-1" {
            true => Some(Group::of("series").ok_or(Status(404))?.name(&db, me, id)?.ok_or(Status(404))?),
            false => None,
        };
        let view = Some(look.get("view")).filter(|v| matches!(*v, "books" | "series")).map(|v| v == "series");
        let series = !narrowed && !select && view.unwrap_or(kept.series);
        let fits = |s: &&(&str, &str, &str)| match s.0 {
            "shelf" => shelf.is_some(),
            _ => true,
        };
        let find = |key: &str| SORTS.iter().filter(fits).find(|s| s.0 == key);
        let asked_sort = find(look.get("sort"));
        kept.choose(me, asked_sort.map(|s| s.0), view.filter(|_| !narrowed))?;
        let sort = match (asked_sort, &shelf) {
            (Some(sort), _) => sort,
            (None, Some(_)) => find("shelf").unwrap_or(&SORTS[1]),
            (None, None) => {
                let usual = if look.get("by_series").is_empty() { "" } else { "series" };
                find(usual).or(find(&kept.sort(me))).unwrap_or(&SORTS[1])
            }
        };
        let sort = match sort.0 {
            "recent" | "new" | "author" => sort,
            _ if series => find("title").unwrap_or(sort),
            _ => sort,
        };
        let mut join = String::new();
        if shelf.is_some() {
            join += shelves::BOOKS;
        }
        if sort.0 == "popular" {
            join += " LEFT ";
            join += library::DOWNLOADS;
        }
        if sort.0 == "recent" {
            join += " ";
            join += library::OPENED;
        }
        let args: Vec<_> = asked.args.iter().map(|a| (a.0.as_str(), &a.1 as &dyn ToSql)).collect();
        let archived = asked.archived || shelf.is_some();
        let what = What { join: &join, filter: &asked.filter, args: &args, archived };
        let mut out = bar(me, &look, sort.0, series, narrowed, open.as_deref());
        if series {
            let filter = format!("{} AND s.id IS NOT NULL", asked.filter);
            let mut books =
                library::list(&db, me, &What { filter: &filter, ..what }, sort.2, i64::MAX, 0, false)?;
            library::mark(&db, me, &mut books)?;
            let mut all = stacks(books);
            if sort.0 == "title" {
                all.sort_by_cached_key(|s| s.front.series.as_ref().map(|s| filed(&s.name)));
            }
            out += &piles(&all);
            if all.is_empty() {
                out += &web::empty("menu-book", "No series here.");
            }
            out += &web::keys(&KEYS);
            return Ok(self::page(me, "Library", &out));
        }
        let total = library::count(&db, me, &what)?;
        let per = me.set.per_page;
        let pages = ((total + per - 1) / per).max(1);
        let page = look.get("page").parse().unwrap_or(1).clamp(1, pages);
        let mut books = library::list(&db, me, &what, sort.2, per, (page - 1) * per, false)?;
        library::mark(&db, me, &mut books)?;

        let filters = match open {
            Some(_) => String::new(),
            None => self.filters(&db, me, &look, shelf.as_ref())?,
        };
        let plain = !narrowed && look.get("show").is_empty() && look.get("q").is_empty();
        out += &filters;
        if books.is_empty() {
            let words = if !plain {
                "No books match."
            } else if me.user.may(UPLOAD) && me.set.uploading {
                "No books yet. Add some with the button above."
            } else {
                "No books yet."
            };
            out += &web::empty("menu-book", words);
        } else if select {
            out += &self.choice(&db, me, &look, &books, total)?;
        } else {
            out += &grid(me, &books, !look.get("by_series").is_empty());
        }
        out += &pager(page, pages, &|n| match n {
            1 => esc(&look.with("page", "")).to_string(),
            n => esc(&look.with("page", &n.to_string())).to_string(),
        });
        out += &web::keys(&KEYS);
        Ok(self::page(me, shelf.as_ref().map_or("Library", |s| &s.name), &out))
    }

    /// The first books with these words, for the page that searches everything.
    pub fn found(&self, me: &crate::accounts::Me, words: &str) -> Result<String> {
        const MOST: i64 = 12;
        let Some(me) = &self.who(me)? else { return Ok(String::new()) };
        let look = Look(vec![("q".into(), words.into())]);
        let db = self.db()?;
        let asked = Asked::read(&look)?;
        let args: Vec<_> = asked.args.iter().map(|a| (a.0.as_str(), &a.1 as &dyn ToSql)).collect();
        let what = What { filter: &asked.filter, args: &args, archived: true, ..What::default() };
        let total = library::count(&db, me, &what)?;
        if total == 0 {
            return Ok(String::new());
        }
        let mut books = library::list(&db, me, &what, SORTS[1].2, MOST, 0, false)?;
        library::mark(&db, me, &mut books)?;
        let all = match total > MOST {
            true => format!("<a class=\"button\" href=\"{}\">All {total}</a>", esc(&look.with("page", ""))),
            false => String::new(),
        };
        Ok(format!(
            "<section aria-labelledby=\"books\"><div class=\"bar\"><h2 id=\"books\">Books</h2>{all}</div>{}</section>",
            grid(me, &books, false)
        ))
    }

    /// What narrows the list, each with a way to take it off.
    fn filters(&self, db: &Db, me: &Me, look: &Look, shelf: Option<&Shelf>) -> Result<String> {
        let mut all: Vec<(String, String)> = vec![];
        for g in &GROUPS {
            let key = format!("by_{}", g.key);
            let id = look.get(&key);
            if id.is_empty() {
                continue;
            }
            let name = match id {
                "-1" => format!("Without {}", one(g.key).to_lowercase()),
                id => format!("{}: {}", one(g.key), g.name(db, me, id)?.ok_or(Status(404))?),
            };
            all.push((key, name));
        }
        for (name, words) in super::search::words() {
            let value = look.get(&name);
            if !value.is_empty() {
                let value = match value {
                    "True" => "yes",
                    "False" => "no",
                    v => v,
                };
                all.push((name, format!("{words}: {}", util::cut(value, 40))));
            }
        }

        let mut out = String::new();
        if all.is_empty() && shelf.is_none() {
            return Ok(out);
        }
        out += "<div class=\"bar chips\">";
        if let Some(s) = shelf {
            add!(out, "<h1>{}</h1>", esc(&s.name));
            if s.public {
                out += "<small>Public</small>";
            }
            if s.editable(me) {
                out += &icon_link(&format!("/library/shelf/{}", s.id), "edit", "Edit this shelf");
            }
            all.insert(0, ("shelf".into(), "Shelf".into()));
        }
        for (name, words) in &all {
            add!(
                out,
                "<a class=\"chip\" href=\"{}\" title=\"Take this filter off\">{}{}</a>",
                esc(&look.with(name, "")),
                esc(words),
                icon("close")
            );
        }
        out += "</div>";
        Ok(out)
    }

    /// The same books as a list to pick from, with what can be done to them.
    fn choice(&self, db: &Db, me: &Me, look: &Look, books: &[Book], total: i64) -> Result<String> {
        let mut out = format!(
            "<form method=\"post\" action=\"/library/many\" class=\"many\">{}<div class=\"bar\">\
             <label class=\"check\"><input type=\"checkbox\" data-all><span>All on this page</span></label>",
            look.hidden(&["select"])
        );
        if total > books.len() as i64 {
            add!(
                out,
                "<label class=\"check\"><input type=\"checkbox\" name=\"all\"><span>All {} of this list</span></label>",
                count(total)
            );
        }
        out +=
            "<select name=\"do\" aria-label=\"What to do\" required><option value=\"\">What to do…</option>";
        let mut option = |value: &str, words: &str| {
            add!(out, "<option value=\"{}\">{}</option>", esc(value), esc(words));
        };
        for (value, words) in [
            ("finished", "Mark as finished"),
            ("unfinished", "Mark as not finished"),
            ("favorite", "Add to favorites"),
            ("unfavorite", "Remove from favorites"),
            ("archived", "Archive"),
            ("unarchived", "Take from the archive"),
        ] {
            option(value, words);
        }
        for s in shelves::all(db, me)?.iter().filter(|s| s.editable(me)) {
            option(&format!("on {}", s.id), &format!("Put on “{}”", s.name));
            option(&format!("off {}", s.id), &format!("Take off “{}”", s.name));
        }
        if let Some(account) = me.account.as_ref().filter(|_| me.user.may(DOWNLOAD)) {
            for (key, label) in crate::server().accounts.takers(account)? {
                option(&format!("send {key}"), &format!("Send to {label}"));
            }
        }
        if me.user.may(EDIT) {
            option("tag", "Add the tags …");
            option("untag", "Take away the tags …");
        }
        if me.user.may(EDIT | super::people::DELETE) {
            option("merge", "Merge into the first one");
        }
        if me.user.may(super::people::DELETE) {
            option("delete", "Delete with all files");
        }
        out += "</select>";
        if me.user.may(EDIT) {
            out += "<input class=\"tags\" name=\"tags\" data-names=\"tags\" data-many aria-label=\"Tags\" placeholder=\"Tags\">";
        }
        out += "<button class=\"main\">Do it</button></div><ul class=\"rows\">";
        for b in books {
            add!(
                out,
                "<li><label class=\"check\"><input type=\"checkbox\" name=\"book\" value=\"{}\"><span><b>{}</b> <small>{}</small></span></label></li>",
                b.id,
                esc(&b.title),
                esc(&b.by())
            );
        }
        Ok(out + "</ul></form>")
    }

    /// All authors, series, tags … to filter by.
    pub fn names(&self, me: &Me, kind: &str) -> Result<Res> {
        let g = Group::of(kind).ok_or(Status(404))?;
        let db = self.db()?;
        let mut all = g.members(&db, me, false)?;
        let without = library::count(&db, me, &What { filter: &g.books("-1"), ..library::ALL })?;
        let mut out = title(g.title, &format!("<span class=\"count\">{}</span>", all.len()));
        out += "<nav class=\"row chips\" aria-label=\"Filters\">";
        for other in &GROUPS {
            let on = if other.key == g.key { " on\" aria-current=\"page" } else { "" };
            add!(out, "<a class=\"chip{on}\" href=\"/library/by/{}\">{}</a>", other.key, other.title);
        }
        out += "</nav>";
        if all.is_empty() && without == 0 {
            out += &web::empty("filter", "Nothing here yet.");
        }
        if all.len() > 20 {
            out += "<label class=\"search\"><span class=\"off\">Find a name</span>";
            add!(
                out,
                "{}<input type=\"search\" placeholder=\"Find a name\" data-find></label>",
                icon("search")
            );
        }
        if !matches!(g.key, "ratings" | "formats") {
            all.sort_by_cached_key(|m| library::plain(if m.sort.is_empty() { &m.name } else { &m.sort }));
        }
        out += "<ul class=\"rows names\">";
        for m in &all {
            let (key, id) = (g.key, util::encode(&m.id));
            add!(
                out,
                "<li><a class=\"line\" href=\"/library?by_{key}={id}\">{}</a><span class=\"count\">{}</span></li>",
                esc(&m.name),
                m.books
            );
        }
        if without > 0 && g.key != "formats" {
            add!(
                out,
                "<li><a class=\"dim\" href=\"/library?by_{}=-1\">Without {}</a><span class=\"count\">{without}</span></li>",
                g.key,
                one(g.key).to_lowercase()
            );
        }
        out += "</ul>";
        Ok(page(me, g.title, &format!("<div class=\"page wide\">{out}</div>")))
    }

    // ---------------------------------------------------------- one book

    pub fn book(&self, me: &Me, id: i64) -> Result<Res> {
        let db = self.db()?;
        let mut b = library::by_id(&db, me, id)?.ok_or(Status(404))?;
        library::mark(&db, me, std::slice::from_mut(&mut b))?;
        let u = &me.user;
        let reads = best(me, &b);
        let front = cover(&b, "lg", "");
        let front = match reads {
            true => format!("<a href=\"/read/{id}\" tabindex=\"-1\" aria-hidden=\"true\">{front}</a>"),
            false => front,
        };
        let mut out = format!(
            "<article class=\"page wide book\"><div class=\"front\">{front}</div><div><h1>{}</h1><p class=\"dim\">",
            esc(&b.title)
        );
        let mut about: Vec<String> = b
            .ordered()
            .iter()
            .map(|a| format!("<a href=\"/library?by_author={}\">{}</a>", a.id, esc(&library::shown(&a.name))))
            .collect();
        if let Some(s) = &b.series {
            let (name, n) = (esc(&s.name), library::float(b.index));
            about.push(format!("<a href=\"/library?by_series={}\">{name}</a> {n}", s.id));
        }
        about.extend(b.rating.filter(|r| *r > 0).map(stars));
        add!(out, "{}</p>", about.join(" · "));
        if let Some(state) = state(&b) {
            add!(out, "<p class=\"dim\">{state}</p>");
        }

        // What one can do with it.
        out += "<div class=\"row acts\">";
        if reads {
            let kinds: Vec<&str> = b.formats.iter().map(|f| f.kind.as_str()).collect();
            let audio = kinds.iter().all(|k| matches!(readable(k), None | Some("audio")));
            let words = if audio { "Listen" } else { "Read" };
            add!(out, "<a class=\"button main\" href=\"/read/{id}\">{words}</a>");
        }
        if u.may(DOWNLOAD) {
            let link = |f: &library::Format, class: &str, words: &str| {
                format!(
                    "<a{class} href=\"/download/{id}/{}\" download>{words}<small>{}</small></a>",
                    util::encode(&f.kind.to_lowercase()),
                    size(f.size)
                )
            };
            match b.formats.as_slice() {
                [] => {}
                [f] => out += &link(f, " class=\"button\"", &format!("Download {} ", esc(&f.kind))),
                all => {
                    out += "<details class=\"menu\"><summary class=\"button\">Download</summary><div>";
                    all.iter().for_each(|f| out += &link(f, "", &format!("{} ", esc(&f.kind))));
                    out += "</div></details>";
                }
            }
        }
        let words = if b.read == 1 { "Mark as not finished" } else { "Mark as finished" };
        out += &act(&format!("/library/book/{id}/finished"), "", "", words, "");
        let (name, words) =
            if b.favorite { ("star", "Remove from favorites") } else { ("star-border", "Add to favorites") };
        out += &act(&format!("/library/book/{id}/favorite"), "icon", name, words, "");
        let on = shelves::with(&db, id)?;
        let mut list = String::new();
        for s in shelves::all(&db, me)?.iter().filter(|s| s.editable(me)) {
            let (what, name) = if on.contains(&s.id) { ("remove", "check") } else { ("add", "add") };
            list += &act(&format!("/library/shelf/{}/{what}/{id}", s.id), "", name, &s.name, "");
        }
        add!(list, "<a href=\"/library/shelf/new?book={id}\">New shelf…</a>");
        out += &menu("bookmarks", "Shelves", &list);
        out += &self.send_menu(me, &b)?;
        let mut more = String::new();
        if u.may(EDIT) {
            add!(more, "<a href=\"/library/book/{id}/edit\">{}Edit</a>", icon("edit"));
            add!(more, "<a href=\"/library/book/{id}/find\">{}Find details</a>", icon("travel-explore"));
        }
        let (words, ask) = match b.archived {
            true => ("Take from the archive", ""),
            false => {
                ("Archive", "Archive this book? It leaves your library and your Kobo until you take it back.")
            }
        };
        more += &act(&format!("/library/book/{id}/archived"), "", "inbox", words, ask);
        if u.may(super::people::DELETE) {
            let ask = format!("Delete “{}” with all its files?", b.title);
            more += &act(&format!("/library/book/{id}/delete"), "danger", "delete", "Delete", &ask);
        }
        out += &menu("more-vert", "More", &more);
        out += "</div>";

        let text = b.comment.as_deref().map(described).unwrap_or_default();
        if !text.is_empty() {
            add!(out, "<div class=\"text\">{text}</div>");
        }
        out += &self.facts(&b)?;
        out += "</div></article>";
        Ok(page(me, &b.title, &out))
    }

    /// The devices that load what is sent to them.
    fn send_menu(&self, me: &Me, b: &Book) -> Result<String> {
        let Some(account) = me.account.as_ref().filter(|_| me.user.may(DOWNLOAD)) else {
            return Ok(String::new());
        };
        let server = crate::server();
        let takers = server.accounts.takers(account)?;
        if takers.is_empty() || b.formats.is_empty() {
            return Ok(String::new());
        }
        let known = server.sync.of(account, &b.doc())?;
        let mut list = String::new();
        for (key, label) in takers {
            let waits = known.iter().any(|c| c.kind == "send" && c.id == key);
            let (name, words) = if waits { ("check", format!("{label} · waiting")) } else { ("add", label) };
            list += &act(&format!("/library/book/{}/send/{key}", b.id), "", name, &words, "");
        }
        Ok(menu("cloud-download", "Send to a device", &list))
    }

    fn facts(&self, b: &Book) -> Result<String> {
        let mut out = String::from("<dl>");
        let mut fact = |name: &str, html: String| {
            if !html.is_empty() {
                add!(out, "<dt>{}</dt><dd>{html}</dd>", esc(name));
            }
        };
        let link = |kind: &str, id: &str, name: &str| {
            format!("<a href=\"/library?by_{kind}={}\">{}</a>", util::encode(id), esc(name))
        };
        let tags: Vec<String> = b.tags.iter().map(|t| link("category", &t.id.to_string(), &t.name)).collect();
        fact("Tags", tags.join(", "));
        let from: Vec<String> =
            b.publishers.iter().map(|p| link("publisher", &p.id.to_string(), &p.name)).collect();
        fact("Publisher", from.join(", "));
        if b.dated() {
            fact("Published", library::date(b.published));
        }
        let spoken: Vec<String> =
            b.languages.iter().map(|l| link("language", l, languages::name(l))).collect();
        fact("Language", spoken.join(", "));
        let known: Vec<String> = b.identifiers.iter().map(|(kind, value)| identifier(kind, value)).collect();
        fact("Identifiers", known.join(", "));
        let files: Vec<String> =
            b.formats.iter().map(|f| format!("{} {}", esc(&f.kind), size(f.size))).collect();
        fact("Files", files.join(", "));
        fact("Added", library::date(b.added));
        Ok(out + "</dl>")
    }
}

/// "42% read · last opened yesterday"
fn state(b: &Book) -> Option<String> {
    let mut state = match (b.read, b.place) {
        (1, _) => "Finished".to_string(),
        (_, Some(all)) => format!("{}% read", (all * 100.0).floor()),
        _ => return None,
    };
    if b.opened > 0 {
        let at = b.opened / 1000;
        let ago = match (time::now() - at) / 86_400 {
            i64::MIN..=0 => "today".into(),
            1 => "yesterday".into(),
            days @ 2..30 => format!("{days} days ago"),
            _ => library::day(b.opened * 1000),
        };
        add!(state, " · last opened {ago}");
    }
    Some(state)
}

/// Which books, books or series, order, new books and more; then the search.
/// `open`: the name of the series that is shown.
fn bar(me: &Me, look: &Look, sort: &str, series: bool, narrowed: bool, open: Option<&str>) -> String {
    let show = look.get("show");
    let mut out = String::from("<header class=\"bar top\">");
    let item = |to: &str, name: &str, words: &str, on: bool| {
        let on = if on { " aria-current=\"true\"" } else { "" };
        let drawing = if name.is_empty() { String::new() } else { icon(name) };
        format!("<a href=\"{}\"{on}>{drawing}{words}</a>", esc(to))
    };
    let shown = SHOWS.iter().find(|s| s.0 == show).unwrap_or(&SHOWS[0]).1;
    if let Some(name) = open {
        out += &icon_link("/library", "arrow-back", "All series");
        add!(out, "<h1 class=\"line\">{}</h1>", esc(name));
    } else {
        let all = SHOWS.iter().map(|s| item(&look.with("show", s.0), "", s.1, s.0 == show));
        out += &title_menu(shown, &all.collect::<String>());
    }
    out += "<span class=\"grow\"></span>";
    if open.is_none() {
        let all = Look(look.0.iter().filter(|a| a.0 != "select").cloned().collect());
        let to = |view: &str| match narrowed {
            true => format!("/library?view={view}"),
            false => all.with("view", view),
        };
        out += &segments(
            "Books or series",
            &[("Books", to("books"), !series), ("Series", to("series"), series)],
        );
    }
    let mut list = String::new();
    for (key, words, _) in SORTS {
        if (key == "shelf" && look.get("shelf").is_empty())
            || series && !matches!(key, "recent" | "new" | "title" | "author")
        {
            continue;
        }
        list += &item(&look.with("sort", key), "", words, key == sort);
    }
    out += &menu("sort", "Sort", &list);
    if me.set.uploading && me.user.may(UPLOAD) {
        out += &icon_link("/library/add", "note-add", "Add files");
    }
    let mut list = String::new();
    let on = !look.get("select").is_empty();
    let to = look.with("select", if on { "" } else { "1" });
    list += &item(&to, "done-all", "Select several books", on);
    list += &item("/library/shelves", "bookmarks", "Shelves", false);
    let fields = look.with("select", "").replacen("/library", "/library/fields", 1);
    list += &item(&fields, "tune", "Search by fields…", false);
    for g in &GROUPS {
        list += &item(&format!("/library/by/{}", g.key), "filter", g.title, false);
    }
    out += &menu("more-vert", "More", &list);
    add!(
        out,
        "</header><form role=\"search\" class=\"find\">{}<label class=\"search\"><span class=\"off\">Search books</span>{}\
         <input type=\"search\" name=\"q\" value=\"{}\" placeholder=\"Search books\"></label></form>",
        look.hidden(&["q", "select"]),
        icon("search"),
        esc(look.get("q"))
    );
    out
}

/// What a series is sorted by: "The Expanse" is under E.
fn filed(name: &str) -> String {
    let name = library::plain(name);
    let rest = ["the ", "an ", "a "].iter().find_map(|a| name.strip_prefix(a));
    rest.unwrap_or(&name).to_string()
}

/// Series as piles of books.
fn piles(all: &[Stack]) -> String {
    let mut out = String::from("<ul class=\"books\">");
    for (n, stack) in all.iter().enumerate() {
        let Some(series) = &stack.front.series else { continue };
        let lazy = if n < 12 { "" } else { " loading=\"lazy\"" };
        let more = if stack.books > 2 { " more" } else { "" };
        let done = match stack.finished == stack.books {
            true => ", all read".into(),
            false if stack.finished > 0 => format!(", {} read", stack.finished),
            false => String::new(),
        };
        add!(
            out,
            "<li><a href=\"/library?by_series={}\"><span class=\"cover pile{more}\">{}</span><b>{}</b><i>{}{done}</i></a></li>",
            series.id,
            cover(&stack.front, "md", lazy),
            esc(&series.name),
            count(stack.books as i64)
        );
    }
    out + "</ul>"
}

/// Covers with title and author; `series`: with the number in the series.
fn grid(me: &Me, books: &[Book], series: bool) -> String {
    let mut out = String::with_capacity(books.len() * 420 + 64);
    out += "<ul class=\"books\">";
    let reads = me.user.may(VIEW);
    for (n, b) in books.iter().enumerate() {
        // What is in sight at once should not wait.
        let lazy = if n < 12 { "" } else { " loading=\"lazy\"" };
        let id = b.id;
        // The reader knows what to do when there is nothing to show.
        let to = if reads { "/read" } else { "/library/book" };
        add!(out, "<li><a href=\"{to}/{id}\"><span class=\"cover\">{}", cover(b, "md", lazy));
        if b.read == 1 {
            add!(out, "<span class=\"mark\">{}<span class=\"off\">Finished</span></span>", icon("done"));
        } else if let Some(all) = b.place.filter(|p| *p > 0.0) {
            add!(out, "<progress value=\"{all:.3}\" aria-label=\"Read\"></progress>");
        }
        add!(out, "</span><b>{}</b><i>", esc(&b.title));
        if series {
            add!(out, "Book {}", library::float(b.index));
        }
        let all = b.ordered();
        let most = match me.set.authors_max {
            _ if series => 0,
            0 => all.len(),
            most => most,
        };
        for (n, a) in all.iter().take(most).enumerate() {
            add!(out, "{}{}", if n > 0 { ", " } else { "" }, esc(&library::shown(&a.name)));
        }
        out += "</i></a>";
        if reads {
            let title = esc(&b.title);
            add!(
                out,
                "<a class=\"icon\" href=\"/library/book/{id}\" aria-label=\"Details of {title}\">{}</a>",
                icon("more-vert")
            );
        }
        out += "</li>";
    }
    out + "</ul>"
}

/// The way to the other pages of a list.
fn pager(page: i64, pages: i64, at: &dyn Fn(i64) -> String) -> String {
    if pages < 2 {
        return String::new();
    }
    let mut out = String::from("<nav class=\"row pages\" aria-label=\"Pages\">");
    if page > 1 {
        add!(
            out,
            "<a class=\"icon\" rel=\"prev\" aria-label=\"Back\" href=\"{}\">{}</a>",
            at(page - 1),
            icon("chevron-left")
        );
    }
    let mut last = 0;
    for n in 1..=pages {
        if n != 1 && n != pages && (n - page).abs() > 1 {
            continue;
        }
        if n > last + 1 {
            out += "<span>…</span>";
        }
        let now = if n == page { " on\" aria-current=\"page" } else { "" };
        add!(out, "<a class=\"chip{now}\" href=\"{}\">{n}</a>", at(n));
        last = n;
    }
    if page < pages {
        add!(
            out,
            "<a class=\"icon\" rel=\"next\" aria-label=\"Next\" href=\"{}\">{}</a>",
            at(page + 1),
            icon("chevron-right")
        );
    }
    out + "</nav>"
}

/// A description, which came from anywhere, as HTML that can do no harm.
pub fn described(html: &str) -> String {
    let link = |to: &str| clean::harmless(to).then(|| to.to_string());
    let rules = clean::Rules { link: &link, media: &|_| None, style: false, frames: false };
    if !super::edit::tagged(html) {
        // Plain text keeps its paragraphs.
        let parts = html.split("\n\n").map(str::trim).filter(|p| !p.is_empty());
        return parts.map(|p| format!("<p>{}</p>", clean::clean(p, &rules).replace('\n', "<br>"))).collect();
    }
    let out = clean::clean(html, &rules);
    if clean::words(&out).is_empty() { String::new() } else { out }
}

/// Where the numbers other people gave a book lead: kind, name, address.
const PLACES: [(&str, &str, &str); 21] = [
    ("amazon", "Amazon", "https://amazon.com/dp/"),
    ("asin", "Amazon", "https://amazon.com/dp/"),
    ("babelio", "Babelio", "https://www.babelio.com/livres/titre/"),
    ("barnesnoble", "Barnes & Noble", "https://www.barnesandnoble.com/w/"),
    ("databazeknih", "Databáze knih", "https://www.databazeknih.cz/knihy/"),
    ("doi", "DOI", "https://dx.doi.org/"),
    ("douban", "Douban", "https://book.douban.com/subject/"),
    ("ebooks", "eBooks.com", "https://www.ebooks.com/en-us/book/"),
    ("goodreads", "Goodreads", "https://www.goodreads.com/book/show/"),
    ("google", "Google Books", "https://books.google.com/books?id="),
    ("isbn", "ISBN", "https://www.worldcat.org/isbn/"),
    ("isfdb", "ISFDB", "https://www.isfdb.org/cgi-bin/pl.cgi?"),
    ("issn", "ISSN", "https://portal.issn.org/resource/ISSN/"),
    ("kobo", "Kobo", "https://www.kobo.com/ebook/"),
    ("litres", "LitRes", "https://www.litres.ru/"),
    ("lubimyczytac", "Lubimyczytać", "https://lubimyczytac.pl/ksiazka/"),
    ("olid", "Open Library", "https://openlibrary.org/books/"),
    ("openlibrary", "Open Library", "https://openlibrary.org/books/"),
    ("smashwords", "Smashwords", "https://www.smashwords.com/books/view/"),
    ("storygraph", "StoryGraph", "https://app.thestorygraph.com/books/"),
    ("wikidata", "Wikidata", "https://www.wikidata.org/wiki/"),
];

fn identifier(kind: &str, value: &str) -> String {
    let kind = kind.to_lowercase();
    let place = PLACES.iter().find(|p| p.0 == kind).map(|p| (p.1.to_string(), p.2.to_string()));
    // "amazon_de" is a shop in another country.
    let shop = kind
        .strip_prefix("amazon_")
        .filter(|c| c.len() < 7 && c.chars().all(|c| c.is_ascii_alphabetic() || c == '_'));
    let shop = shop.map(|c| {
        let end =
            if matches!(c, "uk" | "jp" | "za" | "nz") { format!("co.{c}") } else { c.replace('_', ".") };
        (format!("Amazon.{end}"), format!("https://amazon.{end}/dp/"))
    });
    let shown = if kind == "isbn" || kind == "doi" || kind == "issn" {
        format!(" {}", esc(value))
    } else {
        String::new()
    };
    match place.or(shop) {
        Some((name, at)) => {
            // Some values are paths; their slashes stay.
            let value = util::encode(value).replace("%2F", "/");
            format!("<a href=\"{at}{value}\" rel=\"noreferrer\">{}</a>{shown}", esc(&name))
        }
        None if value.starts_with("https://") || value.starts_with("http://") => {
            format!("<a href=\"{}\" rel=\"noreferrer\">{}</a>", esc(value), esc(&kind))
        }
        None => format!("{} {}", esc(&kind), esc(value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_other_people() {
        assert!(
            identifier("isbn", "978\"<")
                .contains("/isbn/978%22%3C\" rel=\"noreferrer\">ISBN</a> 978&quot;&lt;")
        );
        assert!(identifier("amazon_uk", "B0").contains("https://amazon.co.uk/dp/B0"));
        assert_eq!(identifier("x<", "javascript:alert(1)"), "x&lt; javascript:alert(1)");
    }

    #[test]
    fn descriptions() {
        assert_eq!(described("a < b\n\nc\nd"), "<p>a &lt; b</p><p>c<br>d</p>");
        assert_eq!(described("<p> </p>"), "");
        let text = described("<p onclick=x>Hi <a href=\"javascript:x\">you</a><script>x</script></p>");
        assert!(text.contains("<p>Hi") && !text.contains("script") && !text.contains("onclick"), "{text}");
        assert!(stars(7).contains("★★★½<i>★</i>"));
    }
}
