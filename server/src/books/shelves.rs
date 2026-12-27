//! Shelves: lists of books people make, for themselves or for all. A Kobo
//! calls them collections.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::library::{self, ORDERS, What, moment, now, stamp};
use super::pages::{self, page, title};
use super::{Books, Me, people, uuid4};
use crate::add;
use crate::html::esc;
use crate::http::{Req, Res, Status};
use crate::web::{self, check, field, icon_link, said, select};

#[derive(Clone, Debug, Default)]
pub struct Shelf {
    pub id: i64,
    pub uuid: String,
    pub name: String,
    pub public: bool,
    pub owner: i64,
    pub kobo: bool,
    pub created: i64,
    pub changed: i64,
}

const FIELDS: &str = "h.id, h.uuid, h.name, h.is_public, h.user_id, h.kobo_sync, h.created, h.last_modified";

/// Joins the books of shelves, `h.shelf`, to a list.
pub const BOOKS: &str = "JOIN book_shelf_link h ON h.book_id = b.id";

impl Shelf {
    fn row(r: &Row) -> rusqlite::Result<Shelf> {
        let text = |i: usize| Ok::<_, rusqlite::Error>(r.get::<_, Option<String>>(i)?.unwrap_or_default());
        let number = |i: usize| Ok::<_, rusqlite::Error>(r.get::<_, Option<i64>>(i)?.unwrap_or(0));
        Ok(Shelf {
            id: r.get(0)?,
            uuid: text(1)?,
            name: text(2)?,
            public: number(3)? != 0,
            owner: number(4)?,
            kobo: number(5)? != 0,
            created: moment(&text(6)?),
            changed: moment(&text(7)?),
        })
    }

    pub fn visible(&self, me: &Me) -> bool {
        self.public || self.owner == me.user.id
    }

    pub fn editable(&self, me: &Me) -> bool {
        match self.public {
            true => me.user.may(people::PUBLIC_SHELVES),
            false => self.owner == me.user.id,
        }
    }
}

pub fn get(db: &Connection, id: i64) -> Result<Option<Shelf>> {
    let sql = format!("SELECT {FIELDS} FROM shelf h WHERE h.id = ?");
    Ok(db.prepare_cached(&sql)?.query_row([id], Shelf::row).optional()?)
}

/// The shelves this visitor may look at, by name.
pub fn all(db: &Connection, me: &Me) -> Result<Vec<Shelf>> {
    let sql =
        format!("SELECT {FIELDS} FROM shelf h WHERE h.is_public = 1 OR h.user_id = ? ORDER BY h.name, h.id");
    let mut stmt = db.prepare_cached(&sql)?;
    let all: Vec<Shelf> = stmt.query_map([me.user.id], Shelf::row)?.collect::<rusqlite::Result<_>>()?;
    Ok(all.into_iter().filter(|s| s.visible(me)).collect())
}

pub fn create(db: &Connection, me: &Me, name: &str, public: bool, kobo: bool) -> Result<Shelf> {
    let at = stamp(now());
    db.execute(
        "INSERT INTO shelf (uuid, name, is_public, user_id, kobo_sync, created, last_modified)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![uuid4(), name, public, me.user.id, kobo, at, at],
    )?;
    Ok(get(db, db.last_insert_rowid())?.unwrap_or_default())
}

/// Removes a shelf and leaves a note for its owner's Kobo.
pub fn delete(db: &Connection, shelf: &Shelf) -> Result<()> {
    db.execute("DELETE FROM book_shelf_link WHERE shelf = ?", [shelf.id])?;
    db.execute("DELETE FROM shelf WHERE id = ?", [shelf.id])?;
    db.execute(
        "INSERT INTO shelf_archive (uuid, user_id, last_modified) VALUES (?, ?, ?)",
        params![shelf.uuid, shelf.owner, stamp(now())],
    )?;
    Ok(())
}

/// Puts a book at the end. False when it was there.
pub fn add(db: &Connection, shelf: i64, book: i64) -> Result<bool> {
    let at = stamp(now());
    let added = db
        .prepare_cached(
            "INSERT INTO book_shelf_link (book_id, \"order\", shelf, date_added)
             SELECT ?1, (SELECT ifnull(max(\"order\"), 0) + 1 FROM book_shelf_link WHERE shelf = ?2), ?2, ?3
             WHERE NOT EXISTS (SELECT 1 FROM book_shelf_link WHERE shelf = ?2 AND book_id = ?1)",
        )?
        .execute(params![book, shelf, at])?;
    touch(db, shelf)?;
    Ok(added > 0)
}

/// The shelves a book is on.
pub fn with(db: &Connection, book: i64) -> Result<HashSet<i64>> {
    let mut stmt = db.prepare_cached("SELECT shelf FROM book_shelf_link WHERE book_id = ?")?;
    Ok(stmt.query_map([book], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

pub fn remove(db: &Connection, shelf: i64, book: i64) -> Result<bool> {
    let gone = db.execute("DELETE FROM book_shelf_link WHERE shelf = ? AND book_id = ?", [shelf, book])?;
    touch(db, shelf)?;
    Ok(gone > 0)
}

/// Tells Kobos that something about the shelf is new.
fn touch(db: &Connection, shelf: i64) -> Result<()> {
    db.execute("UPDATE shelf SET last_modified = ? WHERE id = ?", params![stamp(now()), shelf])?;
    Ok(())
}

// ------------------------------------------------------------------ pages

impl Books {
    /// All shelves this reader may see.
    pub fn shelves(&self, me: &Me) -> Result<Res> {
        let db = self.db()?;
        let sql = format!(
            "SELECT h.shelf, count(*) FROM book_shelf_link h JOIN books b ON b.id = h.book_id WHERE {} GROUP BY 1",
            me.scope(true)
        );
        let row = |r: &Row| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?));
        let counts: HashMap<i64, i64> = library::rows(&db, &sql, me, &[], row)?.into_iter().collect();
        let mut out = title("Shelves", &icon_link("/library/shelf/new", "add", "New shelf"));
        let all = all(&db, me)?;
        if all.is_empty() {
            out += &web::empty("bookmarks", "Shelves collect books for a topic, a trip or your Kobo.");
        }
        out += "<ul class=\"rows\">";
        for s in &all {
            let mut more = vec![pages::count(counts.get(&s.id).copied().unwrap_or(0))];
            if s.public {
                more.push("public".into());
            }
            if s.kobo && me.set.kobo && s.owner == me.user.id {
                more.push("on the Kobo".into());
            }
            add!(
                out,
                "<li><a class=\"line\" href=\"/library?shelf={}\">{}</a><small>{}</small></li>",
                s.id,
                esc(&s.name),
                more.join(" · ")
            );
        }
        Ok(page(me, "Shelves", &format!("<div class=\"page\">{out}</ul></div>")))
    }

    pub fn delete_shelf(&self, me: &Me, id: i64) -> Result<Res> {
        let db = self.db()?;
        let shelf = editable(&db, me, id)?;
        delete(&db, &shelf)?;
        db.commit()?;
        Ok(said("/library/shelves", &format!("“{}” is gone. Its books are still here.", shelf.name)))
    }

    /// A new shelf, or name, rights, order and books of one there is.
    pub fn edit_shelf(&self, req: &mut Req, me: &Me, id: i64) -> Result<Res> {
        let mut shelf = match id {
            0 => Shelf { owner: me.user.id, ..Shelf::default() },
            id => editable(&*self.db()?, me, id)?,
        };
        let new = id == 0;
        let mut wrong = String::new();
        let mut book = req.arg("book").unwrap_or_default();
        if req.is_post() {
            let form = req.form(4 << 20, None)?;
            shelf.name = form.get("title").trim().to_string();
            let public = form.has("is_public");
            if public && !me.user.may(people::PUBLIC_SHELVES) {
                bail!(Status(403));
            }
            shelf.public = public;
            if me.set.kobo {
                shelf.kobo = form.has("kobo_sync");
            }
            book = form.get("book").to_string();
            let db = self.db()?;
            if shelf.name.is_empty() {
                wrong = "The shelf needs a name.".into();
            } else if taken(&db, &shelf)? {
                wrong = "There is a shelf of that name already.".into();
            } else {
                if new {
                    shelf = create(&db, me, &shelf.name, public, shelf.kobo)?;
                } else {
                    db.execute(
                        "UPDATE shelf SET name = ?, is_public = ?, kobo_sync = ? WHERE id = ?",
                        params![shelf.name, public, shelf.kobo, shelf.id],
                    )?;
                    let mut places: Vec<(f64, i64)> = vec![];
                    for (name, value) in &form.fields {
                        let id = |prefix: &str| name.strip_prefix(prefix).and_then(|n| n.parse::<i64>().ok());
                        if let Some(book) = id("place_") {
                            places.push((value.trim().parse().unwrap_or(f64::MAX), book));
                        } else if let Some(book) = id("drop_") {
                            remove(&db, shelf.id, book)?;
                        }
                    }
                    places.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut stmt = db.prepare_cached(
                        "UPDATE book_shelf_link SET \"order\" = ? WHERE shelf = ? AND book_id = ?",
                    )?;
                    for (n, (_, book)) in places.iter().enumerate() {
                        stmt.execute(params![n as i64 + 1, shelf.id, book])?;
                    }
                    if let Some(by) = ORDERS[..8].iter().find(|o| o.0 == form.get("by")) {
                        arrange(&db, me, shelf.id, by.2)?;
                    }
                    touch(&db, shelf.id)?;
                }
                if shelf.kobo {
                    // It is wanted again.
                    let sql = "DELETE FROM shelf_archive WHERE uuid = ? AND user_id = ?";
                    db.execute(sql, params![shelf.uuid, shelf.owner])?;
                }
                let to = match book.parse::<i64>() {
                    Ok(book) if library::by_id(&db, me, book)?.is_some() => {
                        add(&db, shelf.id, book)?;
                        format!("/library/book/{book}")
                    }
                    _ => format!("/library?shelf={}", shelf.id),
                };
                db.commit()?;
                return Ok(said(to, &format!("“{}” is saved.", shelf.name)));
            }
        }
        let name = if new { "New shelf" } else { "Edit shelf" };
        let more = match new {
            true => String::new(),
            false => {
                let to = format!("/library/shelf/{id}/delete");
                web::act(&to, "icon", "delete", "Delete shelf", "Delete this shelf? The books stay.")
            }
        };
        let mut out = title(name, &more) + &web::wrong(&wrong);
        add!(out, "<form method=\"post\"><input type=\"hidden\" name=\"book\" value=\"{}\">", esc(&book));
        let focus = if new { " autofocus" } else { "" };
        out += &field("title", "Name", &shelf.name, &format!(" required maxlength=\"200\"{focus}"));
        if me.user.may(people::PUBLIC_SHELVES) {
            out += &check("is_public", "Everybody can see it", shelf.public);
        }
        if me.set.kobo && shelf.owner == me.user.id {
            out += &check("kobo_sync", "Show it on my Kobo", shelf.kobo);
        } else if shelf.kobo {
            out += "<input type=\"hidden\" name=\"kobo_sync\" value=\"on\">";
        }
        if !new {
            out += &order_list(&*self.db()?, me, shelf.id)?;
        }
        let back = if new { "/library/shelves".into() } else { format!("/library?shelf={id}") };
        add!(
            out,
            "<p class=\"row\"><button class=\"main\">Save</button><a class=\"button\" href=\"{back}\">Cancel</a></p></form>"
        );
        Ok(page(me, name, &format!("<div class=\"page\">{out}</div>")))
    }

    /// One book on or off a shelf, from the book's page.
    pub fn put(&self, me: &Me, wanted: bool, shelf: i64, book: i64) -> Result<Res> {
        let db = self.db()?;
        let shelf = editable(&db, me, shelf)?;
        library::by_id(&db, me, book)?.ok_or(Status(404))?;
        if wanted {
            add(&db, shelf.id, book)?;
        } else {
            remove(&db, shelf.id, book)?;
        }
        db.commit()?;
        let words = if wanted { "Now on" } else { "No longer on" };
        Ok(said(format!("/library/book/{book}"), &format!("{words} “{}”.", shelf.name)))
    }
}

/// A shelf this reader may change.
pub fn editable(db: &Connection, me: &Me, id: i64) -> Result<Shelf> {
    let shelf = get(db, id)?.filter(|s| s.visible(me)).ok_or(Status(404))?;
    if !shelf.editable(me) {
        bail!(Status(403));
    }
    Ok(shelf)
}

/// Whether another shelf that the same people see has this name.
fn taken(db: &Connection, s: &Shelf) -> Result<bool> {
    let sql = "SELECT 1 FROM shelf WHERE name = ?1 AND id <> ?2 AND is_public = ?3 AND (?3 OR user_id = ?4)";
    Ok(db.prepare_cached(sql)?.exists(params![s.name, s.id, s.public, s.owner])?)
}

/// Brings a shelf into one of the usual orders.
fn arrange(db: &Connection, me: &Me, shelf: i64, order: &str) -> Result<()> {
    let what = What { join: BOOKS, filter: "h.shelf = :x", args: &[(":x", &shelf)], archived: true };
    let books = library::list(db, me, &what, order, -1, 0, false)?;
    let sql = "UPDATE book_shelf_link SET \"order\" = ? WHERE shelf = ? AND book_id = ?";
    let mut stmt = db.prepare_cached(sql)?;
    for (n, b) in books.iter().enumerate() {
        stmt.execute([n as i64 + 1, shelf, b.id])?;
    }
    Ok(())
}

fn order_list(db: &Connection, me: &Me, shelf: i64) -> Result<String> {
    let what = What { join: BOOKS, filter: "h.shelf = :x", args: &[(":x", &shelf)], archived: true };
    let books = library::list(db, me, &what, "h.\"order\"", -1, 0, false)?;
    if books.is_empty() {
        return Ok(String::new());
    }
    let mut orders = vec![(String::new(), "As below".to_string())];
    orders.extend(ORDERS[..8].iter().map(|o| (o.0.to_string(), o.1.to_string())));
    let mut out = select("by", "Sort the books", "", &orders) + "<ol class=\"rows order\">";
    for (n, b) in books.iter().enumerate() {
        let (id, title) = (b.id, esc(&b.title));
        add!(
            out,
            "<li><input type=\"number\" name=\"place_{id}\" value=\"{}\" step=\"any\" aria-label=\"Place of {title}\">\
             <span class=\"grow\"><b>{title}</b> <small>{}</small></span>\
             <label class=\"check\"><input type=\"checkbox\" name=\"drop_{id}\"><span>Remove</span></label></li>",
            n + 1,
            esc(&b.by())
        );
    }
    Ok(out + "</ol>")
}
