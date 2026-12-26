//! The library: books from the catalog and local files, opening them in the
//! right engine, reading positions, and highlights, notes and bookmarks.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use crate::book::{self, Book};
use crate::comic::{self, Comic};
use crate::db::{self, db, view};
use crate::{jobs, net, pages, sync};

/// A book as the library shows it.
#[derive(Clone)]
pub struct Row {
    pub id: i64,
    pub title: String,
    pub author: String,
    pub series: String,
    pub description: String,
    /// The file's format; empty until it is downloaded.
    pub format: String,
    /// From the catalog, so its file can be downloaded again.
    pub remote: bool,
    pub progress: f64,
    pub opened: i64,
    pub finished: bool,
    pub favorite: bool,
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Show {
    #[default]
    All,
    Reading,
    Offline,
    Finished,
    Favorites,
}

#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub enum Sort {
    #[default]
    Recent,
    Added,
    Title,
    Author,
    Series,
}

fn is_comic(path: &Path) -> bool {
    path.is_dir()
        || matches!(
            book::extension(path).as_str(),
            "cbz" | "cbr" | "cb7" | "cbt" | "zip" | "rar" | "7z" | "tar"
        )
}

pub(crate) fn cover_path(id: i64) -> Result<PathBuf> {
    let dir = db::data_dir().join("covers");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(id.to_string()))
}

const COLUMNS: &str = "id, title, author, series, description, path, remote IS NOT NULL, progress,
    opened, finished, favorite";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let path: Option<String> = r.get(5)?;
    Ok(Row {
        id: r.get(0)?,
        title: r.get(1)?,
        author: r.get(2)?,
        series: r.get(3)?,
        description: r.get(4)?,
        format: path.map_or(String::new(), |p| book::extension(Path::new(&p))),
        remote: r.get(6)?,
        progress: r.get(7)?,
        opened: r.get(8)?,
        finished: r.get(9)?,
        favorite: r.get(10)?,
    })
}

pub fn book(id: i64) -> Result<Row> {
    let sql = format!("SELECT {COLUMNS} FROM books WHERE id = ?");
    Ok(view().prepare_cached(&sql)?.query_row([id], row)?)
}

/// The name of a series and the number in it: the server writes "Name [2]".
pub fn series(text: &str) -> (&str, &str) {
    match text.split_once(" [") {
        Some((name, number)) => (name.trim_end(), number.trim_end_matches(']')),
        None => (text.trim_end(), ""),
    }
}

/// What a name is sorted by: "The Hobbit" is under H.
pub fn filed(name: &str) -> String {
    let name = name.to_lowercase();
    let rest = ["the ", "an ", "a "]
        .iter()
        .find_map(|a| name.strip_prefix(a));
    rest.unwrap_or(&name).to_string()
}

pub fn books(show: Show, sort: Sort, q: &str) -> Result<Vec<Row>> {
    let mut filter = String::from(match show {
        Show::All => "1",
        Show::Offline => "path IS NOT NULL",
        Show::Reading => "opened > 0 AND progress < 0.99 AND NOT finished",
        Show::Finished => "finished",
        Show::Favorites => "favorite",
    });
    let query = db::fts_query(q);
    if !query.is_empty() {
        filter += " AND id IN (SELECT CAST(substr(r.doc, 2) AS INTEGER) FROM search s
                    JOIN search_rows r ON r.id = s.rowid WHERE s.search MATCH ? AND r.doc GLOB 'b*')";
    }
    // The server names a series "Name [2]": by name, then by number.
    let series =
        "series = '', rtrim(substr(series, 1, instr(series || ' [', ' [') - 1)) COLLATE NOCASE,
        CAST(substr(series, instr(series, ' [') + 2) AS REAL), title COLLATE NOCASE";
    // As `filed`.
    let title = "CASE WHEN title LIKE 'the %' THEN substr(title, 5)
                      WHEN title LIKE 'an %' THEN substr(title, 4)
                      WHEN title LIKE 'a %' THEN substr(title, 3) ELSE title END COLLATE NOCASE";
    let order = match sort {
        Sort::Title => title.to_string(),
        Sort::Author => format!("author = '', author COLLATE NOCASE, {series}"),
        Sort::Series => series.to_string(),
        Sort::Recent => "opened DESC, added DESC, id DESC".to_string(),
        Sort::Added => "added DESC, id DESC".to_string(),
    };
    let view = view();
    let mut stmt = view.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM books WHERE {filter} ORDER BY {order}"
    ))?;
    let values = (!query.is_empty()).then_some(query);
    let rows = stmt.query_map(rusqlite::params_from_iter(values), row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The book that was read last.
#[cfg(feature = "kobo")]
pub fn last() -> Option<i64> {
    let sql = "SELECT id FROM books WHERE opened > 0 ORDER BY opened DESC LIMIT 1";
    view().query_row(sql, [], |r| r.get(0)).ok()
}

/// Adds a local file (or a folder of pictures) to the library.
pub fn import(path: &Path) -> Result<i64> {
    let stored = db::to_stored(path);
    let known = db()
        .query_row("SELECT id FROM books WHERE path = ?", [&stored], |r| {
            r.get(0)
        })
        .optional()?;
    if let Some(id) = known {
        return Ok(id);
    }
    let extension = book::extension(path);
    let mut text = None;
    let (title, author, description, cover) = if is_comic(path) {
        let comic = comic::open(path)?;
        let cover = comic.page(0)?;
        (comic.title, comic.author, String::new(), Some(cover))
    } else if book::is_flow(&extension) {
        let (book, about) = book::load(path)?;
        let names = (book.outline.title.clone(), book.outline.author.clone());
        text = Some(book);
        (names.0, names.1, about.description, about.cover)
    } else {
        let (title, author, cover) =
            pages::describe(path).with_context(|| format!("cannot open .{extension} files"))?;
        (title, author, String::new(), cover)
    };
    let title = match title.trim().is_empty() {
        true => {
            let stem = path.file_stem().unwrap_or_default();
            stem.to_string_lossy().into_owned()
        }
        false => title,
    };
    let id = {
        let db = db();
        db.execute(
            "INSERT INTO books(title, author, description, series, links, cover, path, added) VALUES (?, ?, ?, '', '[]', '', ?, ?)",
            params![title, author, description, stored, db::now()],
        )?;
        let id = db.last_insert_rowid();
        let body = format!("{author} {description}");
        db::index(&db, &format!("b{id}"), "", &title, &body)?;
        id
    };
    if let Some(cover) = cover {
        std::fs::write(cover_path(id)?, cover)?;
    }
    if let Some(book) = text {
        remember(id, path, Arc::new(book));
    }
    Ok(id)
}

/// Removes a download (the catalog entry stays) or a local book's entry.
/// Files outside the app's folder are never deleted.
pub fn remove(id: i64) -> Result<()> {
    let db = db();
    let (path, remote): (Option<String>, bool) = db.query_row(
        "SELECT path, remote IS NOT NULL FROM books WHERE id = ?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if let Some(path) = path.filter(|p| Path::new(p).is_relative()) {
        let _ = std::fs::remove_file(db::from_stored(&path));
    }
    db.execute(
        "DELETE FROM search_rows WHERE doc = ? AND part != ''",
        [format!("b{id}")],
    )?;
    db.execute("DELETE FROM outlines WHERE book = ?", [id])?;
    if remote {
        db.execute("UPDATE books SET path = NULL WHERE id = ?", [id])?;
    } else {
        // Highlights and notes stay, with the title for export, as when a
        // catalog book disappears; book ids are never reused.
        db.execute(
            "INSERT OR REPLACE INTO mark_documents SELECT 'b' || id, title, author, '' FROM books
             WHERE id = ?1 AND EXISTS (SELECT 1 FROM marks WHERE doc = 'b' || ?1)",
            [id],
        )?;
        db.execute("DELETE FROM books WHERE id = ?", [id])?;
        db.execute("DELETE FROM search_rows WHERE doc = ?", [format!("b{id}")])?;
        let _ = std::fs::remove_file(cover_path(id)?);
    }
    Ok(())
}

pub fn cover(id: i64) -> Result<Vec<u8>> {
    let path = cover_path(id)?;
    if let Ok(bytes) = std::fs::read(&path) {
        return Ok(bytes);
    }
    let url: String =
        view().query_row("SELECT cover FROM books WHERE id = ?", [id], |r| r.get(0))?;
    if url.is_empty() {
        bail!("no cover");
    }
    let (_, bytes) = crate::opds::get(&url)?;
    std::fs::write(&path, &bytes)?;
    Ok(bytes)
}

/// A picture from the web, kept in the cache so articles read offline.
pub fn image(url: &str) -> Result<Vec<u8>> {
    use std::hash::{Hash, Hasher};
    if !url.starts_with("http") {
        bail!("not a web address");
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    let path = db::cache_dir("images")?.join(format!("{:016x}", hasher.finish()));
    if let Ok(bytes) = std::fs::read(&path) {
        return Ok(bytes);
    }
    let bytes = net::get(url)?;
    std::fs::write(&path, &bytes)?;
    // Trim only this disposable picture cache, never downloaded books/covers.
    static TRIM: std::sync::Mutex<i64> = std::sync::Mutex::new(0);
    if let Ok(mut last) = TRIM.try_lock()
        && db::now() - *last > 60
    {
        *last = db::now();
        let mut files: Vec<_> = std::fs::read_dir(db::cache_dir("images")?)?
            .flatten()
            .filter_map(|e| {
                let m = e.metadata().ok()?;
                m.is_file().then(|| (m.modified().ok(), m.len(), e.path()))
            })
            .collect();
        files.sort_by_key(|f| f.0);
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        for (_, size, file) in files {
            if total <= 512 << 20 {
                break;
            }
            if std::fs::remove_file(file).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
    Ok(bytes)
}

pub fn set_finished(id: i64, finished: bool) -> Result<()> {
    let sql = "UPDATE books SET finished = ? WHERE id = ?";
    db().execute(sql, params![finished, id])?;
    Ok(())
}

pub fn set_favorite(id: i64, favorite: bool) -> Result<()> {
    let sql = "UPDATE books SET favorite = ? WHERE id = ?";
    db().execute(sql, params![favorite, id])?;
    Ok(())
}

pub fn set_position(id: i64, position: &Value, progress: f64) -> Result<()> {
    db().prepare_cached("UPDATE books SET position = ?, progress = ? WHERE id = ?")?
        .execute(params![position.to_string(), progress, id])?;
    Ok(())
}

pub enum Engine {
    Flow(Arc<Book>),
    Comic(Arc<Comic>),
    /// Pages of a set size; an EPUB comes with its outline.
    Pages(pages::Doc, Option<Arc<Book>>),
}

pub struct Opened {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    /// Where reading stopped, as that engine's reader saved it.
    pub position: Value,
    pub engine: Engine,
}

/// Notes that somebody opened a book now.
pub fn opened(id: i64) {
    jobs::run(jobs::Kind::Action, move || {
        let sql = "UPDATE books SET opened = ? WHERE id = ?";
        let _ = db().execute(sql, params![db::now(), id]);
    });
}

/// Opens a book in the engine for its format.
pub fn open(id: i64) -> Result<Opened> {
    let (path, title): (Option<String>, String) =
        view().query_row("SELECT path, title FROM books WHERE id = ?", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let path = db::from_stored(&path.context("the book is not downloaded")?);
    if !path.exists() {
        bail!("the file is gone: {}", path.display());
    }
    let engine = if is_comic(&path) {
        Engine::Comic(Arc::new(comic::open(&path)?))
    } else if book::is_flow(&book::extension(&path)) {
        let book = match outline(id, &path) {
            Some(book) => Arc::new(book),
            None => {
                let book = Arc::new(book::load(&path)?.0);
                remember(id, &path, book.clone());
                book
            }
        };
        match book.outline.fixed {
            true => Engine::Pages(pages::open_fixed(book.clone())?, Some(book)),
            false => Engine::Flow(book),
        }
    } else {
        Engine::Pages(pages::open(&path)?, None)
    };
    if let Engine::Flow(book) = &engine {
        // A place that cannot be found is no reason to keep a book shut.
        let _ = sync::settle(&format!("b{id}"), &book.text());
    }
    let sql = "SELECT position FROM books WHERE id = ?";
    let position: Option<String> = view().query_row(sql, [id], |r| r.get(0))?;
    Ok(Opened {
        id,
        path,
        title,
        position: position
            .and_then(|p| serde_json::from_str(&p).ok())
            .unwrap_or_default(),
        engine,
    })
}

/// Tells one state of a file from another; the number at the end is the
/// outline's own version.
fn stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let time = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH);
    Some(format!("{}-{}-2", meta.len(), time.ok()?.as_nanos()))
}

/// The EPUB by its kept outline, when the file has not changed since.
fn outline(id: i64, path: &Path) -> Option<Book> {
    let sql = "SELECT data FROM outlines WHERE book = ? AND stamp = ? AND data != ''";
    let data: String = view()
        .prepare_cached(sql)
        .ok()?
        .query_row(params![id, stamp(path)?], |r| r.get(0))
        .ok()?;
    book::reopen(path, serde_json::from_str(&data).ok()?).ok()
}

/// In the background: makes a book's text searchable from the library, once,
/// and keeps an EPUB's outline for the next opening.
fn remember(id: i64, path: &Path, book: Arc<Book>) {
    let path = path.to_path_buf();
    let version = stamp(&path);
    jobs::run(jobs::Kind::Action, move || {
        let _ = (|| -> Result<()> {
            if let Some(version) = &version
                && view()
                    .prepare_cached("SELECT 1 FROM outlines WHERE book = ? AND stamp = ?")?
                    .exists(params![id, version])?
            {
                return Ok(());
            }
            let doc = format!("b{id}");
            let texts = (0..book.outline.lens.len())
                .map(|i| book.chapter(i).map(|c| c.text()))
                .collect::<Option<Vec<_>>>()
                .context("missing chapter")?;
            let mut db = db();
            let tx = db.transaction()?;
            if stamp(&path) != version {
                return Ok(());
            }
            let title: String = tx.query_row(
                "SELECT title FROM books WHERE id = ? AND path = ?",
                params![id, db::to_stored(&path)],
                |r| r.get(0),
            )?;
            tx.execute(
                "DELETE FROM search_rows WHERE doc = ? AND part != ''",
                [&doc],
            )?;
            for (i, text) in texts.iter().enumerate() {
                db::index(&tx, &doc, &(i + 1).to_string(), &title, text.trim_end())?;
            }
            if let Some(version) = version {
                // Other formats need only the file stamp to skip re-indexing.
                let data = if book.is_epub() {
                    serde_json::to_string(&book.outline)?
                } else {
                    String::new()
                };
                tx.execute(
                    "INSERT OR REPLACE INTO outlines VALUES (?, ?, ?)",
                    params![id, version, data],
                )?;
            }
            Ok(tx.commit()?)
        })();
    });
}

/// A highlight, with or without a note, or a bookmark.
#[derive(Clone)]
pub struct Mark {
    pub id: i64,
    /// 'b<book id>' or 'a<article id>'.
    pub doc: String,
    pub bookmark: bool,
    pub pos: Value,
    pub text: String,
    pub note: String,
    pub created: i64,
}

/// The marks of one document, or all of them, oldest first.
pub fn marks(doc: Option<&str>) -> Result<Vec<Mark>> {
    let view = view();
    let mut stmt = view.prepare_cached(
        "SELECT id, doc, kind = 'bookmark', pos, text, note, created FROM marks
         WHERE ?1 IS NULL OR doc = ?1 ORDER BY created, id",
    )?;
    let rows = stmt.query_map([doc], |r| {
        let pos: String = r.get(3)?;
        Ok(Mark {
            id: r.get(0)?,
            doc: r.get(1)?,
            bookmark: r.get(2)?,
            pos: serde_json::from_str(&pos).unwrap_or_default(),
            text: r.get(4)?,
            note: r.get(5)?,
            created: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Stores a new mark and returns its id.
pub fn mark_add(doc: &str, bookmark: bool, pos: &Value, text: &str, note: &str) -> Result<i64> {
    let kind = if bookmark { "bookmark" } else { "highlight" };
    let db = db();
    db.execute(
        "INSERT INTO marks(doc, kind, pos, text, note, created) VALUES (?, ?, ?, ?, ?, ?)",
        params![doc, kind, pos.to_string(), text, note, db::now()],
    )?;
    Ok(db.last_insert_rowid())
}

/// Replaces a mark's place, look and note.
pub fn mark_update(mark: &Mark) -> Result<()> {
    db().execute(
        "UPDATE marks SET pos = ?, note = ? WHERE id = ?",
        params![mark.pos.to_string(), mark.note, mark.id],
    )?;
    Ok(())
}

pub fn mark_delete(id: i64) -> Result<()> {
    db().execute("DELETE FROM marks WHERE id = ?", [id])?;
    Ok(())
}

/// How the names and first lines of our notes call the app, now and before
/// version 0.5.0.
const MADE_BY: [&str; 2] = ["brenReader", "B-Reader"];

/// Writes one Markdown note per book or article that has highlights, notes
/// or bookmarks into `dir`, and returns how many. The files are rewritten
/// whole each time.
pub fn export(dir: &Path) -> Result<usize> {
    static BUSY: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let owner = db::setting("export_owner").context("missing export identity")?;
    let first_line = |by: &str| format!("<!-- {by} export: {owner}:");
    std::fs::create_dir_all(dir)?;
    let db = db();
    let mut stmt =
        db.prepare("SELECT doc, kind, pos, text, note, created FROM marks ORDER BY doc, created")?;
    let rows: Vec<(String, String, String, String, String, i64)> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut written = 0;
    let mut managed = std::collections::HashSet::new();
    for group in rows.chunk_by(|a, b| a.0 == b.0) {
        let doc = &group[0].0;
        let id = doc.get(1..).and_then(|id| id.parse::<i64>().ok());
        let found = if doc.starts_with('b') && id.is_some() {
            // A book gone from the catalog keeps its title in mark_documents.
            db.query_row(
                "SELECT title, author, url FROM (
                    SELECT 0 o, title, author, '' url FROM books WHERE id = ?1
                    UNION ALL SELECT 1, title, author, url FROM mark_documents WHERE doc = 'b' || ?1)
                 ORDER BY o LIMIT 1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
        } else if doc.starts_with('a') && id.is_some() {
            db.query_row(
                "SELECT title, author, url FROM articles WHERE id = ?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        } else {
            db.query_row(
                "SELECT title, author, url FROM mark_documents WHERE doc = ?",
                [doc],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        };
        let Some((title, author, url)) = found else {
            continue;
        };
        let marker = format!("{}{doc} -->\n", first_line(MADE_BY[0]));
        let mut out = format!("{marker}# {title}\n\n");
        if !author.is_empty() {
            out += &format!("{author}\n\n");
        }
        if !url.is_empty() {
            out += &format!("<{url}>\n\n");
        }
        for (_, kind, pos, text, note, _) in group {
            let place = serde_json::from_str::<Value>(pos)
                .ok()
                .and_then(|p| p["label"].as_str().map(str::to_string))
                .unwrap_or_default();
            if kind == "bookmark" {
                out += &format!("- Bookmark: {place}\n\n");
                if !note.is_empty() {
                    out += &format!("{note}\n\n");
                }
                continue;
            }
            out += &format!("> {}\n\n", text.trim().replace('\n', "\n> "));
            if !note.is_empty() {
                out += &format!("{note}\n\n");
            }
            if !place.is_empty() {
                out += &format!("*{place}*\n\n");
            }
        }
        let mut name = String::new();
        for c in title.chars() {
            let c = if c.is_control() || "/\\:*?\"<>|".contains(c) {
                ' '
            } else {
                c
            };
            if name.len() + c.len_utf8() > 80 {
                break;
            }
            name.push(c);
        }
        let path = dir.join(format!("{} - {} {owner}-{doc}.md", name.trim(), MADE_BY[0]));
        managed.insert(path.clone());
        let old = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if old.as_ref().is_some_and(|text| !text.starts_with(&marker)) {
            bail!("export would replace an existing note: {}", path.display());
        }
        if old.as_deref() != Some(&out) {
            use std::io::Write;
            let part = path.with_extension(format!("{}.part", std::process::id()));
            let mut file = std::fs::File::create_new(&part)?;
            if let Err(e) = file
                .write_all(out.as_bytes())
                .and_then(|_| std::fs::rename(&part, &path))
            {
                let _ = std::fs::remove_file(part);
                return Err(e.into());
            }
        }
        written += 1;
    }
    // Legacy exports and other installations' files are never ours to remove.
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if managed.contains(&entry.path())
            || !entry.file_type()?.is_file()
            || entry.path().extension().is_none_or(|ext| ext != "md")
        {
            continue;
        }
        let file = entry.file_name().to_string_lossy().into_owned();
        let made_by = |by: &&str| file.contains(&format!(" - {by} {owner}-"));
        let Some(by) = MADE_BY.into_iter().find(made_by) else {
            continue;
        };
        use std::io::BufRead;
        let mut first = String::new();
        std::io::BufReader::new(std::fs::File::open(entry.path())?).read_line(&mut first)?;
        if let Some(doc) = first
            .strip_prefix(&first_line(by))
            .and_then(|s| s.strip_suffix(" -->\n"))
            && file.ends_with(&format!(" - {by} {owner}-{doc}.md"))
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Notes from before the app had its present name are replaced, and
    /// nobody else's are touched.
    #[test]
    fn export_replaces_its_older_notes() {
        let home = std::env::temp_dir().join(format!("brenreader-export-{}", std::process::id()));
        let at = |name: &str| home.join(name).to_string_lossy().into_owned();
        db::init(&at("data"), &at("cache")).unwrap();
        db().execute_batch(
            "INSERT INTO mark_documents(doc, title, author, url) VALUES ('b7', 'Dune', '', '');
             INSERT INTO marks(doc, kind, pos, text, note, created) VALUES ('b7', 'highlight', '{}', 'Fear', '', 1);",
        )
        .unwrap();
        let owner = db::setting("export_owner").unwrap();
        let notes = home.join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        let old = notes.join(format!("Dune - B-Reader {owner}-b7.md"));
        let copy = notes.join(format!("Mine - B-Reader {owner}-b7 copy.md"));
        let other = notes.join("Other - B-Reader 0-b7.md");
        for path in [&old, &copy, &other] {
            std::fs::write(
                path,
                format!("<!-- B-Reader export: {owner}:b7 -->\n# Dune\n"),
            )
            .unwrap();
        }
        assert_eq!(export(&notes).unwrap(), 1);
        let new = notes.join(format!("Dune - brenReader {owner}-b7.md"));
        let text = std::fs::read_to_string(&new).unwrap();
        assert!(text.starts_with(&format!("<!-- brenReader export: {owner}:b7 -->\n# Dune\n")));
        assert!(!old.exists() && copy.exists() && other.exists());
        std::fs::remove_dir_all(home).unwrap();
    }
}
