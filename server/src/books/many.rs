//! Things done to several books at once.

use anyhow::{Result, bail};
use rusqlite::ToSql;

use super::edit::{Change, parts};
use super::library::{self, What};
use super::pages::{Look, count, page, title};
use super::people::{DELETE, EDIT};
use super::search::Asked;
use super::{Books, Me, shelves};
use crate::add;
use crate::html::esc;
use crate::http::{Req, Res, Status};
use crate::web::said;

impl Books {
    /// What the list to pick from sends: books, or the whole list, and what to
    /// do. Deleting and merging are asked about first.
    pub fn many(&self, req: &mut Req, me: &Me) -> Result<Res> {
        let form = req.form(4 << 20, None)?;
        let own = ["do", "book", "all", "tags", "sure"];
        let look = Look(
            form.fields.iter().filter(|f| !own.contains(&f.0.as_str()) && !f.1.is_empty()).cloned().collect(),
        );
        let back = look.with("select", "1");
        let mut books: Vec<i64> = form.all("book").filter_map(|b| b.parse().ok()).collect();
        if form.has("all") {
            let db = self.db()?;
            let asked = Asked::read(&look)?;
            let args: Vec<_> = asked.args.iter().map(|a| (a.0.as_str(), &a.1 as &dyn ToSql)).collect();
            let shelf = !look.get("shelf").is_empty();
            if shelf {
                let shelf = shelves::get(&db, super::number(look.get("shelf"))?)?;
                shelf.filter(|s| s.visible(me)).ok_or(Status(404))?;
            }
            let join = if shelf { shelves::BOOKS } else { "" };
            let what = What { join, filter: &asked.filter, args: &args, archived: asked.archived || shelf };
            books = library::list(&db, me, &what, "b.sort", -1, 0, false)?.iter().map(|b| b.id).collect();
        }
        let todo = form.get("do");
        if books.is_empty() || todo.is_empty() {
            return Ok(said(back, "Pick some books and what to do with them."));
        }
        let n = count(books.len() as i64);
        let (what, shelf) = todo.split_once(' ').unwrap_or((todo, ""));
        let done = match what {
            "finished" | "favorite" | "archived" => {
                self.turn(me, what, &books, Some(true))?;
                format!("Done for {n}.")
            }
            "unfinished" | "unfavorite" | "unarchived" => {
                self.turn(me, &what[2..], &books, Some(false))?;
                format!("Done for {n}.")
            }
            "send" => self.send(me, shelf, &books, Some(true))?.replace("loads it", &format!("loads {n}")),
            "on" | "off" => {
                let db = self.db()?;
                let shelf = shelves::editable(&db, me, super::number(shelf)?)?;
                for book in &books {
                    library::by_id(&db, me, *book)?.ok_or(Status(404))?;
                    match what {
                        "on" => shelves::add(&db, shelf.id, *book)?,
                        _ => shelves::remove(&db, shelf.id, *book)?,
                    };
                }
                db.commit()?;
                let words = if what == "on" { "now on" } else { "no longer on" };
                format!("{n} {words} “{}”.", shelf.name)
            }
            "tag" | "untag" => {
                me.need(EDIT)?;
                let named = parts(form.get("tags"), ',');
                if named.is_empty() {
                    return Ok(said(back, "Name the tags in the field for them."));
                }
                let mut edit = self.edit()?;
                for id in &books {
                    let b = library::by_id(&edit.db, me, *id)?.ok_or(Status(404))?;
                    let mut tags: Vec<String> = b.tags.into_iter().map(|t| t.name).collect();
                    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
                    tags.retain(|t| !named.iter().any(|n| same(n, t)));
                    if what == "tag" {
                        tags.extend(named.iter().cloned());
                    }
                    edit.change(*id, &Change { tags: Some(tags), ..Change::default() })?;
                }
                edit.finish()?;
                format!("Done for {n}.")
            }
            "delete" | "merge" => {
                me.need(if what == "merge" { EDIT | DELETE } else { DELETE })?;
                if what == "merge" && books.len() < 2 {
                    return Ok(said(back, "Pick two or more books to merge."));
                }
                let mut edit = self.edit()?;
                let mut all = vec![];
                for id in &books {
                    all.push(library::by_id(&edit.db, me, *id)?.ok_or(Status(404))?);
                }
                if !form.has("sure") {
                    let (ask, yes) = match what {
                        "merge" => (
                            format!(
                                "The first gets the files and details it lacks from the others, and those are deleted: {n}."
                            ),
                            "Merge",
                        ),
                        _ => (format!("These are deleted with all their files: {n}."), "Delete"),
                    };
                    let mut out = title(&format!("{yes}?"), "") + &format!("<p>{ask}</p><ol>");
                    for b in all.iter().take(100) {
                        add!(out, "<li>{} <small>{}</small></li>", esc(&b.title), esc(&b.by()));
                    }
                    out += "</ol>";
                    if all.len() > 100 {
                        add!(out, "<p>and {} more.</p>", all.len() - 100);
                    }
                    add!(
                        out,
                        "<form method=\"post\" action=\"/library/many\">{}<input type=\"hidden\" name=\"do\" value=\"{what}\">\
                         <input type=\"hidden\" name=\"sure\" value=\"1\">",
                        look.hidden(&["select"])
                    );
                    for id in &books {
                        add!(out, "<input type=\"hidden\" name=\"book\" value=\"{id}\">");
                    }
                    add!(
                        out,
                        "<p class=\"row\"><button class=\"main\">{yes}</button><a class=\"button\" href=\"{}\">Cancel</a></p></form>",
                        esc(&back)
                    );
                    return Ok(page(me, yes, &format!("<div class=\"page\">{out}</div>")));
                }
                match what {
                    "merge" => edit.merge(books[0], &books[1..])?,
                    _ => books.iter().try_for_each(|id| edit.delete(*id))?,
                }
                edit.finish()?;
                match what {
                    "merge" => format!("“{}” has it all now.", all[0].title),
                    _ => format!("{n} deleted."),
                }
            }
            _ => bail!(Status(400)),
        };
        Ok(said(back, &done))
    }
}
