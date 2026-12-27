//! Catalogs for reading apps (OPDS): Atom feeds with the addresses, ids and
//! fields they always had, so that what an app remembers stays right.

use std::sync::Arc;

use anyhow::{Result, bail};
use rusqlite::Connection;
use serde_json::json;

use super::files::{Client, Which, mime};
use super::library::{self, ALL, Book, Group, What, list, stamp};
use super::people::{
    self, AUTHOR, CATEGORY, DOWNLOAD, FORMAT, HOT, LANGUAGE, PUBLISHER, RANDOM, RATED, RATING, READ, RECENT,
    SERIES,
};
use super::{Books, Me, number, shelves};
use crate::html::esc;
use crate::http::{Req, Res, Status};
use crate::{add, util};

const FEED: &str = "application/atom+xml;profile=opds-catalog";
/// Apps know the catalog by this.
const ID: &str = "urn:uuid:2853dacf-ed79-42f5-8e8a-a7bb3d1ae6a2";
/// The most books in one answer to a search.
const FOUND: i64 = 500;
/// The most books in one part of the list of all.
const PART: i64 = 500;
/// The first page's link to that list, for the app: each part goes on after the
/// last book, so none is skipped when others come or go meanwhile.
const WHOLE: &str = "urn:brenreader:books-by-id";

/// The lists of the first page: who sees them, address, title, words.
const ROOMS: [(i64, &str, &str, &str); 14] = [
    (0, "books", "Books by title", "All books from A to Z"),
    (HOT, "hot", "Popular books", "Those downloaded most"),
    (RATED, "rated", "Top rated books", "Those with five stars"),
    (RECENT, "new", "New books", "Those added last"),
    (RANDOM, "discover", "Random books", "A few you may have forgotten"),
    (READ, "readbooks", "Read books", "Those you finished"),
    (READ, "unreadbooks", "Unread books", "Those still to read"),
    (AUTHOR, "author", "Authors", "Books by author"),
    (PUBLISHER, "publisher", "Publishers", "Books by publisher"),
    (CATEGORY, "category", "Categories", "Books by category"),
    (SERIES, "series", "Series", "Books by series"),
    (LANGUAGE, "language/", "Languages", "Books by language"),
    (RATING, "ratings", "Ratings", "Books by rating"),
    (FORMAT, "formats", "File types", "Books by file type"),
];

/// The entries of a page, and how many there are on all pages.
type Part = (String, i64);

fn stranger() -> Res {
    Res::text("Please log in.").code(401).with("WWW-Authenticate", "Basic realm=\"Authentication Required\"")
}

/// "2025-07-31T12:34:56+00:00"
fn iso(at: i64) -> String {
    format!("{}+00:00", stamp(at)[..19].replace(' ', "T"))
}

impl Books {
    /// Who asks, by the name and password an app sends along. None: they are
    /// wrong or missing.
    fn caller(&self, req: &Req) -> Result<Option<Me>> {
        let sent = req.header("authorization").and_then(|h| h.split_once(' '));
        let sent = sent.filter(|s| s.0.eq_ignore_ascii_case("basic")).and_then(|s| util::unb64(s.1.trim()));
        let sent = sent.map(|s| String::from_utf8_lossy(&s).into_owned());
        let Some((name, password)) = sent.as_deref().and_then(|s| s.split_once(':')) else {
            return Ok(None);
        };
        let Some(user) = crate::server().accounts.app(req, name, password)?.map(|m| m.books) else {
            return Ok(None);
        };
        Ok(people::user(&*self.db()?, user)?.map(|u| Me::new(u, self.settings())))
    }

    /// Everything below /opds.
    pub fn feeds(self: &Arc<Self>, req: &mut Req, path: &[&str]) -> Result<Res> {
        let Some(me) = self.caller(req)? else { return Ok(stranger()) };
        match path {
            ["download", id, format] => {
                if !me.user.may(DOWNLOAD) {
                    return Ok(stranger());
                }
                let kobo = req.header("user-agent").is_some_and(|a| a.eq_ignore_ascii_case("kobo"));
                let client = if kobo { Client::Kobo } else { Client::Browser };
                let screen = req.arg("fit").filter(|_| !req.is_post());
                if let Some(screen) = screen
                    && let Some(smaller) = self.fitted(&me, number(id)?, format, &screen)?
                {
                    return Ok(smaller);
                }
                return self.download(req, &me, number(id)?, format, client);
            }
            ["cover" | "thumb_240_240" | "cover_240_240" | "cover_90_90", id] => {
                return self.cover(req, &me, Which::Id(number(id)?), "og");
            }
            _ => {}
        }
        let db = self.db()?;
        let name = esc(&me.set.name);
        match path {
            ["osd"] => return Ok(answer(description(&me))),
            ["stats"] => {
                let count = |table: &str| {
                    library::number(&db, &format!("SELECT count(*) FROM lib.{table}"), &me, &[])
                };
                return Ok(Res::json(&json!({
                    "books": count("books")?,
                    "authors": count("authors")?,
                    "categories": count("tags")?,
                    "series": count("series")?,
                })));
            }
            _ => {}
        }
        let offset = req.arg("offset").and_then(|o| o.parse().ok()).unwrap_or(0i64).clamp(0, 1 << 40);
        let search = path.first() == Some(&"search");
        let per = if search { FOUND } else { me.set.per_page };
        let see = |bit: i64| if me.user.sees(bit) { Ok(()) } else { Err(Status(404)) };
        let books = |what: &What, order: &str| -> Result<Part> {
            let page = list(&db, &me, what, order, per, offset, true)?;
            Ok((entries(&page)?, library::count(&db, &me, what)?))
        };
        let links = |all: Vec<(String, String)>| -> Part {
            let mut out = String::new();
            for (title, to) in all.iter().skip(offset as usize).take(per as usize) {
                let (title, now) = (esc(title), iso(library::now()));
                add!(out, "<entry><title>{title}</title><id>{to}</id><updated>{now}</updated>");
                add!(out, "<link rel=\"subsection\" type=\"{FEED}\" href=\"{to}\"/></entry>\n");
            }
            (out, all.len() as i64)
        };
        // Lists by letter; "00" is everything.
        let letters = |list: &str, all: Vec<String>| {
            let to = |l: &str| format!("/opds/{list}/letter/{}", util::encode(l));
            let one = all.iter().filter(|l| !l.is_empty()).map(|l| (l.clone(), to(l)));
            let all = (!all.is_empty()).then(|| ("All".to_string(), to("00")));
            links(all.into_iter().chain(one).collect())
        };
        let by_title = |x: &str, order: &str| match x {
            "00" => books(&ALL, order),
            x => books(&What { filter: STARTS, args: &[(":x", &x)], ..ALL }, order),
        };
        let mut last = None;
        let (body, total) = match path {
            [] => (rooms(&me), 0),
            ["all"] => {
                let page = part(&db, &me, req.arg("after").map_or(Ok(0), |a| number(&a))?)?;
                last = page.last().filter(|_| page.len() as i64 == PART).map(|b| b.id);
                (entries(&page)?, 0)
            }
            ["books"] => {
                let sql = format!(
                    "SELECT DISTINCT upper(substr(b.sort, 1, 1)) FROM books b WHERE {} ORDER BY 1",
                    me.scope(false)
                );
                letters("books", library::rows(&db, &sql, &me, &[], |r| r.get(0))?)
            }
            ["books", "letter", x] => by_title(x, "b.sort")?,
            ["new"] => {
                see(RECENT)?;
                books(&ALL, "b.timestamp DESC")?
            }
            ["discover"] => {
                see(RANDOM)?;
                (entries(&list(&db, &me, &ALL, "random()", per, 0, true)?)?, 0)
            }
            ["rated"] => {
                see(RATED)?;
                books(&What { filter: library::BEST, ..ALL }, "b.timestamp DESC")?
            }
            ["hot"] => {
                see(HOT)?;
                books(&What { join: library::DOWNLOADS, ..ALL }, "d.n DESC")?
            }
            ["readbooks" | "unreadbooks"] => {
                if !me.user.sees(READ) {
                    bail!(Status(403));
                }
                let read = library::FINISHED;
                let filter = if path[0] == "readbooks" { read.into() } else { format!("NOT {read}") };
                books(&What { filter: &filter, ..ALL }, "b.id")?
            }
            ["shelfindex"] => {
                let title =
                    |s: &shelves::Shelf| format!("{}{}", s.name, if s.public { " (Public)" } else { "" });
                let all = shelves::all(&db, &me)?;
                links(all.iter().map(|s| (title(s), format!("/opds/shelf/{}", s.id))).collect())
            }
            ["shelf", id] => match shelves::get(&db, number(id)?)?.filter(|s| s.visible(&me)) {
                Some(s) => {
                    let on =
                        What { join: shelves::BOOKS, filter: "h.shelf = :x", args: &[(":x", &s.id)], ..ALL };
                    books(&on, "h.\"order\"")?
                }
                None => Default::default(),
            },
            ["search", ..] => {
                // Some apps write the words into the path, with "+" for spaces.
                let term = match req.raw.split_once("/search/") {
                    Some((_, words)) => util::decode(&words.replace('+', " ")),
                    None => req.arg("query").unwrap_or_default(),
                };
                match library::words(&term) {
                    Some(words) => {
                        let filter = library::found();
                        books(
                            &What { filter: &filter, args: &[(":words", &words)], archived: true, ..ALL },
                            "b.sort",
                        )?
                    }
                    None => Default::default(),
                }
            }
            [key, rest @ ..] => {
                let group = Group::of(key).ok_or(Status(404))?;
                let by_letter = matches!(*key, "author" | "category" | "series");
                match rest {
                    [] | ["letter", _] => {
                        see(group.bit)?;
                        let mut all = group.members(&db, &me, false)?;
                        if by_letter && rest.is_empty() {
                            let first =
                                |sort: &str| sort.chars().next().map(|c| c.to_ascii_uppercase().to_string());
                            let mut found: Vec<String> = all.iter().filter_map(|m| first(&m.sort)).collect();
                            found.sort();
                            found.dedup();
                            letters(key, found)
                        } else {
                            if let ["letter", x] = rest
                                && *x != "00"
                            {
                                let x = x.to_ascii_uppercase();
                                all.retain(|m| m.sort.to_ascii_uppercase().starts_with(&x));
                            }
                            let to = |id: &str| format!("/opds/{key}/{}", util::encode(id));
                            links(all.into_iter().map(|m| (m.name, to(&m.id))).collect())
                        }
                    }
                    [id] => {
                        if *key != "formats" {
                            number(id)?;
                        }
                        let filter = group.books(id);
                        let order = if *key == "series" { "b.series_index" } else { "b.timestamp DESC" };
                        books(&What { filter: &filter, args: &[(":x", id)], ..ALL }, order)?
                    }
                    _ => bail!(Status(404)),
                }
            }
        };
        let mut out = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <feed xmlns=\"http://www.w3.org/2005/Atom\" xmlns:dcterms=\"http://purl.org/dc/terms/\">\n\
             <icon>/favicon.ico</icon>\n<id>{ID}</id>\n<updated>{}</updated>\n\
             <title>{name}</title>\n<author><name>{name}</name></author>\n",
            iso(library::now())
        );
        let mut link = |rel: &str, to: &str, more: &str| {
            let kind = if path.is_empty() { "kind=navigation" } else { "type=feed;kind=navigation" };
            add!(out, "<link rel=\"{rel}\"{more} href=\"{}\" type=\"{FEED};{kind}\"/>\n", esc(to));
        };
        let here = if path.is_empty() { "/opds" } else { &req.raw };
        link("self", &if req.query.is_empty() { here.into() } else { format!("{here}?{}", req.query) }, "");
        link("start", "/opds", "");
        if path.is_empty() {
            link(WHOLE, "/opds/all", "");
        } else {
            link("up", "/opds", "");
        }
        if let Some(id) = last {
            link("next", &format!("/opds/all?after={id}"), "");
        }
        let mut args = String::new();
        for (name, value) in req.args().iter().filter(|a| a.0 != "offset") {
            add!(args, "{}={}&", util::encode(name), util::encode(value));
        }
        let page = offset / per + 1;
        let at = |offset: i64| format!("{here}?{args}offset={offset}");
        if page > 1 {
            link("first", here, "");
            link("previous", &at((page - 2) * per), "");
        }
        if page * per < total {
            link("next", &at(page * per), " title=\"Next\"");
        }
        out += "<link rel=\"search\" href=\"/opds/osd\" type=\"application/opensearchdescription+xml\"/>\n\
                <link rel=\"search\" title=\"Search\" href=\"/opds/search/{searchTerms}\" type=\"application/atom+xml\"/>\n";
        out += &body;
        out += "</feed>\n";
        Ok(answer(out))
    }
}

/// All books by number, those after `after`.
fn part(db: &Connection, me: &Me, after: i64) -> Result<Vec<Book>> {
    list(db, me, &What { filter: "b.id > :x", args: &[(":x", &after)], ..ALL }, "b.id", PART, 0, true)
}

/// The condition for titles that begin with `:x`.
const STARTS: &str = "upper(substr(b.sort, 1, length(:x))) = upper(:x)";

fn answer(mut xml: String) -> Res {
    // XML has no place for these, not even escaped.
    let odd = |c: char| (c < ' ' && !matches!(c, '\n' | '\t' | '\r')) || matches!(c, '\u{fffe}' | '\u{ffff}');
    if xml.contains(odd) {
        xml.retain(|c| !odd(c));
    }
    Res::xml("application/atom+xml; charset=utf-8", xml).with("Cache-Control", "private, no-cache")
}

/// The first page.
fn rooms(me: &Me) -> String {
    let mut out = String::new();
    let now = iso(library::now());
    let all = ROOMS.iter().filter(|r| me.user.sees(r.0));
    for (_, path, title, words) in all.chain([&(0, "shelfindex", "Shelves", "Books by shelf")]) {
        add!(
            out,
            "<entry><title>{title}</title><id>/opds/{path}</id><updated>{now}</updated>\
             <link href=\"/opds/{path}\" type=\"{FEED}\"/><content type=\"text\">{words}</content></entry>\n"
        );
    }
    out
}

/// How to search, for programs.
fn description(me: &Me) -> String {
    let name = esc(&me.set.name);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <OpenSearchDescription xmlns=\"http://a9.com/-/spec/opensearch/1.1/\">\n\
         <ShortName>{name}</ShortName>\n<LongName>{name}</LongName>\n<Description>Books of {name}</Description>\n\
         <Url type=\"text/html\" template=\"/opds/search/{{searchTerms}}\"/>\n\
         <Url type=\"application/atom+xml\" template=\"/opds/search?query={{searchTerms}}\"/>\n\
         <SyndicationRight>open</SyndicationRight>\n<Language>en-EN</Language>\n\
         <OutputEncoding>UTF-8</OutputEncoding>\n<InputEncoding>UTF-8</InputEncoding>\n\
         </OpenSearchDescription>\n"
    )
}

/// The books of a page. Apps read the lines of the description, so each fact
/// has one of its own.
fn entries(books: &[Book]) -> Result<String> {
    let mut out = String::with_capacity(books.len() * 1536);
    for b in books {
        let (id, changed) = (b.id, iso(b.changed));
        add!(out, "<entry>\n<title>{}</title>\n<id>urn:uuid:{}</id>\n", esc(&b.title), esc(&b.uuid));
        add!(out, "<updated>{changed}</updated>\n");
        for a in b.ordered() {
            add!(out, "<author><name>{}</name></author>\n", esc(&library::shown(&a.name)));
        }
        if let Some(p) = b.publishers.first() {
            add!(out, "<publisher><name>{}</name></publisher>\n", esc(&p.name));
        }
        add!(out, "<published>{}</published>\n", iso(b.published));
        add!(out, "<dcterms:available>{}</dcterms:available>\n", iso(b.added));
        for l in &b.languages {
            add!(out, "<dcterms:language>{}</dcterms:language>\n", esc(l));
        }
        for t in &b.tags {
            let tag = esc(&t.name);
            add!(
                out,
                "<category scheme=\"http://www.bisg.org/standards/bisac_subject/index.html\" \
                 term=\"{tag}\" label=\"{tag}\"/>\n"
            );
        }
        out += "<content type=\"xhtml\"><div xmlns=\"http://www.w3.org/1999/xhtml\">\n";
        if let Some(r) = b.rating {
            add!(out, "RATING: {}<br/>\n", "★".repeat((r / 2).clamp(0, 5) as usize));
        }
        if !b.tags.is_empty() {
            let tags: Vec<&str> = b.tags.iter().map(|t| t.name.as_str()).collect();
            add!(out, "TAGS: {}<br/>\n", esc(&tags.join(", ")));
        }
        if let Some(s) = &b.series {
            let index = format!("{:.2}", b.index);
            add!(out, "SERIES: {} [{}]<br/>\n", esc(&s.name), index.trim_end_matches(".00"));
        }
        if let Some(text) = &b.comment {
            add!(out, "<p>{}</p>\n", esc(text));
        }
        out += "</div></content>\n";
        if b.cover {
            for rel in ["image", "image/thumbnail"] {
                add!(
                    out,
                    "<link rel=\"http://opds-spec.org/{rel}\" href=\"/opds/cover/{id}\" type=\"image/jpeg\"/>\n"
                );
            }
        }
        for f in &b.formats {
            let kind = f.kind.to_lowercase();
            add!(
                out,
                "<link rel=\"http://opds-spec.org/acquisition\" href=\"/opds/download/{id}/{}/\" length=\"{}\" \
                 title=\"{}\" mtime=\"{changed}\" type=\"{}\"/>\n",
                util::encode(&kind),
                f.size,
                esc(&f.kind),
                mime(&kind)
            );
        }
        out += "</entry>\n";
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_letters_stay_out() {
        let crate::http::Out::Bytes(b) = answer("a\u{b}b\n\u{ffff}ü".into()).body else { panic!() };
        assert_eq!(b, "ab\nü".as_bytes());
        assert_eq!(iso(0), "1970-01-01T00:00:00+00:00");
    }

    #[test]
    fn parts_skip_no_book_while_others_change() {
        let at = std::env::temp_dir().join(format!("brenreader-{}", util::token(8)));
        std::fs::create_dir(&at).unwrap();
        let own = at.join("server.db");
        crate::sync::Sync::load(&own).unwrap();
        let books = Books::load(&at.join("library"), &at.join("books"), &at.join("cache"), &own).unwrap();
        let id = books.newcomer("reader", "", "Password-1", false).unwrap().unwrap();
        let db = books.db().unwrap();
        let me = Me::new(people::user(&db, id).unwrap().unwrap(), books.settings());
        let run = |sql: &str| {
            db.execute_batch(sql).unwrap();
            db.commit().unwrap();
        };
        let ids = |after: i64| -> Vec<i64> { part(&db, &me, after).unwrap().iter().map(|b| b.id).collect() };
        run(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION SELECT i + 1 FROM n WHERE i < {})
             INSERT INTO books (id, title) SELECT i, 'Book ' || i FROM n",
            PART * 2
        ));
        assert_eq!(ids(0), (1..=PART).collect::<Vec<_>>());
        // Some already read go, others get a new title, and one comes.
        run("DELETE FROM books WHERE id < 6; UPDATE books SET title = 'A' WHERE id > 900");
        run("INSERT INTO books (title) VALUES ('Another')");
        assert_eq!(ids(PART), (PART + 1..=PART * 2).collect::<Vec<_>>());
        assert_eq!(ids(PART * 2), [PART * 2 + 1]);
        // The last one read may be gone, too.
        run("DELETE FROM books WHERE id = 500");
        assert_eq!(ids(PART)[0], PART + 1);
        // Hidden books are not for this reader.
        run(&format!("INSERT INTO archived_book (user_id, book_id, is_archived) VALUES ({id}, 501, 1)"));
        assert_eq!(ids(PART)[0], PART + 2);
        drop(db);
        std::fs::remove_dir_all(at).unwrap();
    }
}
